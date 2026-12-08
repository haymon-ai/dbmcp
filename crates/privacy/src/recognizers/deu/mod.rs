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
    use super::*;

    /// German words whose `ae`, `oe` or `ue` is no umlaut.
    const VOWEL_PAIRS: &[&str] = &["steuer", "neue"];

    /// `keyword` with each umlaut spelling `ae`, `oe`, `ue` written as its bare vowel.
    fn bare(keyword: &str) -> String {
        let mut out = keyword.to_owned();
        for (i, pair) in VOWEL_PAIRS.iter().enumerate() {
            out = out.replace(pair, &format!("#{i}"));
        }
        out = out.replace("ae", "a").replace("oe", "o").replace("ue", "u");
        for (i, pair) in VOWEL_PAIRS.iter().enumerate() {
            out = out.replace(&format!("#{i}"), pair);
        }
        out
    }

    #[test]
    fn umlaut_keywords_have_their_bare_vowel_twin() {
        let recognizers = [
            commercial_register_deu(),
            driving_licence_deu(),
            health_insurance_deu(),
            id_card_deu(),
            license_plate_deu(),
            lifetime_physician_number_deu(),
            medical_practice_id_deu(),
            passport_deu(),
            postcode_deu(),
            social_security_deu(),
            tax_id_deu(),
            tax_number_deu(),
        ];
        for recognizer in &recognizers {
            let keywords = recognizer.context();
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
