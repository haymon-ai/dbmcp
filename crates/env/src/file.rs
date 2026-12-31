//! Env file parser.
//!
//! Supports `#` comment lines, `KEY=VAL` or `KEY: VAL`, an optional
//! `export ` prefix, a bare `KEY` that inherits a value, unquoted values cut
//! at ` #` and trimmed, single quotes literal, double quotes with shell
//! escapes, and multi-line quoted values (only blanks and a `#` comment may
//! follow the closing quote on its line). Unquoted and double-quoted values
//! get `${}` expansion. Errors are collected per line and never echo a value.

use std::fmt;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::template::{self, TemplateError};

/// A parsed env file: each key's value and 1-based line, in file order.
///
/// `Debug` shows the path and the key names, never a value.
#[derive(Clone)]
pub struct EnvFile {
    path: PathBuf,
    entries: IndexMap<String, (String, usize)>,
}

impl fmt::Debug for EnvFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvFile")
            .field("path", &self.path)
            .field("keys", &self.entries.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl EnvFile {
    /// Returns the path given to [`parse`], unchanged.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns whether the file sets no key.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the value of `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries.get(name).map(|(value, _)| value.as_str())
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(name, (value, _))| (name.as_str(), value.as_str()))
    }

    /// Returns the value of `name` and the line it was set on.
    #[must_use]
    pub fn get_with_line(&self, name: &str) -> Option<(&str, usize)> {
        self.entries.get(name).map(|(value, line)| (value.as_str(), *line))
    }
}

/// A parsed env file plus the `${}` warnings it produced.
#[derive(Debug)]
pub struct Parsed {
    pub file: EnvFile,
    /// One entry per unset `${}` reference.
    pub warnings: Vec<Unset>,
}

/// An unset variable that the value of a key read without an operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unset {
    /// 1-based line the key is set on.
    pub line: usize,
    pub key: String,
    /// The unset variable.
    pub name: String,
}

/// One bad statement of an env file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {reason}")]
pub struct LineError {
    /// 1-based line the statement starts on.
    pub line: usize,
    pub reason: LineReason,
}

/// Why a statement of an env file is bad.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LineReason {
    /// The statement cannot be split into a key and a value.
    #[error("{0}")]
    Syntax(&'static str),

    /// The value of `key` holds a `${}` reference that fails.
    #[error("{key}: {error}")]
    Template { key: String, error: TemplateError },
}

/// Parses env file `text` read from `path`.
///
/// `${}` references and bare `KEY` lines read `process` first, then earlier
/// keys of this file, then `earlier` (the env files read before this one).
///
/// # Errors
///
/// Returns one [`LineError`] per bad statement. An unterminated
/// quote stops parsing, since the rest of the file cannot be split reliably.
pub fn parse(
    path: &Path,
    text: &str,
    process: template::Lookup<'_>,
    earlier: template::Lookup<'_>,
) -> Result<Parsed, Vec<LineError>> {
    let syntax = |line, reason| LineError {
        line,
        reason: LineReason::Syntax(reason),
    };
    let text = text.trim_prefix('\u{feff}');
    let mut entries: IndexMap<String, (String, usize)> = IndexMap::new();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut pos = 0;
    while let Some(start) = statement_start(text, pos) {
        let line = line_of(text, start);
        let statement = strip_export(&text[start..]);
        let consumed = text.len() - statement.len();
        let key_scan = match scan_key(statement) {
            Ok(scan) => scan,
            Err(reason) => {
                errors.push(syntax(line, reason));
                pos = next_line(text, start);
                continue;
            }
        };
        let key = statement[..key_scan.key_end].trim_end();
        if key.contains(' ') {
            errors.push(syntax(line, "key cannot contain a space"));
            pos = next_line(text, start);
            continue;
        }
        let value_start = consumed + key_scan.value_start;
        let lookup = |name: &str| {
            process(name)
                .or_else(|| entries.get(name).map(|(value, _)| value.clone()))
                .or_else(|| earlier(name))
        };
        if key_scan.inherited {
            if let Some(value) = lookup(key) {
                entries.insert(key.to_owned(), (value, line));
            }
            pos = value_start;
            continue;
        }
        let value_start = value_start + leading_space(&text[value_start..]);
        let (raw, quote, end) = match extract_value(&text[value_start..]) {
            Ok((raw, quote, len)) => (raw, quote, value_start + len),
            Err(reason) => {
                errors.push(syntax(line, reason));
                break;
            }
        };
        pos = end;
        if quote.is_some() {
            let line_end = line_end(text, end);
            let rest = text[end..line_end].trim_start_matches(is_space);
            if !rest.is_empty() && !rest.starts_with('#') {
                errors.push(syntax(line, "unexpected text after quoted value"));
                pos = line_end;
                continue;
            }
        }
        let value = if quote == Some(b'\'') {
            raw
        } else {
            let mut unset = Vec::new();
            match template::substitute(&raw, &lookup, &mut unset) {
                Ok(value) => {
                    warnings.extend(unset.into_iter().map(|name| Unset {
                        line,
                        key: key.to_owned(),
                        name,
                    }));
                    value
                }
                Err(error) => {
                    let key = key.to_owned();
                    errors.push(LineError {
                        line,
                        reason: LineReason::Template { key, error },
                    });
                    continue;
                }
            }
        };
        entries.insert(key.to_owned(), (value, line));
    }
    if errors.is_empty() {
        Ok(Parsed {
            file: EnvFile {
                path: path.to_path_buf(),
                entries,
            },
            warnings,
        })
    } else {
        Err(errors)
    }
}

fn statement_start(text: &str, mut pos: usize) -> Option<usize> {
    loop {
        let offset = text[pos..].find(|c: char| !c.is_whitespace())?;
        pos += offset;
        if !text[pos..].starts_with('#') {
            return Some(pos);
        }
        pos += text[pos..].find('\n')?;
    }
}

fn line_end(text: &str, pos: usize) -> usize {
    text[pos..].find('\n').map_or(text.len(), |n| pos + n)
}

fn next_line(text: &str, pos: usize) -> usize {
    (line_end(text, pos) + 1).min(text.len())
}

fn line_of(text: &str, pos: usize) -> usize {
    text[..pos].matches('\n').count() + 1
}

fn strip_export(statement: &str) -> &str {
    match statement.strip_prefix("export") {
        Some(rest) if rest.starts_with(char::is_whitespace) => rest.trim_start_matches(is_space),
        _ => statement,
    }
}

struct KeyScan {
    key_end: usize,
    value_start: usize,
    inherited: bool,
}

/// Finds the end of the key; `:` and `=` start a value, a newline or EOF inherits.
fn scan_key(statement: &str) -> Result<KeyScan, &'static str> {
    for (i, c) in statement.char_indices() {
        match c {
            '=' | ':' | '\n' => {
                return Ok(KeyScan {
                    key_end: i,
                    value_start: i + 1,
                    inherited: c == '\n',
                });
            }
            '_' | '.' | '-' | '[' | ']' => {}
            c if is_space(c) || c.is_alphanumeric() => {}
            _ => return Err("unexpected character in variable name"),
        }
    }
    Ok(KeyScan {
        key_end: statement.len(),
        value_start: statement.len(),
        inherited: true,
    })
}

fn leading_space(text: &str) -> usize {
    text.len() - text.trim_start_matches(is_space).len()
}

/// Reads one value; returns the raw text, its quote byte if quoted, and the
/// number of bytes consumed.
fn extract_value(src: &str) -> Result<(String, Option<u8>, usize), &'static str> {
    let Some(&quote @ (b'"' | b'\'')) = src.as_bytes().first() else {
        let (line, consumed) = match src.find('\n') {
            Some(n) => (&src[..n], n + 1),
            None => (src, src.len()),
        };
        let value = line.split_once(" #").map_or(line, |(value, _)| value);
        return Ok((value.trim_end().to_owned(), None, consumed));
    };
    let bytes = src.as_bytes();
    let mut chars = Vec::new();
    let mut escaped = false;
    for (i, &c) in bytes.iter().enumerate().skip(1) {
        if c != quote {
            if !escaped && c == b'\\' {
                escaped = true;
                continue;
            }
            if escaped {
                escaped = false;
                chars.push(b'\\');
            }
            chars.push(c);
            continue;
        }
        if escaped {
            escaped = false;
            chars.push(c);
            continue;
        }
        let value = String::from_utf8(chars).expect("splits only at ASCII bytes");
        let value = if quote == b'"' { expand_escapes(&value) } else { value };
        return Ok((value, Some(quote), i + 1));
    }
    Err("unterminated quoted value")
}

/// Expands `\a \b \f \n \r \t \v \" \\`, `\$` (to `$$`), and `\0NNN` octal.
fn expand_escapes(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let (replacement, len) = match tail.as_bytes().get(1) {
            Some(b'a') => ("\u{7}".to_owned(), 2),
            Some(b'b') => ("\u{8}".to_owned(), 2),
            Some(b'f') => ("\u{c}".to_owned(), 2),
            Some(b'n') => ("\n".to_owned(), 2),
            Some(b'r') => ("\r".to_owned(), 2),
            Some(b't') => ("\t".to_owned(), 2),
            Some(b'v') => ("\u{b}".to_owned(), 2),
            Some(b'"') => ("\"".to_owned(), 2),
            Some(b'\\') => ("\\".to_owned(), 2),
            Some(b'$') => ("$$".to_owned(), 2),
            Some(b'0') => octal(tail),
            _ => ("\\".to_owned(), 1),
        };
        out.push_str(&replacement);
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

/// Expands `\0` plus exactly three octal digits; other `\0…` forms stay literal.
fn octal(tail: &str) -> (String, usize) {
    let digits = tail[2..].bytes().take(3).take_while(u8::is_ascii_digit).count();
    let matched = &tail[..2 + digits];
    let code = (digits == 3)
        .then(|| u32::from_str_radix(&tail[2..5], 8).ok())
        .flatten()
        .filter(|code| *code <= 0xff)
        .and_then(char::from_u32);
    match code {
        Some(c) => (c.to_string(), matched.len()),
        None => (matched.to_owned(), matched.len()),
    }
}

/// Blank characters other than line breaks.
fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{85}' | '\u{a0}')
}
