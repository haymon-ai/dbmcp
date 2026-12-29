//! `LIFETIME_PHYSICIAN_NUMBER_DE` recognizer (Lebenslange Arztnummer / LANR, KBV weighted checksum).

use crate::recognizers::prelude::*;

const CONTEXT: &[&str] = &[
    "arztnummer",
    "lanr",
    "lebenslange arztnummer",
    "arzt-nr",
    "arzt nr",
    "arzt-nummer",
    "vertragsarzt",
    "kassenarzt",
    "niedergelassener arzt",
    "kbv",
    "kassenaerztliche vereinigung",
    "kassenarztliche vereinigung",
    "kv-nummer",
    "behandelnder arzt",
    "hausarzt",
    "facharzt",
];

/// Build the `LIFETIME_PHYSICIAN_NUMBER_DE` recognizer.
#[must_use]
pub fn lifetime_physician_number_deu() -> Recognizer {
    let pattern = Pattern::new("DE Lifetime Physician Number", r"\b\d{9}\b", Score::from_static(0.3))
        .expect("static DE lifetime physician number pattern compiles")
        .requiring_context();
    Recognizer::new(Entity::LifetimePhysicianNumberDe, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("LifetimePhysicianNumberDeuRecognizer")
        .with_validator(Validator::LifetimePhysicianNumberDeu)
        .with_category(Category::Government)
        .with_context(CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::lifetime_physician_number_deu;
    use crate::recognizers::testing::assert_cases;

    #[test]
    fn recognizes_lifetime_physician_number_deu() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("123456601", &[("123456601", 1.0)]),
            ("234567701", &[("234567701", 1.0)]),
            ("100000601", &[("100000601", 1.0)]),
            ("987654401", &[("987654401", 1.0)]),
            ("555555501", &[("555555501", 1.0)]),
            ("999999901", &[("999999901", 1.0)]),
            ("LANR: 123456601 des behandelnden Arztes.", &[("123456601", 1.0)]),
            ("Arztnummer 987654401 auf dem Rezept.", &[("987654401", 1.0)]),
            ("123456901", &[]),
            ("234567601", &[]),
            ("100000401", &[]),
            ("12345660", &[]),
            ("1234566010", &[]),
            ("", &[]),
        ];
        assert_cases(&lifetime_physician_number_deu(), cases);
    }
}
