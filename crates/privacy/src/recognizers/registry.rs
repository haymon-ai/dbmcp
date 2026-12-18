//! [`all`]: the built-in recognizers in registration order.

use super::{Recognizer, can, deu, eur, gbr, generic, usa};

/// Return all built-in recognizers in registration order.
///
/// Order is load-bearing for overlap tie-breaks. The AWS-secret leg of
/// `API_KEY` ships as a separate keyword-context recognizer that shares the
/// `API_KEY` entity type but has a different validator profile.
#[must_use]
pub(crate) fn all() -> Vec<Recognizer> {
    vec![
        generic::email(),
        generic::credit_card(),
        generic::iban(),
        generic::bic_code(),
        generic::ip_address(),
        generic::url(),
        generic::phone_number(),
        generic::crypto(),
        usa::ssn_usa(),
        generic::mac_address(),
        gbr::bank_account_gbr(),
        generic::date_of_birth(),
        gbr::sort_code_gbr(),
        usa::routing_number_usa(),
        usa::bank_code_usa(),
        generic::cvv(),
        usa::itin_usa(),
        usa::tax_id_ein_usa(),
        gbr::nhs_number_gbr(),
        gbr::nino_gbr(),
        gbr::passport_gbr(),
        usa::passport_usa(),
        generic::passport(),
        can::sin_can(),
        eur::vat_number_eur(),
        generic::api_key_strong(),
        generic::api_key_aws_secret(),
        generic::jwt_token(),
        generic::private_key(),
        generic::password_hash(),
        usa::medical_license_usa(),
        usa::bank_account_usa(),
        usa::driver_license_usa(),
        usa::mbi_usa(),
        usa::npi_usa(),
        gbr::driving_licence_gbr(),
        gbr::postcode_gbr(),
        gbr::vehicle_registration_gbr(),
        deu::medical_practice_id_deu(),
        deu::commercial_register_deu(),
        deu::driving_licence_deu(),
        deu::health_insurance_deu(),
        deu::id_card_deu(),
        deu::license_plate_deu(),
        deu::lifetime_physician_number_deu(),
        deu::passport_deu(),
        deu::postcode_deu(),
        deu::social_security_deu(),
        deu::tax_id_deu(),
        deu::tax_number_deu(),
        // After `postcode_deu()`: on a tie at 0.4 this order makes it `POSTCODE_DE`.
        generic::postcode(),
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
        // No keyword list: matches stand on base score and validator alone.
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
