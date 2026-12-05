//! Lexes a key, then folds it into segments.

use std::iter::Peekable;
use std::str::Chars;

use crate::segment::{Glob, Literal, Segment, Token};

/// Most alternatives one key may expand to, counted before any drop.
pub const MAX_ALTERNATIVES: usize = 64;

/// Splits `key` on `separator` outside classes, checks it, and expands braces.
///
/// Returns brace-free alternatives in bash order (segments left to right,
/// alternatives as written), each one list of folded segments. Segment count
/// is the caller's concern.
///
/// # Errors
///
/// Returns the first fault, left to right; then the alternatives cap; then
/// `**` formed by expansion.
pub fn parse(key: &str, separator: char) -> Result<Vec<Vec<Segment>>, GlobError> {
    let pieces = lex(key, separator)?;
    let count = pieces.iter().fold(1_usize, |count, piece| match piece {
        Piece::Braces(alternatives) => count.saturating_mul(alternatives.len()),
        Piece::Token(_) | Piece::Separator => count,
    });
    if count > MAX_ALTERNATIVES {
        return Err(GlobError::TooManyAlternatives);
    }
    let mut expanded: Vec<Vec<Piece>> = vec![Vec::new()];
    for piece in pieces {
        match piece {
            Piece::Braces(alternatives) => {
                expanded = expanded
                    .iter()
                    .flat_map(|prefix| {
                        alternatives.iter().map(|alternative| {
                            prefix
                                .iter()
                                .cloned()
                                .chain(alternative.iter().cloned().map(Piece::Token))
                                .collect()
                        })
                    })
                    .collect();
            }
            piece => expanded.iter_mut().for_each(|pieces| pieces.push(piece.clone())),
        }
    }
    expanded
        .iter()
        .map(|pieces| pieces.split(|piece| *piece == Piece::Separator).map(segment).collect())
        .collect()
}

/// One lexed piece of a key, its chars folded.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Token(Token),
    Separator,
    /// One level of alternatives, each non-empty.
    Braces(Vec<Vec<Token>>),
}

/// Lexes `key`, folding literals and class members after each is read.
fn lex(key: &str, separator: char) -> Result<Vec<Piece>, GlobError> {
    let mut chars = key.chars().peekable();
    let mut pieces = Vec::new();
    // The open braces' alternatives so far.
    let mut braces: Option<Vec<Vec<Token>>> = None;
    while let Some(c) = chars.next() {
        let token = match c {
            c if c == separator => {
                if braces.is_some() {
                    return Err(GlobError::SeparatorInBraces(separator));
                }
                if matches!(pieces.last(), None | Some(Piece::Separator)) {
                    return Err(GlobError::EmptySegment);
                }
                pieces.push(Piece::Separator);
                continue;
            }
            '{' => {
                if braces.is_some() {
                    return Err(GlobError::NestedBraces);
                }
                braces = Some(vec![Vec::new()]);
                continue;
            }
            ',' => {
                let Some(alternatives) = &mut braces else {
                    return Err(GlobError::StrayComma);
                };
                if alternatives.last().is_some_and(Vec::is_empty) {
                    return Err(GlobError::EmptyAlternative);
                }
                alternatives.push(Vec::new());
                continue;
            }
            '}' => {
                let Some(alternatives) = braces.take() else {
                    return Err(GlobError::StrayBrace);
                };
                if alternatives.last().is_some_and(Vec::is_empty) {
                    return Err(GlobError::EmptyAlternative);
                }
                if alternatives.len() < 2 {
                    return Err(GlobError::SingleAlternative);
                }
                pieces.push(Piece::Braces(alternatives));
                continue;
            }
            '*' => Token::Star,
            '?' => Token::Any,
            '[' => match class(&mut chars)?.as_slice() {
                // A one-char class escapes that char.
                [(low, high)] if low == high => Token::Char(*low),
                ranges => Token::Class(ranges.to_vec()),
            },
            ']' => return Err(GlobError::StrayBracket),
            c if c.is_whitespace() && braces.is_some() => return Err(GlobError::WhitespaceInBraces),
            c if c.is_whitespace() => return Err(GlobError::Whitespace),
            '"' | '`' => return Err(GlobError::Quote),
            c => {
                for c in c.to_lowercase() {
                    push(&mut pieces, &mut braces, Token::Char(c));
                }
                continue;
            }
        };
        let last = match &braces {
            Some(alternatives) => alternatives.last().and_then(|tokens| tokens.last()),
            None => match pieces.last() {
                Some(Piece::Token(token)) => Some(token),
                _ => None,
            },
        };
        if token == Token::Star && last == Some(&Token::Star) {
            return Err(GlobError::ConsecutiveStars);
        }
        push(&mut pieces, &mut braces, token);
    }
    if braces.is_some() {
        return Err(GlobError::UnclosedBraces);
    }
    if matches!(pieces.last(), None | Some(Piece::Separator)) {
        return Err(GlobError::EmptySegment);
    }
    Ok(pieces)
}

/// Adds `token` to the open braces' last alternative, else to `pieces`.
fn push(pieces: &mut Vec<Piece>, braces: &mut Option<Vec<Vec<Token>>>, token: Token) {
    match braces.as_mut().and_then(|alternatives| alternatives.last_mut()) {
        Some(tokens) => tokens.push(token),
        None => pieces.push(Piece::Token(token)),
    }
}

/// Reads a class after its `[`, through its `]`, into folded ranges.
fn class(chars: &mut Peekable<Chars<'_>>) -> Result<Vec<(char, char)>, GlobError> {
    if matches!(chars.peek(), Some('!' | '^')) {
        return Err(GlobError::NegatedClass);
    }
    // A `]` first is a member.
    let mut written = Vec::new();
    loop {
        match chars.next() {
            None => return Err(GlobError::UnclosedClass),
            Some(']') if !written.is_empty() => break,
            Some(c) => written.push(c),
        }
    }
    let mut ranges = Vec::new();
    let mut at = 0;
    while at < written.len() {
        // A `-` first or last is a member.
        if at + 2 < written.len() && written[at + 1] == '-' {
            ranges.push(range(written[at], written[at + 2])?);
            at += 3;
        } else {
            let mut folded = written[at].to_lowercase();
            let (Some(member), None) = (folded.next(), folded.next()) else {
                return Err(GlobError::MultiCharMember);
            };
            ranges.push((member, member));
            at += 1;
        }
    }
    Ok(ranges)
}

/// Folds an ASCII range; both ends letters or both digits, low to high.
fn range(low: char, high: char) -> Result<(char, char), GlobError> {
    let (low, high) = (low.to_ascii_lowercase(), high.to_ascii_lowercase());
    let same_kind =
        (low.is_ascii_lowercase() && high.is_ascii_lowercase()) || (low.is_ascii_digit() && high.is_ascii_digit());
    if !same_kind || low > high {
        return Err(GlobError::BadRange);
    }
    Ok((low, high))
}

/// Builds one segment: `Exact` when every token is a literal char.
fn segment(pieces: &[Piece]) -> Result<Segment, GlobError> {
    let tokens: Vec<Token> = pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Token(token) => Some(token.clone()),
            Piece::Separator | Piece::Braces(_) => None,
        })
        .collect();
    if tokens.windows(2).any(|pair| pair == [Token::Star, Token::Star]) {
        return Err(GlobError::ConsecutiveStars);
    }
    let literal: Option<String> = tokens
        .iter()
        .map(|token| match token {
            Token::Char(c) => Some(*c),
            Token::Any | Token::Star | Token::Class(_) => None,
        })
        .collect();
    Ok(match literal {
        Some(text) => Segment::Exact(Literal(text)),
        None => Segment::Glob(Glob { tokens }),
    })
}

/// A malformed key; texts are value-free.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GlobError {
    /// A `[` with no `]` after it.
    #[error("unclosed character class; missing ], or write [[] for a literal [")]
    UnclosedClass,
    /// `[!…]` or `[^…]`.
    #[error("negated character classes ([!…], [^…]) are not supported yet")]
    NegatedClass,
    /// A range that is not ASCII letters or digits of one kind, low to high.
    #[error("invalid range in a character class; a range joins two ASCII letters or two digits, low to high")]
    BadRange,
    /// A class member that lowercases to more than one char.
    #[error("character class member lowercases to several characters; write it outside the class")]
    MultiCharMember,
    /// A `]` outside a class.
    #[error("stray ]; write []] for a literal ]")]
    StrayBracket,
    /// A `{` with no `}` after it.
    #[error("unclosed braces; missing }}, or write [{{] for a literal {{")]
    UnclosedBraces,
    /// A `}` outside braces.
    #[error("stray }}; write [}}] for a literal }}")]
    StrayBrace,
    /// A `,` outside braces.
    #[error("stray , outside braces; write [,] for a literal ,")]
    StrayComma,
    /// A `{` inside braces.
    #[error("nested braces are not supported")]
    NestedBraces,
    /// An alternative with no chars.
    #[error("empty alternative in braces")]
    EmptyAlternative,
    /// Braces holding one alternative.
    #[error("braces need at least two alternatives")]
    SingleAlternative,
    /// The separator inside braces.
    #[error("{0} inside braces; braces stay within one segment, or write [{0}] for a literal {0}")]
    SeparatorInBraces(char),
    /// More alternatives than [`MAX_ALTERNATIVES`].
    #[error("braces expand to more than {} alternatives", MAX_ALTERNATIVES)]
    TooManyAlternatives,
    /// A segment with no chars.
    #[error("empty segment")]
    EmptySegment,
    /// Two `*` in a row.
    #[error("consecutive * in a segment")]
    ConsecutiveStars,
    /// A whitespace char outside a class and braces.
    #[error("whitespace in a segment; write [ ] for a literal space")]
    Whitespace,
    /// A whitespace char inside braces, outside a class.
    #[error(
        "whitespace in braces; separate alternatives with a bare , as in {{a,b}}, or write [ ] for a literal space"
    )]
    WhitespaceInBraces,
    /// A `"` or `` ` `` outside a class.
    #[error("quotes are not supported; write the name as the catalog stores it, with [\"] or [`] for a literal quote")]
    Quote,
}
