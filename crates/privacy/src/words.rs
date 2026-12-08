//! Word splitters feeding the context-aware boost in [`crate::context`].
//!
//! Two flavours:
//!
//! * [`push_key_words`] — JSON object keys. Splits on every
//!   non-word char and `_` (`-`, `.`, whitespace, punctuation), at
//!   camelCase / `PascalCase` (`socialSecurityNumber`, `SSNNumber`) and where
//!   Latin meets another script (`顧客ssn`), and [folds](fold) the pieces, so
//!   snake, kebab, dotted and camel keys all yield matchable words. An
//!   all-lowercase glued key like `"customerphone"` stays one word.
//! * [`words`] — free-form text inside the boost window.
//!   Splits at each char that is not [`is_word_char`], mirroring Unicode
//!   `\w+` semantics, so multibyte word characters like `naïve` stay intact.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Whether `c` belongs to a `\w` word, combining marks included (UTS #18).
pub(crate) fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || (!c.is_ascii() && is_combining_mark(c))
}

/// Split `text` into Unicode word runs (`\w+`-style), case kept.
pub(crate) fn words(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    text.split(|c: char| !is_word_char(c)).filter(|w| !w.is_empty())
}

/// Lowercase `word` and strip accents from Latin letters, like CLDR `Latin-ASCII`.
///
/// Decomposes the word, drops each combining mark after a Latin letter or
/// digit, and spells `ß æ œ þ ø ł đ ð ı` in ASCII. Other letters with no
/// decomposition (`ħ`) and marks on other scripts (`й`) stay, so `numéro`
/// and the column name `numero` match.
pub(crate) fn fold(word: &str) -> String {
    if word.is_ascii() {
        return word.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(word.len());
    let mut after_latin = false;
    for c in word.to_lowercase().nfd() {
        if is_combining_mark(c) {
            if !after_latin {
                out.push(c);
            }
            continue;
        }
        after_latin = is_latin(c);
        match c {
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            'þ' => out.push_str("th"),
            'ø' => out.push('o'),
            'ł' => out.push('l'),
            'đ' | 'ð' => out.push('d'),
            'ı' => out.push('i'),
            c => out.push(c),
        }
    }
    if out.is_ascii() { out } else { out.nfc().collect() }
}

/// Push each folded word from `key` onto `path`.
///
/// Returns the number of words pushed so the caller can `truncate` the
/// path back to its pre-call length when the subtree is done.
pub(crate) fn push_key_words(path: &mut Vec<String>, key: &str) -> usize {
    let before = path.len();
    for tok in key.split(|c: char| c == '_' || !is_word_char(c)) {
        push_camel_words(path, tok);
    }
    path.len() - before
}

/// Whether `c` is in a Latin block (U+0000–U+024F, U+1E00–U+1EFF).
fn is_latin(c: char) -> bool {
    c < '\u{250}' || ('\u{1E00}'..='\u{1EFF}').contains(&c)
}

/// Push the folded words of `tok`, split at camelCase and where Latin meets another script.
fn push_camel_words(out: &mut Vec<String>, tok: &str) {
    let mut start = 0;
    let mut prev = None;
    for (at, cur) in tok.char_indices() {
        // A mark belongs to the letter before it.
        if !cur.is_ascii() && is_combining_mark(cur) {
            continue;
        }
        let next_lower = || {
            tok[at + cur.len_utf8()..]
                .chars()
                .find(|&c| !is_combining_mark(c))
                .is_some_and(char::is_lowercase)
        };
        // A word starts at a capital after a lower-case letter or a digit
        // (`customerPhone`, `line2Address`), or at the last capital of an
        // acronym that a lower-case run follows (`SSNNumber`).
        if let Some(prev) = prev
            && (is_latin(prev) != is_latin(cur)
                || cur.is_uppercase()
                    && (char::is_lowercase(prev)
                        || char::is_numeric(prev)
                        || (char::is_uppercase(prev) && next_lower())))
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
        assert_eq!(words("naïveAPI"), vec!["naive", "api"]);
        assert_eq!(words("número_documento"), vec!["numero", "documento"]);
    }

    #[test]
    fn latin_and_other_scripts_split() {
        assert_eq!(words("顧客ssn"), vec!["顧客", "ssn"]);
        assert_eq!(words("телефонPhone"), vec!["телефон", "phone"]);
        assert_eq!(words("führerschein顧客"), vec!["fuhrerschein", "顧客"]);
    }

    #[test]
    fn latin_accents_fold_to_ascii() {
        assert_eq!(words("führerscheinNummer"), vec!["fuhrerschein", "nummer"]);
        assert_eq!(words("STRAẞE"), vec!["strasse"]);
        assert_eq!(words("Körperschaftsteuer_Ärger"), vec!["korperschaftsteuer", "arger"]);
        assert_eq!(words("numéro_NAS"), vec!["numero", "nas"]);
        assert_eq!(words("Łódź-Ørsted-Æble"), vec!["lodz", "orsted", "aeble"]);
        assert_eq!(words("İban"), vec!["iban"]);
    }

    #[test]
    fn decomposed_marks_stay_in_the_word() {
        assert_eq!(words("fu\u{308}hrerschein_nr"), vec!["fuhrerschein", "nr"]);
        assert_eq!(words("SSNU\u{308}bersicht"), vec!["ssn", "ubersicht"]);
    }

    #[test]
    fn text_words_keep_decomposed_marks() {
        assert_eq!(
            super::words("u\u{308}ber nr").collect::<Vec<_>>(),
            vec!["u\u{308}ber", "nr"]
        );
    }

    #[test]
    fn other_scripts_keep_their_marks() {
        assert_eq!(words("й"), vec!["й"]);
        assert_eq!(words("и\u{306}"), vec!["й"]);
    }
}
