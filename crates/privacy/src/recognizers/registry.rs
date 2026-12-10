//! [`all`]: the built-in recognizers in registration order.

use super::{
    Recognizer, api_key_aws_secret, api_key_strong, bank_account_gbr, bank_account_usa, bank_code_usa, bic_code,
    commercial_register_deu, credit_card, crypto, cvv, date_of_birth, driver_license_usa, driving_licence_deu,
    driving_licence_gbr, email, health_insurance_deu, iban, id_card_deu, ip_address, itin_usa, jwt_token,
    license_plate_deu, lifetime_physician_number_deu, mac_address, mbi_usa, medical_license_usa,
    medical_practice_id_deu, nhs_number_gbr, nino_gbr, npi_usa, passport, passport_deu, passport_gbr, passport_usa,
    password_hash, phone_number, postcode, postcode_deu, postcode_gbr, private_key, routing_number_usa, sin_can,
    social_security_deu, sort_code_gbr, ssn_usa, tax_id_deu, tax_id_ein_usa, tax_number_deu, url, vat_number_eur,
    vehicle_registration_gbr,
};

/// Return all built-in recognizers in registration order.
///
/// Order is load-bearing for overlap tie-breaks. The AWS-secret leg of
/// `API_KEY` ships as a separate keyword-context recognizer that shares the
/// `API_KEY` entity type but has a different validator profile.
#[must_use]
pub fn all() -> Vec<Recognizer> {
    vec![
        email(),
        credit_card(),
        iban(),
        bic_code(),
        ip_address(),
        url(),
        phone_number(),
        crypto(),
        ssn_usa(),
        mac_address(),
        bank_account_gbr(),
        date_of_birth(),
        sort_code_gbr(),
        routing_number_usa(),
        bank_code_usa(),
        cvv(),
        itin_usa(),
        tax_id_ein_usa(),
        nhs_number_gbr(),
        nino_gbr(),
        passport_gbr(),
        passport_usa(),
        passport(),
        sin_can(),
        vat_number_eur(),
        api_key_strong(),
        api_key_aws_secret(),
        jwt_token(),
        private_key(),
        password_hash(),
        medical_license_usa(),
        bank_account_usa(),
        driver_license_usa(),
        mbi_usa(),
        npi_usa(),
        driving_licence_gbr(),
        postcode_gbr(),
        vehicle_registration_gbr(),
        medical_practice_id_deu(),
        commercial_register_deu(),
        driving_licence_deu(),
        health_insurance_deu(),
        id_card_deu(),
        license_plate_deu(),
        lifetime_physician_number_deu(),
        passport_deu(),
        postcode_deu(),
        social_security_deu(),
        tax_id_deu(),
        tax_number_deu(),
        // After `postcode_deu()`: on a tie at 0.4 this order makes it `POSTCODE_DE`.
        postcode(),
    ]
}

#[cfg(test)]
mod tests {
    use super::all;
    use crate::pattern::Pattern;

    #[test]
    fn all_returns_nonzero_recognizers() {
        assert!(!all().is_empty());
    }

    #[test]
    fn every_context_required_pattern_has_keywords() {
        // Without keywords the context pass would drop every such match.
        for r in all() {
            if r.patterns().iter().any(Pattern::requires_context) {
                assert!(
                    !r.context().is_empty(),
                    "{} requires context but has no keywords",
                    r.name()
                );
            }
        }
    }

    #[test]
    fn every_cue_and_weak_word_has_a_keyword_to_join() {
        // A cue only adds to a keyword, and a weak word counts only beside a cue.
        for r in all() {
            if !r.cues().is_empty() {
                assert!(!r.context().is_empty(), "{} has cues but no keywords", r.name());
            }
            if !r.weak_context().is_empty() {
                assert!(!r.cues().is_empty(), "{} has weak words but no cues", r.name());
            }
        }
    }

    #[test]
    fn every_non_opt_out_recognizer_in_all_has_context() {
        // Opt-out recognizers: entities with no upstream context-keyword
        // reference list in our published source catalogue. The context-aware
        // scoring pass simply does not boost these — matches surface only on
        // their base score / validator outcome.
        const OPT_OUT: &[&str] = &[
            "ApiKeyRecognizer",
            "JwtTokenRecognizer",
            "PrivateKeyRecognizer",
            "PasswordHashRecognizer",
        ];
        let mut missing = Vec::new();
        for r in all() {
            if OPT_OUT.contains(&r.name()) {
                assert!(
                    r.context().is_empty(),
                    "{} listed as opt-out but ships a context list",
                    r.name()
                );
            } else if r.context().is_empty() {
                missing.push(r.name().to_owned());
            }
        }
        assert!(
            missing.is_empty(),
            "recognizers missing context list (not opt-out): {missing:?}"
        );
    }
}
