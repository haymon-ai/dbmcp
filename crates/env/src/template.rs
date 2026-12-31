//! `${}` variable substitution.
//!
//! Supports `$VAR`, `${VAR}`,
//! `${VAR:-default}` / `${VAR-default}`, `${VAR:+alt}` / `${VAR+alt}`,
//! `${VAR:?err}` / `${VAR?err}`, nesting inside the default and alternate
//! text, and `$$` as a literal `$`. A `$` followed by anything else
//! stays literal; a malformed `${` is an error. Unset plain references
//! become `""` and are reported back so the caller can warn.
//!
//! [`variables`] and [`is_reference`] read a template by the same grammar,
//! so a check on the names a text reads sees what [`substitute`] resolves.

use std::collections::BTreeSet;

/// A substitution that cannot be completed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    /// A `${` that does not form a valid reference.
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
    walk(template, &mut Visit::Resolve { lookup, unset })
}

/// Every variable name `template` can read, in any branch.
///
/// The default, alternate and required-error texts are all read, whatever
/// the env holds, so the set is the most any env makes [`substitute`] look up.
///
/// # Errors
///
/// Returns [`TemplateError::Invalid`] for a malformed `${` in any branch.
pub fn variables(template: &str) -> Result<BTreeSet<String>, TemplateError> {
    let mut names = BTreeSet::new();
    walk(template, &mut Visit::Collect(&mut names))?;
    Ok(names)
}

/// Whether `template` is one plain reference, `$NAME` or `${NAME}`, and nothing else.
///
/// Such a text resolves to exactly the variable's value, never to text it holds itself.
#[must_use]
pub fn is_reference(template: &str) -> bool {
    let bytes = template.as_bytes();
    let name = match bytes {
        [b'$', b'{', .., b'}'] => &bytes[2..bytes.len() - 1],
        [b'$', ..] => &bytes[1..],
        _ => return false,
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
}

fn walk(template: &str, visit: &mut Visit<'_, '_>) -> Result<String, TemplateError> {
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
                let (value, end) = braced(template, i, visit)?;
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
fn braced(template: &str, start: usize, visit: &mut Visit<'_, '_>) -> Result<(String, usize), TemplateError> {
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
            // The operator text is greedy and stops at a newline: the match
            // runs to the last `}` on the line; text after the first balanced
            // `}` is substituted again and appended.
            let line_end = template[op_start..].find('\n').map_or(template.len(), |n| op_start + n);
            let last = template[op_start + 1..line_end]
                .rfind('}')
                .map(|n| op_start + 1 + n)
                .ok_or(TemplateError::Invalid)?;
            let matched = &template[start..=last];
            let (body, rest) = match first_brace_closing(matched) {
                Some(close) => (&matched[2..close], &matched[close + 1..]),
                None => (&matched[2..matched.len() - 1], ""),
            };
            let operator = &body[name.len()..];
            let (op, arg) = if operator.starts_with(':') {
                operator.split_at(2)
            } else {
                operator.split_at(1)
            };
            let value = apply(name, op, arg, visit)?;
            let rest = walk(rest, visit)?;
            Ok((value + &rest, last + 1))
        }
        _ => Err(TemplateError::Invalid),
    }
}

/// Applies one operator; `arg` is walked only when it is used, or always when collecting.
fn apply(name: &str, op: &str, arg: &str, visit: &mut Visit<'_, '_>) -> Result<String, TemplateError> {
    let lookup = match visit {
        Visit::Resolve { lookup, .. } => *lookup,
        Visit::Collect(names) => {
            names.insert(name.to_owned());
            walk(arg, visit)?;
            return Ok(String::new());
        }
    };
    let value = lookup(name);
    let empty_or_unset = value.as_deref().is_none_or(str::is_empty);
    match op {
        ":-" if empty_or_unset => walk(arg, visit),
        "-" if value.is_none() => walk(arg, visit),
        ":+" if !empty_or_unset => walk(arg, visit),
        "+" if value.is_some() => walk(arg, visit),
        ":?" if empty_or_unset => Err(missing(name, arg, visit)?),
        "?" if value.is_none() => Err(missing(name, arg, visit)?),
        _ => Ok(value.unwrap_or_default()),
    }
}

/// Checks that `arg` is a valid template, then keeps it as written in the error.
fn missing(name: &str, arg: &str, visit: &mut Visit<'_, '_>) -> Result<TemplateError, TemplateError> {
    walk(arg, visit)?;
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
    }
}

/// Finds the `}` closing the first `{`, skipping the byte after each `{`.
fn first_brace_closing(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut open = 0_usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'}' {
            open = open.saturating_sub(1);
            if open == 0 {
                return Some(i);
            }
        }
        if bytes[i] == b'{' {
            open += 1;
            i += 1;
        }
        i += 1;
    }
    None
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
