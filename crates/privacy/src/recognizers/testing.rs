//! Case tables for the recognizer unit tests.

use super::Recognizer;

/// One input text and the matched text and score of each match, in order.
pub(crate) type Case<'a> = (&'a str, &'a [(&'a str, f32)]);

/// Assert that `recognizer` finds exactly the expected matches in each case.
pub(crate) fn assert_cases(recognizer: &Recognizer, cases: &[Case<'_>]) {
    check(recognizer, cases, false);
}

/// Like [`assert_cases`], but after overlap resolution, as the redactor sees the matches.
pub(crate) fn assert_resolved_cases(recognizer: &Recognizer, cases: &[Case<'_>]) {
    check(recognizer, cases, true);
}

fn check(recognizer: &Recognizer, cases: &[Case<'_>], resolve: bool) {
    for (input, expected) in cases {
        let mut results = recognizer.analyze(input);
        if resolve {
            results = crate::overlap::resolve(input, results);
        }
        let found: Vec<(&str, f32)> = results
            .into_iter()
            .map(|r| (&input[r.start..r.end], r.score.as_f32()))
            .collect();
        assert_eq!(found, expected.to_vec(), "input {input:?}");
    }
}
