//! Germany-specific recognizers (ISO 3166-1 alpha-3 `DEU`).

mod commercial_register;
mod driving_licence;
mod health_insurance;
mod id_card;
mod license_plate;
mod lifetime_physician_number;
mod medical_practice_id;
mod passport;
mod postcode;
mod social_security;
mod tax_id;
mod tax_number;

pub use commercial_register::commercial_register_deu;
pub use driving_licence::driving_licence_deu;
pub use health_insurance::health_insurance_deu;
pub use id_card::id_card_deu;
pub use license_plate::license_plate_deu;
pub use lifetime_physician_number::lifetime_physician_number_deu;
pub use medical_practice_id::medical_practice_id_deu;
pub use passport::passport_deu;
pub(crate) use postcode::CONTEXT as POSTCODE_DE_CONTEXT;
pub use postcode::postcode_deu;
pub use social_security::social_security_deu;
pub use tax_id::tax_id_deu;
pub use tax_number::tax_number_deu;

#[cfg(test)]
mod tests {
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
}
