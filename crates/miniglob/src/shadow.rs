//! Exact shadow and first-match checks over whole keys.
//!
//! A key's segments are joined with a separator symbol that no char matches,
//! and the alphabet is cut into minterms: every char a key mentions, one
//! "other" char, and the separator. Only names with non-empty segments count.

use std::collections::{BTreeSet, HashSet, VecDeque};

use crate::segment::{Segment, Token};

/// Explored states past which a search gives up and assumes a name escapes.
const SEARCH_LIMIT: usize = 10_000;

/// Whether `key` matches some name tuple and every one is matched by some key in `earlier`.
///
/// Gives up and returns `false` past an internal search limit; earlier keys
/// still win then, so a missed shadow only leaves a dead later key.
#[must_use]
pub fn shadowed(key: &[Segment], earlier: &[&[Segment]]) -> bool {
    let key = [steps(key)];
    let earlier: Vec<Vec<Step>> = earlier.iter().map(|key| steps(key)).collect();
    escapes(&key, &[]) && !escapes(&key, &earlier)
}

/// Whether `candidate` is the first match for some name tuple `key` matches, after `earlier`.
///
/// Gives up and returns `true` past an internal search limit.
#[must_use]
pub fn first_match(key: &[Segment], candidate: &[Segment], earlier: &[&[Segment]]) -> bool {
    let earlier: Vec<Vec<Step>> = earlier.iter().map(|key| steps(key)).collect();
    escapes(&[steps(key), steps(candidate)], &earlier)
}

/// Whether some name tuple every key in `within` matches escapes every key in `earlier`.
///
/// Gives up and returns `true` past [`SEARCH_LIMIT`].
fn escapes(within: &[Vec<Step>], earlier: &[Vec<Step>]) -> bool {
    let symbols = minterms(within.iter().chain(earlier));
    let start = State {
        within: vec![0; within.len()],
        earlier: closure(earlier, (0..earlier.len()).map(|index| (index, 0))),
        filled: false,
    };
    let mut seen = HashSet::from([start.clone()]);
    let mut queue = VecDeque::from([start]);
    while let Some(state) = queue.pop_front() {
        if seen.len() > SEARCH_LIMIT {
            return true;
        }
        if state.filled
            && state.within.iter().zip(within).all(|(&at, key)| at == key.len())
            && !state.earlier.iter().any(|&(index, at)| at == earlier[index].len())
        {
            return true;
        }
        let mut next = Vec::new();
        for (index, &at) in state.within.iter().enumerate() {
            if within[index].get(at) == Some(&Step::Token(Token::Star)) {
                let mut skipped = state.clone();
                skipped.within[index] = at + 1;
                next.push(skipped);
            }
        }
        for symbol in &symbols {
            let Some(filled) = fill(state.filled, *symbol) else {
                continue;
            };
            let Some(moved) = state
                .within
                .iter()
                .zip(within)
                .map(|(&at, key)| advance(key, at, *symbol))
                .collect::<Option<Vec<usize>>>()
            else {
                continue;
            };
            let earlier_moved = state
                .earlier
                .iter()
                .filter_map(|&(index, at)| advance(&earlier[index], at, *symbol).map(|at| (index, at)));
            next.push(State {
                within: moved,
                earlier: closure(earlier, earlier_moved),
                filled,
            });
        }
        for state in next {
            if seen.insert(state.clone()) {
                queue.push_back(state);
            }
        }
    }
    false
}

/// One search state of [`escapes`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct State {
    /// Every `within` key's position.
    within: Vec<usize>,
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
    fn shadowed_needs_the_later_key_to_match_some_name() {
        // An empty segment matches no name, so nothing shadows the key.
        let empty = vec![Segment::exact(""), Segment::exact("b")];
        assert!(!shadowed(&empty, &[]));
        assert!(!shadowed(&empty, &[&key("*.*")]));
    }

    #[test]
    fn first_match_finds_a_name_the_candidate_wins() {
        let cases: &[(&str, &str, &[&str], bool)] = &[
            ("a.b.c.d", "a.b.c.d", &[], true),
            ("A.b.c.d", "a.B.c.d", &[], true),
            ("a.b.c.d", "a.b.c.e", &[], false),
            ("a.b.c.ssn", "*.*.*.ssn", &[], true),
            ("*.*.*.*_id", "*.*.*.user_*", &[], true),
            ("*.*.*.a*", "*.*.*.b*", &[], false),
            ("*.*.*.*a", "*.*.*.a*", &[], true),
            ("*.*.*.x*y", "*.*.*.x", &[], false),
            // A star never spans a separator.
            ("a.b.*", "a.*.c.d", &[], false),
            ("*.c.d.*", "a.b.c.d", &[], false),
            // An earlier key wins what it matches first.
            ("a.b.c.user_id", "*.*.*.*", &["*.*.*.*_id"], false),
            ("*.*.*.s*", "*.*.*.*", &["*.*.*.ssn"], true),
            ("*.*.*.s*", "*.*.*.*", &["*.*.*.ssn", "*.*.*.s*"], false),
        ];
        for (key_text, candidate, earlier, expected) in cases {
            let earlier: Vec<Vec<Segment>> = earlier.iter().map(|text| key(text)).collect();
            let earlier: Vec<&[Segment]> = earlier.iter().map(Vec::as_slice).collect();
            assert_eq!(
                first_match(&key(key_text), &key(candidate), &earlier),
                *expected,
                "{key_text} {candidate} after {earlier:?}"
            );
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
