//! Exact shadow and first-match checks over whole keys.
//!
//! A key's segments are joined with a separator symbol that no char matches,
//! and the alphabet is cut into minterms: every char a key mentions, one
//! "other" char, and the separator. Only names with non-empty segments count.

use std::collections::{BTreeSet, HashSet, VecDeque};

use crate::segment::{Segment, Token};

/// Explored states past which a search gives up and assumes a name escapes.
const SEARCH_LIMIT: usize = 10_000;

/// Whether earlier keys together match every name tuple `key` matches.
///
/// A key that matches no name tuple is never shadowed. A single earlier key
/// that matches every one is always found; past an internal search limit the
/// union counts as not.
#[must_use]
pub fn shadowed(key: &[Segment], earlier: &[impl AsRef<[Segment]>]) -> bool {
    let key = [steps(key)];
    let earlier = all_steps(earlier);
    escapes(&key, &[]) != Some(false)
        && match escapes(&key, &earlier) {
            Some(escaped) => !escaped,
            None => earlier
                .iter()
                .any(|one| escapes(&key, std::slice::from_ref(one)) == Some(false)),
        }
}

/// Whether `candidate` is the first match for some name tuple `key` matches, after `earlier`.
///
/// Gives up and returns `true` past an internal search limit.
#[must_use]
pub fn first_match(key: &[Segment], candidate: &[Segment], earlier: &[impl AsRef<[Segment]>]) -> bool {
    escapes(&[steps(key), steps(candidate)], &all_steps(earlier)) != Some(false)
}

/// Whether some name tuple every key in `within` matches escapes every key in `earlier`.
///
/// `None` when the search gives up past [`SEARCH_LIMIT`].
fn escapes(within: &[Vec<Step>], earlier: &[Vec<Step>]) -> Option<bool> {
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
            return None;
        }
        if state.filled
            && state.within.iter().zip(within).all(|(&at, key)| at == key.len())
            && !state.earlier.iter().any(|&(index, at)| at == earlier[index].len())
        {
            return Some(true);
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
    Some(false)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct State {
    within: Vec<usize>,
    /// Every earlier key's reachable positions, as `(key, position)`.
    earlier: BTreeSet<(usize, usize)>,
    /// Whether the current segment's name holds a char yet.
    filled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Token(Token),
    /// The boundary between two segments.
    Separator,
}

/// One minterm of the reduced alphabet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Symbol {
    /// The first char of a run every key treats alike.
    Char(char),
    /// Any char no key mentions.
    Other,
    Separator,
}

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
            Segment::Glob(glob) => steps.extend(glob.tokens.iter().cloned().map(Step::Token)),
        }
    }
    steps
}

fn all_steps(keys: &[impl AsRef<[Segment]>]) -> Vec<Vec<Step>> {
    keys.iter().map(|key| steps(key.as_ref())).collect()
}

/// Cuts the chars the keys mention into runs every key treats alike.
///
/// Each run is named by its first char; chars no key mentions are [`Symbol::Other`].
fn minterms<'k>(keys: impl IntoIterator<Item = &'k Vec<Step>>) -> Vec<Symbol> {
    let mentioned: Vec<(char, char)> = keys
        .into_iter()
        .flatten()
        .flat_map(|step| match step {
            Step::Token(Token::Char(c)) => vec![(*c, *c)],
            Step::Token(Token::Class(ranges)) => ranges.clone(),
            Step::Token(Token::Any | Token::Star) | Step::Separator => Vec::new(),
        })
        .collect();
    let cuts: BTreeSet<u32> = mentioned
        .iter()
        .flat_map(|&(low, high)| [u32::from(low), u32::from(high) + 1])
        .collect();
    let mut symbols: Vec<Symbol> = cuts
        .iter()
        .filter_map(|&cut| char::from_u32(cut))
        .filter(|c| mentioned.iter().any(|&(low, high)| (low..=high).contains(c)))
        .map(Symbol::Char)
        .collect();
    symbols.extend([Symbol::Other, Symbol::Separator]);
    symbols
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
        (Step::Token(Token::Any), Symbol::Char(_) | Symbol::Other) | (Step::Separator, Symbol::Separator) => {
            Some(at + 1)
        }
        (Step::Token(Token::Char(c)), Symbol::Char(read)) if *c == read => Some(at + 1),
        (Step::Token(Token::Class(ranges)), Symbol::Char(read))
            if ranges.iter().any(|&(low, high)| (low..=high).contains(&read)) =>
        {
            Some(at + 1)
        }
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

    fn key(text: &str) -> Vec<Segment> {
        parse(text, '.').expect("valid key").remove(0)
    }

    #[test]
    fn minterms_cut_ranges_at_every_mentioned_boundary() {
        let keys = [key("[a-z]*.[0-9]"), key("m.[k-p]?"), key("x[a]")];
        let symbols = minterms(all_steps(&keys).iter());
        let chars = ['0', 'a', 'b', 'k', 'm', 'n', 'q', 'x', 'y'].map(Symbol::Char);
        assert_eq!(symbols, [&chars[..], &[Symbol::Other, Symbol::Separator]].concat());
    }

    #[test]
    fn a_search_past_the_limit_gives_up_but_one_covering_key_is_still_found() {
        // Every earlier key adds its own positions, so the subsets multiply.
        let mut earlier: Vec<Vec<Segment>> = (0..16).map(|index| key(&format!("*{index}*x*{index}*.c"))).collect();
        let later = key("*.c");
        earlier.push(later.clone());
        assert!(shadowed(&later, &earlier));
        assert!(first_match(&later, &later, &earlier));
    }
}
