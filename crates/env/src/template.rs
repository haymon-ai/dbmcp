//! `${}` variable substitution.
//!
//! Supports `$VAR`, `${VAR}`,
//! `${VAR:-default}` / `${VAR-default}`, `${VAR:+alt}` / `${VAR+alt}`,
//! `${VAR:?err}` / `${VAR?err}`, nesting inside the default and alternate
//! text, and `$$` as a literal `$`. A `$` followed by anything else
//! stays literal; a malformed `${` is an error, and so is a branch nested
//! deeper than [`MAX_DEPTH`]. Unset plain references become `""` and are
//! reported back so the caller can warn.
//!
//! [`variables`], [`is_reference`] and [`literal`] read a template by the same grammar.

use std::collections::BTreeSet;

/// Most levels a default, alternate or required-error text can nest: each level is a stack frame.
pub const MAX_DEPTH: usize = 32;

/// A substitution that cannot be completed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    /// A `${` that does not form a valid reference, or a branch nested deeper than [`MAX_DEPTH`].
    #[error("invalid interpolation format; escape a literal $ as $$")]
    Invalid,

    /// A `?` / `:?` reference whose variable is unset (or empty for `:?`).
    #[error("required variable {name} is missing a value{}", reason_suffix(.reason))]
    MissingRequired {
        /// Variable name.
        name: String,
        /// User-written error text, as written: `${}` in it is not substituted.
        reason: String,
    },
}

fn reason_suffix(reason: &str) -> String {
    if reason.is_empty() {
        String::new()
    } else {
        format!(": {reason}")
    }
}

/// Looks up a variable; `None` means unset.
pub type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Substitutes every reference in `template`.
///
/// Names of unset variables that were read without an operator are
/// appended to `unset`.
///
/// # Errors
///
/// Returns the first [`TemplateError`] in `template`.
pub fn substitute(template: &str, lookup: Lookup<'_>, unset: &mut Vec<String>) -> Result<String, TemplateError> {
    walk(template, 0, &mut Visit::Resolve { lookup, unset })
}

/// Every variable name `template` can read, in any branch: the most [`substitute`] looks up under any env.
///
/// # Errors
///
/// Returns [`TemplateError::Invalid`] for a malformed `${` or too deep a nest in any branch,
/// also in one [`substitute`] skips.
pub fn variables(template: &str) -> Result<BTreeSet<String>, TemplateError> {
    let mut names = BTreeSet::new();
    walk(template, 0, &mut Visit::Collect(&mut names))?;
    Ok(names)
}

/// The text [`substitute`] gives under every env that leaves the `unset` names unset.
///
/// `None` when that text depends on another variable.
///
/// # Errors
///
/// Returns a [`TemplateError`] when every such env gives one. A malformed `${` inside an operator
/// text passes where [`substitute`] can skip that text.
pub fn literal(template: &str, unset: &dyn Fn(&str) -> bool) -> Result<Option<String>, TemplateError> {
    let mut reads = false;
    let text = walk(
        template,
        0,
        &mut Visit::Skip {
            unset,
            reads: &mut reads,
        },
    )?;
    Ok((!reads).then_some(text))
}

/// Whether `template` is one plain reference, `$NAME` or `${NAME}`, and nothing else.
#[must_use]
pub fn is_reference(template: &str) -> bool {
    let ([b'$', b'{', name @ .., b'}'] | [b'$', name @ ..]) = template.as_bytes() else {
        return false;
    };
    name.first().copied().is_some_and(is_name_start) && name_end(name, 0) == name.len()
}

/// How a walk treats each reference.
enum Visit<'a, 'b> {
    /// Looks each name up and takes the branch its value selects.
    Resolve {
        lookup: Lookup<'a>,
        unset: &'b mut Vec<String>,
    },
    /// Looks nothing up, takes every branch, and records each name.
    Collect(&'b mut BTreeSet<String>),
    /// Resolves the `unset` names, takes no branch of another, and records whether there is one.
    Skip {
        unset: &'a dyn Fn(&str) -> bool,
        reads: &'b mut bool,
    },
}

/// `depth` counts the operator texts around `template`.
fn walk(template: &str, depth: usize, visit: &mut Visit<'_, '_>) -> Result<String, TemplateError> {
    if depth > MAX_DEPTH {
        return Err(TemplateError::Invalid);
    }
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut literal_start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'$' {
            i += 1;
            continue;
        }
        out.push_str(&template[literal_start..i]);
        match bytes.get(i + 1) {
            Some(b'$') => {
                out.push('$');
                i += 2;
            }
            Some(&c) if is_name_start(c) => {
                let end = name_end(bytes, i + 1);
                out.push_str(&plain(&template[i + 1..end], visit));
                i = end;
            }
            Some(b'{') => {
                let (value, end) = braced(template, i, depth, visit)?;
                out.push_str(&value);
                i = end;
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
        literal_start = i;
    }
    out.push_str(&template[literal_start..]);
    Ok(out)
}

/// Resolves the `${…}` starting at `start`; returns its value and end offset.
fn braced(
    template: &str,
    start: usize,
    depth: usize,
    visit: &mut Visit<'_, '_>,
) -> Result<(String, usize), TemplateError> {
    let bytes = template.as_bytes();
    let name_start = start + 2;
    if !bytes.get(name_start).copied().is_some_and(is_name_start) {
        return Err(TemplateError::Invalid);
    }
    let name_end = name_end(bytes, name_start);
    let name = &template[name_start..name_end];
    let op_start = if bytes.get(name_end) == Some(&b':') {
        name_end + 1
    } else {
        name_end
    };
    match bytes.get(op_start) {
        Some(b'}') if op_start == name_end => Ok((plain(name, visit), name_end + 1)),
        Some(b'-' | b'+' | b'?') => {
            let close = start + closing_brace(&template[start..]).ok_or(TemplateError::Invalid)?;
            let operator = &template[name_end..close];
            let (op, arg) = if operator.starts_with(':') {
                operator.split_at(2)
            } else {
                operator.split_at(1)
            };
            Ok((apply(name, op, arg, depth + 1, visit)?, close + 1))
        }
        _ => Err(TemplateError::Invalid),
    }
}

/// Applies one operator; `arg` is walked only when it is used.
fn apply(name: &str, op: &str, arg: &str, depth: usize, visit: &mut Visit<'_, '_>) -> Result<String, TemplateError> {
    let value = match visit {
        Visit::Resolve { lookup, .. } => lookup(name),
        Visit::Collect(names) => {
            names.insert(name.to_owned());
            walk(arg, depth, visit)?;
            return Ok(String::new());
        }
        Visit::Skip { unset, .. } if unset(name) => None,
        Visit::Skip { reads, .. } => {
            **reads = true;
            return Ok(String::new());
        }
    };
    let empty_or_unset = value.as_deref().is_none_or(str::is_empty);
    match op {
        ":-" if empty_or_unset => walk(arg, depth, visit),
        "-" if value.is_none() => walk(arg, depth, visit),
        ":+" if !empty_or_unset => walk(arg, depth, visit),
        "+" if value.is_some() => walk(arg, depth, visit),
        ":?" if empty_or_unset => Err(missing(name, arg, depth, visit)?),
        "?" if value.is_none() => Err(missing(name, arg, depth, visit)?),
        _ => Ok(value.unwrap_or_default()),
    }
}

/// Checks that `arg` is a valid template, then keeps it as written in the error.
fn missing(name: &str, arg: &str, depth: usize, visit: &mut Visit<'_, '_>) -> Result<TemplateError, TemplateError> {
    walk(arg, depth, visit)?;
    Ok(TemplateError::MissingRequired {
        name: name.to_owned(),
        reason: arg.to_owned(),
    })
}

fn plain(name: &str, visit: &mut Visit<'_, '_>) -> String {
    match visit {
        Visit::Resolve { lookup, unset } => lookup(name).unwrap_or_else(|| {
            unset.push(name.to_owned());
            String::new()
        }),
        Visit::Collect(names) => {
            names.insert(name.to_owned());
            String::new()
        }
        Visit::Skip { unset, reads } => {
            **reads |= !unset(name);
            String::new()
        }
    }
}

/// The `}` closing the first `{` on the first line of `s` (the byte after each `{` is skipped), else the last `}` on that line.
fn closing_brace(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut open = 0_usize;
    let mut last = None;
    let mut i = 0;
    while i < bytes.len() && bytes[i] != b'\n' {
        if bytes[i] == b'}' {
            last = Some(i);
            open = open.saturating_sub(1);
            if open == 0 {
                break;
            }
        }
        if bytes[i] == b'{' {
            open += 1;
            i += 1;
            match bytes.get(i) {
                Some(b'}') => last = Some(i),
                Some(b'\n') | None => break,
                Some(_) => {}
            }
        }
        i += 1;
    }
    last
}

fn is_name_start(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphabetic()
}

fn name_end(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|c| !(*c == b'_' || c.is_ascii_alphanumeric()))
        .map_or(bytes.len(), |n| start + n)
}
