//! Decode of logits into entity spans: softmax, subword aggregation, BIO merge.

/// One decoded entity span; `start..end` are byte offsets into its text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span<L> {
    /// The caller's label for the span.
    pub label: L,
    /// Byte offset of the first byte.
    pub start: usize,
    /// Byte offset one past the last byte.
    pub end: usize,
    /// Highest token probability inside the span.
    pub score: f32,
}

/// Argmax index plus the softmax probability of that index.
fn softmax_argmax(logits: &[f32]) -> (usize, f32) {
    if logits.is_empty() {
        return (0, 0.0);
    }
    let mut best = 0;
    let mut best_val = f32::NEG_INFINITY;
    for (i, &v) in logits.iter().enumerate() {
        if v > best_val {
            best_val = v;
            best = i;
        }
    }
    let sum: f32 = logits.iter().map(|&v| (v - best_val).exp()).sum();
    let prob = if sum > 0.0 { 1.0 / sum } else { 0.0 };
    (best, prob)
}

/// One token's decoded BIO tag with its byte span and confidence.
#[derive(Debug, Clone, Copy)]
struct TokenTag<L> {
    label: Option<L>,
    is_begin: bool,
    score: f32,
    start: usize,
    end: usize,
}

impl<L> TokenTag<L> {
    /// A non-entity ("O") tag that closes any open span.
    const fn outside() -> Self {
        Self {
            label: None,
            is_begin: false,
            score: 0.0,
            start: 0,
            end: 0,
        }
    }
}

/// Collapses subword tags into one tag per word (HF "first" strategy).
fn aggregate_words<L: Copy>(tags: &[TokenTag<L>], word_ids: &[Option<u32>]) -> Vec<TokenTag<L>> {
    let mut out: Vec<TokenTag<L>> = Vec::with_capacity(tags.len());
    let mut current: Option<u32> = None;
    for (tag, &wid) in tags.iter().zip(word_ids) {
        match wid {
            Some(id) if current == Some(id) => {
                if let Some(last) = out.last_mut() {
                    last.end = tag.end;
                    last.score = last.score.max(tag.score);
                }
            }
            Some(id) => {
                current = Some(id);
                out.push(*tag);
            }
            None => {
                current = None;
                out.push(TokenTag::outside());
            }
        }
    }
    out
}

/// Merges contiguous BIO tags into spans, keeping those at or above `threshold`.
///
/// A span's score is the highest token probability it contains.
fn decode_spans<L: Copy + PartialEq>(tags: &[TokenTag<L>], threshold: f32) -> Vec<Span<L>> {
    let mut spans = Vec::new();
    let mut open: Option<Span<L>> = None;
    for tag in tags {
        match tag.label {
            Some(label) => {
                let continues = !tag.is_begin && open.as_ref().is_some_and(|o| o.label == label);
                if continues {
                    if let Some(o) = open.as_mut() {
                        o.end = tag.end;
                        o.score = o.score.max(tag.score);
                    }
                } else {
                    flush(&mut spans, open.take(), threshold);
                    open = Some(Span {
                        label,
                        start: tag.start,
                        end: tag.end,
                        score: tag.score,
                    });
                }
            }
            None => flush(&mut spans, open.take(), threshold),
        }
    }
    flush(&mut spans, open, threshold);
    spans
}

/// Pushes an open span onto `spans` when it is non-empty and meets `threshold`.
fn flush<L>(spans: &mut Vec<Span<L>>, open: Option<Span<L>>, threshold: f32) {
    if let Some(span) = open
        && span.end > span.start
        && span.score >= threshold
    {
        spans.push(span);
    }
}

/// Decodes one row of logits (`real_len × num_labels`, row-major) into spans.
pub(crate) fn decode_row<L: Copy + PartialEq>(
    logit_rows: &[f32],
    num_labels: usize,
    labels: &[(Option<L>, bool)],
    enc: &tokenizers::Encoding,
    threshold: f32,
) -> Vec<Span<L>> {
    let offsets = enc.get_offsets();
    let word_ids = enc.get_word_ids();
    let mut tags = Vec::with_capacity(word_ids.len());
    for t in 0..enc.get_ids().len() {
        // Special tokens ([CLS]/[SEP]) carry no word id; emit a closing "O".
        if word_ids.get(t).copied().flatten().is_none() {
            tags.push(TokenTag::outside());
            continue;
        }
        let logit_row = logit_rows.get(t * num_labels..(t + 1) * num_labels).unwrap_or(&[]);
        let (best, score) = softmax_argmax(logit_row);
        let (label, is_begin) = labels.get(best).copied().unwrap_or((None, false));
        let (start, end) = offsets.get(t).copied().unwrap_or((0, 0));
        tags.push(TokenTag {
            label,
            is_begin,
            score,
            start,
            end,
        });
    }
    decode_spans(&aggregate_words(&tags, word_ids), threshold)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(
        label: Option<&'static str>,
        is_begin: bool,
        score: f32,
        start: usize,
        end: usize,
    ) -> TokenTag<&'static str> {
        TokenTag {
            label,
            is_begin,
            score,
            start,
            end,
        }
    }

    #[test]
    fn softmax_argmax_picks_max_and_normalises() {
        let (idx, prob) = softmax_argmax(&[0.0, 5.0, 1.0]);
        assert_eq!(idx, 1);
        assert!(prob > 0.9, "dominant logit should give high prob, got {prob}");
    }

    #[test]
    fn softmax_argmax_empty_is_zero() {
        assert_eq!(softmax_argmax(&[]), (0, 0.0));
    }

    #[test]
    fn decode_merges_consecutive_same_label_with_max_score() {
        let tags = [tag(Some("PER"), true, 0.9, 0, 5), tag(Some("PER"), false, 0.3, 6, 11)];
        let spans = decode_spans(&tags, 0.5);
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].label, spans[0].start, spans[0].end), ("PER", 0, 11));
        assert!((spans[0].score - 0.9).abs() < 1e-6, "expected max 0.9");
    }

    #[test]
    fn decode_max_keeps_name_a_mean_would_drop() {
        let tags = [tag(Some("PER"), true, 0.9, 0, 5), tag(Some("PER"), false, 0.3, 6, 11)];
        assert_eq!(decode_spans(&tags, 0.7).len(), 1);
    }

    #[test]
    fn decode_splits_on_new_begin() {
        let tags = [tag(Some("PER"), true, 0.9, 0, 3), tag(Some("PER"), true, 0.9, 4, 7)];
        assert_eq!(decode_spans(&tags, 0.5).len(), 2);
    }

    #[test]
    fn decode_outside_token_closes_span() {
        let tags = [
            tag(Some("LOC"), true, 0.9, 0, 6),
            TokenTag::outside(),
            tag(Some("LOC"), true, 0.9, 10, 16),
        ];
        assert_eq!(decode_spans(&tags, 0.5).len(), 2);
    }

    #[test]
    fn decode_drops_below_threshold() {
        assert!(decode_spans(&[tag(Some("PER"), true, 0.3, 0, 5)], 0.5).is_empty());
    }

    #[test]
    fn decode_skips_zero_length_span() {
        assert!(decode_spans(&[tag(Some("PER"), true, 0.9, 4, 4)], 0.5).is_empty());
    }

    #[test]
    fn aggregate_folds_subwords_keeping_first_label_and_full_span() {
        let tags = [tag(Some("ORG"), true, 0.6, 0, 2), tag(None, false, 0.9, 2, 3)];
        let words = aggregate_words(&tags, &[Some(0), Some(0)]);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].label, Some("ORG"));
        assert_eq!((words[0].start, words[0].end), (0, 3));
        assert!((words[0].score - 0.9).abs() < 1e-6);
    }

    #[test]
    fn aggregate_first_label_suppresses_later_entity_subword() {
        let tags = [tag(None, false, 0.3, 0, 2), tag(Some("ORG"), true, 0.95, 2, 4)];
        let words = aggregate_words(&tags, &[Some(0), Some(0)]);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].label, None);
    }

    #[test]
    fn aggregate_passes_special_tokens_through_as_outside() {
        let tags = [
            TokenTag::outside(),
            tag(Some("PER"), true, 0.9, 0, 4),
            TokenTag::outside(),
        ];
        let words = aggregate_words(&tags, &[None, Some(0), None]);
        assert_eq!(words.len(), 3);
        assert_eq!(words[1].label, Some("PER"));
    }

    #[test]
    fn aggregate_keeps_distinct_words_separate_for_bio_merge() {
        let tags = [tag(Some("LOC"), true, 0.9, 0, 3), tag(Some("LOC"), false, 0.8, 4, 13)];
        let words = aggregate_words(&tags, &[Some(0), Some(1)]);
        assert_eq!(words.len(), 2);
        let spans = decode_spans(&words, 0.5);
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].start, spans[0].end), (0, 13));
    }
}
