//! Cap fields and limits for query tool rows.

use dbmcp_truncate::{Caps, Window, fit};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use crate::listing::Cursor;

/// Hint returned beside `truncated: true` when a cap cut the output.
pub const HINT: &str = "Output exceeded size caps. Select fewer or narrower columns or narrow the query; \
                        read a cut value in parts with SUBSTRING/SUBSTR. Fetch dropped rows via nextCursor \
                        when present; otherwise rowsOmitted counts them.";

/// Characters of the response cap kept for everything but the rows.
///
/// Covers the untrusted-data envelope around the text result plus the
/// fields beside `rows` (`nextCursor`, `truncated`, `hint`, counts).
pub const RESERVED_CHARS: usize = 1_500;

/// Caps for query tool rows from the configured limits, `0` = off.
///
/// The rows get all of `max_response_chars` but [`RESERVED_CHARS`]. Apply
/// the caps after PII redaction, so the redactor sees every span whole.
#[must_use]
pub fn caps(max_cell_chars: usize, max_response_chars: usize) -> Caps {
    Caps {
        string: (max_cell_chars > 0).then_some(max_cell_chars),
        budget: (max_response_chars > 0).then(|| max_response_chars.saturating_sub(RESERVED_CHARS)),
    }
}

/// Cap fields a query tool response carries beside `rows`.
///
/// Flattened into each query tool response.
#[derive(Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Truncation {
    /// Present and `true` when a character cap cut a value or dropped rows.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[schemars(default)]
    pub truncated: bool,
    /// How to fetch less data; present only when `truncated` is `true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub hint: Option<&'static str>,
    /// Rows the response cap dropped that no cursor can fetch again.
    #[serde(rename = "rowsOmitted", skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub rows_omitted: Option<u64>,
}

impl Truncation {
    /// Builds the cap fields from a cut flag and an omitted-row count.
    #[must_use]
    pub fn new(cut: bool, omitted: u64) -> Self {
        let truncated = cut || omitted > 0;
        Self {
            truncated,
            hint: truncated.then_some(HINT),
            rows_omitted: (omitted > 0).then_some(omitted),
        }
    }
}

/// Kept rows cut to the caps, with their cursor and cap fields.
#[derive(Debug)]
pub struct Finished {
    /// The kept rows, long values cut, trailing rows past the budget dropped.
    pub rows: Vec<Value>,
    /// Where the next page starts; only a paged `SELECT` with rows left has one.
    pub next_cursor: Option<Cursor>,
    /// The cap fields beside `rows`.
    pub truncation: Truncation,
}

/// Cuts the kept rows to `caps` and settles their cursor and cap fields.
///
/// `rows` are the redacted rows `window` kept; its [`rest`](Window::rest)
/// counts the rows past it. `page` is `(start, page_size)` for a paged
/// `SELECT`: rows left over resume at a cursor, and a page the budget left
/// short counts as cut. Without `page` nothing resumes, so every dropped
/// row counts as omitted. Apply after PII redaction, as [`caps`] says.
#[must_use]
pub fn finish(rows: Vec<Value>, window: &Window, caps: Caps, page: Option<(u64, u16)>) -> Finished {
    let fitted = fit(rows, caps);
    let Some((start, page_size)) = page else {
        return Finished {
            truncation: Truncation::new(fitted.cut, fitted.dropped.saturating_add(window.rest)),
            rows: fitted.items,
            next_cursor: None,
        };
    };
    // A short page with rows left over was cut by the budget, not by the page size.
    let short = window.rest > 0 && fitted.items.len() < usize::from(page_size);
    let next_cursor = (fitted.dropped > 0 || window.rest > 0).then(|| Cursor {
        offset: start.saturating_add(fitted.items.len() as u64),
    });
    Finished {
        truncation: Truncation::new(fitted.cut || fitted.dropped > 0 || short, 0),
        rows: fitted.items,
        next_cursor,
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_truncate::{Caps, Window};
    use serde_json::{Value, json};

    use super::{Finished, HINT, RESERVED_CHARS, Truncation, caps, finish};
    use crate::listing::Cursor;

    /// Caps with only a response budget of `budget` chars.
    const fn budget(budget: usize) -> Caps {
        Caps {
            string: None,
            budget: Some(budget),
        }
    }

    /// Pushes the numbers `1..=count` through `window` and takes the kept ones.
    fn kept(window: &mut Window, count: u64) -> Vec<Value> {
        (1..=count).for_each(|n| window.push(json!(n)));
        std::mem::take(&mut window.items)
    }

    #[test]
    fn caps_map_zero_to_off_and_reserve_the_envelope() {
        assert_eq!(caps(0, 0), Caps::default());
        assert_eq!(
            caps(4, RESERVED_CHARS + 17),
            Caps {
                string: Some(4),
                budget: Some(17)
            }
        );
        // A response cap below the reserve leaves a zero budget, not "off".
        assert_eq!(caps(0, 10).budget, Some(0));
    }

    #[test]
    fn truncation_marks_cut_or_omitted_output() {
        assert_eq!(Truncation::new(false, 0), Truncation::default());
        assert_eq!(
            Truncation::new(true, 0),
            Truncation {
                truncated: true,
                hint: Some(HINT),
                rows_omitted: None,
            }
        );
        assert_eq!(
            Truncation::new(false, 7),
            Truncation {
                truncated: true,
                hint: Some(HINT),
                rows_omitted: Some(7),
            }
        );
    }

    #[test]
    fn finish_ends_an_exactly_full_page_without_cursor() {
        let mut window = Window::new(0, Some(2), Caps::default());
        let rows = kept(&mut window, 2);
        let Finished {
            rows,
            next_cursor,
            truncation,
        } = finish(rows, &window, Caps::default(), Some((10, 2)));
        assert_eq!(rows, [json!(1), json!(2)]);
        assert_eq!(next_cursor, None);
        assert_eq!(truncation, Truncation::default());
    }

    #[test]
    fn finish_resumes_past_the_lookahead_row_untruncated() {
        let mut window = Window::new(0, Some(2), Caps::default());
        let rows = kept(&mut window, 3);
        let finished = finish(rows, &window, Caps::default(), Some((10, 2)));
        assert_eq!(finished.rows.len(), 2);
        assert_eq!(finished.next_cursor, Some(Cursor { offset: 12 }));
        assert_eq!(finished.truncation, Truncation::default());
    }

    #[test]
    fn finish_marks_a_page_the_budget_left_short() {
        // `[1,2]` fills the 5-char budget; 3 and 4 wait for the next page.
        let mut window = Window::new(0, Some(3), budget(5));
        let rows = kept(&mut window, 4);
        let finished = finish(rows, &window, budget(5), Some((7, 3)));
        assert_eq!(finished.rows, [json!(1), json!(2)]);
        assert_eq!(finished.next_cursor, Some(Cursor { offset: 9 }));
        assert_eq!(finished.truncation, Truncation::new(true, 0));
    }

    #[test]
    fn finish_counts_every_dropped_row_as_omitted_without_a_page() {
        // The window keeps `[1,2]`; redacted rows can grow, so `fit` drops 2 too.
        let mut window = Window::new(0, None, budget(5));
        let rows = kept(&mut window, 3);
        let finished = finish(rows, &window, budget(3), None);
        assert_eq!(finished.rows, [json!(1)]);
        assert_eq!(finished.next_cursor, None);
        assert_eq!(finished.truncation, Truncation::new(false, 2));
    }
}
