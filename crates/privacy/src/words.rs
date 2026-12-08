//! Word splitters feeding the context-aware boost in [`crate::context`].
//!
//! Two flavours:
//!
//! * [`push_key_words`] — JSON object keys. Splits on every
//!   non-alphanumeric char (`_`, `-`, `.`, whitespace, punctuation), where
//!   Latin letters meet another script (`顧客ssn`), splits camelCase / `PascalCase` at each new word
//!   (`socialSecurityNumber`, `SSNNumber`), and [folds](fold) the pieces, so
//!   snake, kebab, dotted and camel keys all yield matchable words. An
//!   all-lowercase glued key like `"customerphone"` stays one word.
//! * [`words`] — free-form text inside the boost window.
//!   Splits at each char that is not `char::is_alphanumeric || '_'`, mirroring Unicode
//!   `\w+` semantics for the inputs the boost actually sees, so
//!   multibyte word characters in keys like `naïve` stay intact.

pub(crate) fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Split `text` into Unicode word runs (`\w+`-style), case kept.
pub(crate) fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !is_word_char(c)).filter(|w| !w.is_empty())
}

/// Lowercase `word` and spell `ä`, `ö`, `ü`, `ß` as `ae`, `oe`, `ue`, `ss`.
///
/// Context keywords use the folded spelling, so `führerschein` and the
/// ASCII column name `fuehrerschein` match the same keyword.
pub(crate) fn fold(word: &str) -> String {
    let lower = word.to_lowercase();
    if !lower.contains(['ä', 'ö', 'ü', 'ß']) {
        return lower;
    }
    let mut out = String::with_capacity(lower.len() + 4);
    for c in lower.chars() {
        match c {
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            c => out.push(c),
        }
    }
    out
}

/// Push each folded word from `key` onto `path`.
///
/// Returns the number of words pushed so the caller can `truncate` the
/// path back to its pre-call length when the subtree is done.
pub(crate) fn push_key_words(path: &mut Vec<String>, key: &str) -> usize {
    let before = path.len();
    for tok in key.split(|c: char| !c.is_alphanumeric()) {
        let mut start = 0;
        let mut prev = None;
        for (at, c) in tok.char_indices() {
            if prev.is_some_and(|p| is_latin(p) != is_latin(c)) {
                push_camel_words(path, &tok[start..at]);
                start = at;
            }
            prev = Some(c);
        }
        push_camel_words(path, &tok[start..]);
    }
    path.len() - before
}

/// Whether `c` is in a Latin block (through Latin Extended-B, or Latin Extended Additional), ASCII digits included.
fn is_latin(c: char) -> bool {
    c < '\u{250}' || ('\u{1E00}'..='\u{1EFF}').contains(&c)
}

/// Push the folded words of `tok`, split at camelCase.
pub(crate) fn push_camel_words(out: &mut Vec<String>, tok: &str) {
    let mut start = 0;
    let mut prev = None;
    let mut chars = tok.char_indices().peekable();
    while let Some((at, cur)) = chars.next() {
        let next_lower = chars.peek().is_some_and(|&(_, c)| c.is_lowercase());
        // A word starts at a capital after a lower-case letter or a digit
        // (`customerPhone`, `line2Address`), or at the last capital of an
        // acronym that a lower-case run follows (`SSNNumber`).
        if let Some(prev) = prev
            && cur.is_uppercase()
            && (char::is_lowercase(prev) || char::is_numeric(prev) || (char::is_uppercase(prev) && next_lower))
        {
            out.push(fold(&tok[start..at]));
            start = at;
        }
        prev = Some(cur);
    }
    if start < tok.len() {
        out.push(fold(&tok[start..]));
    }
}

#[cfg(test)]
mod tests {
    use super::push_key_words;

    fn words(key: &str) -> Vec<String> {
        let mut out = Vec::new();
        push_key_words(&mut out, key);
        out
    }

    #[test]
    fn snake_case() {
        assert_eq!(words("customer_phone_number"), vec!["customer", "phone", "number"]);
    }

    #[test]
    fn kebab_case() {
        assert_eq!(words("customer-phone-number"), vec!["customer", "phone", "number"]);
    }

    #[test]
    fn dotted_path() {
        assert_eq!(words("user.phone.number"), vec!["user", "phone", "number"]);
    }

    #[test]
    fn screaming_snake() {
        assert_eq!(words("API_KEY_LOOKUP"), vec!["api", "key", "lookup"]);
    }

    #[test]
    fn camel_and_pascal_case_split_into_words() {
        assert_eq!(words("customerPhoneNumber"), vec!["customer", "phone", "number"]);
        assert_eq!(words("CustomerPhoneNumber"), vec!["customer", "phone", "number"]);
        assert_eq!(words("socialSecurityNumber"), vec!["social", "security", "number"]);
        assert_eq!(words("APIKey"), vec!["api", "key"]);
        assert_eq!(words("SSNNumber"), vec!["ssn", "number"]);
        assert_eq!(words("XMLHttpRequest"), vec!["xml", "http", "request"]);
        assert_eq!(words("line2Address"), vec!["line2", "address"]);
        assert_eq!(words("SSN"), vec!["ssn"]);
        assert_eq!(words("customerphone"), vec!["customerphone"]);
    }

    #[test]
    fn mixed_separators() {
        assert_eq!(
            words("user.contact-info_phone"),
            vec!["user", "contact", "info", "phone"]
        );
        assert_eq!(words("a b\tc\nd"), vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn empty_segments_dropped() {
        assert_eq!(words("__foo__bar__"), vec!["foo", "bar"]);
        assert_eq!(words(""), Vec::<String>::new());
    }

    #[test]
    fn non_ascii_letters_stay_in_the_word() {
        assert_eq!(words("naïveAPI"), vec!["naïve", "api"]);
        assert_eq!(words("número_documento"), vec!["número", "documento"]);
    }

    #[test]
    fn latin_and_other_scripts_split() {
        assert_eq!(words("顧客ssn"), vec!["顧客", "ssn"]);
        assert_eq!(words("телефонPhone"), vec!["телефон", "phone"]);
        assert_eq!(words("führerschein顧客"), vec!["fuehrerschein", "顧客"]);
    }

    #[test]
    fn umlauts_and_sharp_s_fold() {
        assert_eq!(words("führerscheinNummer"), vec!["fuehrerschein", "nummer"]);
        assert_eq!(words("STRAẞE"), vec!["strasse"]);
        assert_eq!(words("Körperschaftsteuer_Ärger"), vec!["koerperschaftsteuer", "aerger"]);
    }
}
