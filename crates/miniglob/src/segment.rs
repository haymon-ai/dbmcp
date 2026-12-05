//! One folded key segment: plain text or a pattern.

/// One folded key segment, matched against one folded name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Segment {
    /// Plain literal text, folded.
    Exact(Literal),
    /// Holds `*`, `?` or a class.
    Glob(Glob),
}

impl Segment {
    /// Folds `text` into an `Exact` segment; `*` stays plain text.
    #[must_use]
    pub fn exact(text: &str) -> Self {
        Self::Exact(Literal(crate::fold(text)))
    }

    /// Matches a folded name.
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        match self {
            Self::Exact(literal) => literal.0 == name,
            Self::Glob(glob) => run(&glob.tokens, name.chars()),
        }
    }

    /// The text of an `Exact` segment.
    #[must_use]
    pub fn as_exact(&self) -> Option<&str> {
        match self {
            Self::Exact(literal) => Some(&literal.0),
            Self::Glob(_) => None,
        }
    }
}

/// Folded literal text; built by [`Segment::exact`] and by parsing a key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Literal(pub(crate) String);

/// A folded segment holding at least one `*`, `?` or class.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Glob {
    pub(crate) tokens: Vec<Token>,
}

/// One piece of a [`Glob`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Token {
    /// One folded literal char.
    Char(char),
    /// Exactly one char of the folded name: `İ` folds to two (`i̇`).
    Any,
    /// Any run of chars, including none.
    Star,
    /// One char within any of the inclusive, folded ranges.
    Class(Vec<(char, char)>),
}

/// Matches `pattern` against `subject`, backtracking to the last `*` on a mismatch.
fn run(pattern: &[Token], mut subject: std::str::Chars<'_>) -> bool {
    let mut token = 0;
    // The last `*` seen and the subject it resumes from.
    let mut star: Option<(usize, std::str::Chars<'_>)> = None;
    loop {
        let rest = subject.clone();
        let Some(next) = subject.next() else {
            break;
        };
        match pattern.get(token) {
            Some(Token::Star) => {
                star = Some((token, rest.clone()));
                token += 1;
                subject = rest;
                continue;
            }
            Some(Token::Any) => {
                token += 1;
                continue;
            }
            Some(Token::Class(ranges)) if ranges.iter().any(|&(low, high)| (low..=high).contains(&next)) => {
                token += 1;
                continue;
            }
            Some(Token::Char(c)) if next == *c => {
                token += 1;
                continue;
            }
            _ => {}
        }
        let Some((star_at, from)) = &mut star else {
            return false;
        };
        from.next();
        token = *star_at + 1;
        subject = from.clone();
    }
    pattern[token..].iter().all(|token| *token == Token::Star)
}
