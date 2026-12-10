//! Umlaut keywords of the German recognizers need their bare-vowel twin.

/// `keyword` with each umlaut spelling `ae`, `oe`, `ue` written as its bare vowel.
///
/// Uppercase shields the real vowel pairs in `steuer` and `neue`; keywords are lowercase.
fn bare(keyword: &str) -> String {
    keyword
        .replace("steuer", "STEUER")
        .replace("neue", "NEUE")
        .replace("ae", "a")
        .replace("oe", "o")
        .replace("ue", "u")
        .to_lowercase()
}

#[test]
fn umlaut_keywords_have_their_bare_vowel_twin() {
    for recognizer in crate::recognizers::all().iter().filter(|r| r.name().contains("Deu")) {
        for keywords in [recognizer.context(), recognizer.cues()] {
            for keyword in keywords {
                let twin = bare(keyword);
                assert!(
                    twin == *keyword || keywords.contains(&twin.as_str()),
                    "{}: {keyword:?} needs {twin:?}",
                    recognizer.name()
                );
            }
        }
    }
}
