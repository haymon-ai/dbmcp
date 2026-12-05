//! Exact shadow and overlap checks over whole keys.
//!
//! A key's segments are joined with a separator symbol that no char matches,
//! and the alphabet is cut into minterms: every char a key mentions, one
//! "other" char, and the separator. Only names with non-empty segments count.

use std::collections::{BTreeSet, HashSet, VecDeque};

use crate::segment::{Segment, Token};

/// Explored states past which [`shadowed`] gives up and reports `false`.
const SEARCH_LIMIT: usize = 10_000;

/// Whether every name tuple `key` matches is matched by some key in `earlier`.
///
/// Gives up and returns `false` past an internal search limit; earlier keys
/// still win then, so a missed shadow only leaves a dead later key.
#[must_use]
pub fn shadowed(key: &[Segment], earlier: &[&[Segment]]) -> bool {
    let later = steps(key);
    let earlier: Vec<Vec<Step>> = earlier.iter().map(|key| steps(key)).collect();
    let symbols = minterms(std::iter::once(&later).chain(&earlier));
    let start = State {
        later: 0,
        earlier: closure(&earlier, (0..earlier.len()).map(|index| (index, 0))),
        filled: false,
    };
    let mut seen = HashSet::from([start.clone()]);
    let mut queue = VecDeque::from([start]);
    while let Some(state) = queue.pop_front() {
        if seen.len() > SEARCH_LIMIT {
            return false;
        }
        if state.later == later.len()
            && state.filled
            && !state.earlier.iter().any(|&(index, at)| at == earlier[index].len())
        {
            return false;
        }
        let mut next = Vec::new();
        if later.get(state.later) == Some(&Step::Token(Token::Star)) {
            next.push(State {
                later: state.later + 1,
                ..state.clone()
            });
        }
        for symbol in &symbols {
            let Some(filled) = fill(state.filled, *symbol) else {
                continue;
            };
            let Some(at) = advance(&later, state.later, *symbol) else {
                continue;
            };
            let moved = state
                .earlier
                .iter()
                .filter_map(|&(index, at)| advance(&earlier[index], at, *symbol).map(|at| (index, at)));
            next.push(State {
                later: at,
                earlier: closure(&earlier, moved),
                filled,
            });
        }
        for state in next {
            if seen.insert(state.clone()) {
                queue.push_back(state);
            }
        }
    }
    true
}

/// Whether some name tuple matches both keys.
#[must_use]
pub fn overlaps(a: &[Segment], b: &[Segment]) -> bool {
    let (a, b) = (steps(a), steps(b));
    let symbols = minterms([&a, &b]);
    let mut seen = HashSet::from([(0, 0, false)]);
    let mut queue = VecDeque::from([(0, 0, false)]);
    while let Some((at_a, at_b, filled)) = queue.pop_front() {
        if at_a == a.len() && at_b == b.len() && filled {
            return true;
        }
        let mut next = Vec::new();
        if a.get(at_a) == Some(&Step::Token(Token::Star)) {
            next.push((at_a + 1, at_b, filled));
        }
        if b.get(at_b) == Some(&Step::Token(Token::Star)) {
            next.push((at_a, at_b + 1, filled));
        }
        for symbol in &symbols {
            if let (Some(filled), Some(at_a), Some(at_b)) = (
                fill(filled, *symbol),
                advance(&a, at_a, *symbol),
                advance(&b, at_b, *symbol),
            ) {
                next.push((at_a, at_b, filled));
            }
        }
        for state in next {
            if seen.insert(state) {
                queue.push_back(state);
            }
        }
    }
    false
}

/// One search state of [`shadowed`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct State {
    /// The later key's position.
    later: usize,
    /// Every earlier key's reachable positions, as `(key, position)`.
    earlier: BTreeSet<(usize, usize)>,
    /// Whether the current segment's name holds a char yet.
    filled: bool,
}

/// One piece of a joined key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// A segment's token.
    Token(Token),
    /// The boundary between two segments.
    Separator,
}

/// One minterm of the reduced alphabet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Symbol {
    /// A char some key mentions.
    Char(char),
    /// Any char no key mentions.
    Other,
    /// The boundary between two segments.
    Separator,
}

/// Joins a key's segments into one step list.
fn steps(key: &[Segment]) -> Vec<Step> {
    let mut steps = Vec::new();
    for (index, segment) in key.iter().enumerate() {
        if index > 0 {
            steps.push(Step::Separator);
        }
        match segment {
            Segment::Exact(_) => steps.extend(
                segment
                    .as_exact()
                    .into_iter()
                    .flat_map(str::chars)
                    .map(|c| Step::Token(Token::Char(c))),
            ),
            Segment::Glob(glob) => steps.extend(glob.tokens.iter().copied().map(Step::Token)),
        }
    }
    steps
}

/// Cuts the alphabet of `keys` into minterms.
fn minterms<'k>(keys: impl IntoIterator<Item = &'k Vec<Step>>) -> Vec<Symbol> {
    let mut symbols: BTreeSet<Symbol> = keys
        .into_iter()
        .flatten()
        .filter_map(|step| match step {
            Step::Token(Token::Char(c)) => Some(Symbol::Char(*c)),
            Step::Token(Token::Star) | Step::Separator => None,
        })
        .collect();
    symbols.extend([Symbol::Other, Symbol::Separator]);
    symbols.into_iter().collect()
}

/// The segment-filled flag after reading `symbol`; `None` ends an empty segment.
fn fill(filled: bool, symbol: Symbol) -> Option<bool> {
    match symbol {
        Symbol::Separator => filled.then_some(false),
        Symbol::Char(_) | Symbol::Other => Some(true),
    }
}

/// The position after `steps[at]` reads `symbol`, if it can.
fn advance(steps: &[Step], at: usize, symbol: Symbol) -> Option<usize> {
    match (steps.get(at)?, symbol) {
        (Step::Token(Token::Star), Symbol::Char(_) | Symbol::Other) => Some(at),
        (Step::Token(Token::Char(c)), Symbol::Char(read)) if *c == read => Some(at + 1),
        (Step::Separator, Symbol::Separator) => Some(at + 1),
        _ => None,
    }
}

/// Adds every position a `*` reaches without reading a symbol.
fn closure(keys: &[Vec<Step>], positions: impl IntoIterator<Item = (usize, usize)>) -> BTreeSet<(usize, usize)> {
    let mut closed = BTreeSet::new();
    for (index, mut at) in positions {
        closed.insert((index, at));
        while keys[index].get(at) == Some(&Step::Token(Token::Star)) {
            at += 1;
            closed.insert((index, at));
        }
    }
    closed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

    /// Parses a dotted key into its folded segments.
    fn key(text: &str) -> Vec<Segment> {
        parse(text, '.').expect("valid key")
    }

    /// Reports whether `later` is shadowed by the union of `earlier`.
    fn shadowed_by(later: &str, earlier: &[&str]) -> bool {
        let earlier: Vec<Vec<Segment>> = earlier.iter().map(|text| key(text)).collect();
        let earlier: Vec<&[Segment]> = earlier.iter().map(Vec::as_slice).collect();
        shadowed(&key(later), &earlier)
    }

    #[test]
    fn shadowed_checks_the_later_key_against_the_union_of_earlier_keys() {
        let cases: &[(&str, &[&str], bool)] = &[
            // No earlier key shadows nothing.
            ("a.b.c.d", &[], false),
            // An equal key, exact or wildcard.
            ("a.b.c.d", &["a.b.c.d"], true),
            ("a.b.*.d", &["a.b.*.d"], true),
            // Folding: keys compare folded.
            ("A.B.C.D", &["a.b.c.d"], true),
            ("a.b.c.d", &["a.b.c.e"], false),
            // One earlier wildcard.
            ("a.b.c.ssn", &["*.*.*.ssn"], true),
            ("*.tenant_*.users.ssn", &["*.*.*.ssn"], true),
            ("*.*.*.*", &["a.*.*.*"], false),
            ("*.*.*.*_user_id", &["*.*.*.*_id"], true),
            ("*.*.*.tenant_*_x", &["*.*.*.tenant_*"], true),
            ("*.*.*.*", &["*.*.*.*_*"], false),
            // Overlap without cover.
            ("*.*.*.user_*", &["*.*.*.*_id"], false),
            // An exact earlier key never shadows a wildcard.
            ("a.b.c.*", &["a.b.c.ssn"], false),
            // Segments stay apart: a star never spans a separator.
            ("a.b.c.d", &["*.c.d.*"], false),
            // Several earlier keys: one of them shadows.
            ("a.b.c.ssn", &["a.b.c.email", "*.*.*.ssn"], true),
            ("*.*.t.c", &["a.*.t.c", "*.*.t.c"], true),
            ("*.*.t.c", &["*.a*.t.c", "*.*.t.*"], true),
            // Several earlier keys, each covering part of the later one only.
            ("a.b.c.*", &["a.b.c.a*", "a.b.c.b*"], false),
            ("a.b.c.x*", &["a.b.c.x*y", "a.b.c.x"], false),
            ("*.*.t.c", &["a*.*.t.c", "*b.*.t.c"], false),
            ("a.b.*.*", &["a.b.t.*", "a.b.*.c"], false),
        ];
        for (later, earlier, expected) in cases {
            assert_eq!(shadowed_by(later, earlier), *expected, "{later} by {earlier:?}");
        }
    }

    #[test]
    fn overlaps_finds_a_name_tuple_both_keys_match() {
        let cases = [
            ("a.b.c.d", "a.b.c.d", true),
            ("A.b.c.d", "a.B.c.d", true),
            ("a.b.c.d", "a.b.c.e", false),
            ("*.*.*.ssn", "a.b.c.ssn", true),
            ("*.*.*.*_id", "*.*.*.user_*", true),
            ("*.*.*.a*", "*.*.*.b*", false),
            ("*.*.*.*a", "*.*.*.a*", true),
            ("*.*.*.x*y", "*.*.*.x", false),
            // A star never spans a separator.
            ("a.b.*", "a.*.c.d", false),
            ("*.c.d.*", "a.b.c.d", false),
        ];
        for (a, b, expected) in cases {
            assert_eq!(overlaps(&key(a), &key(b)), expected, "{a} {b}");
            assert_eq!(overlaps(&key(b), &key(a)), expected, "{b} {a}");
        }
    }

    #[test]
    fn minterms_split_mentioned_chars_from_other_and_the_separator() {
        let key = steps(&parse("ab*.a", '.').expect("valid key"));
        assert_eq!(
            minterms([&key]),
            [Symbol::Char('a'), Symbol::Char('b'), Symbol::Other, Symbol::Separator]
        );
    }

    #[test]
    fn shadowed_gives_up_past_the_search_limit() {
        // Every earlier key adds its own positions, so the subsets multiply.
        let earlier: Vec<Vec<Segment>> = (0..16)
            .map(|index| parse(&format!("*{index}*x*{index}*.c"), '.').expect("valid key"))
            .collect();
        let earlier: Vec<&[Segment]> = earlier.iter().map(Vec::as_slice).collect();
        let later = parse("*.c", '.').expect("valid key");
        let mut everything = earlier.clone();
        everything.push(&later);
        assert!(!shadowed(&later, &everything));
    }
}
