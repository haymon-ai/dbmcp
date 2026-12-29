//! [`Validator`]: the built-in validators as a tagged enum.

use super::{
    aba_routing_usa, aws_secret, bic_country, crypto, ein_prefix_usa, health_insurance_deu, iban, icao_check_digit, ip,
    jwt_header, lifetime_physician_number_deu, luhn, luhn_sin_can, medical_license_usa, medical_practice_id_deu,
    mod11_nhs_gbr, npi_usa, private_key_type, social_security_deu, ssn_usa, tax_id_deu, vat_country_length_eur,
};
use crate::ValidationOutcome;

/// Validator dispatched by [`crate::Recognizer`] against every regex match.
#[derive(Debug)]
pub enum Validator {
    /// Default: abstain on every candidate.
    Noop,
    /// AWS secret access key: rejects low-entropy strings and AWS's example keys, never accepts.
    AwsSecret,
    AbaRoutingUsa,
    /// ISO 9362 BIC country code (ISO 3166 alpha-2 or `XK`).
    BicCountry,
    /// Bitcoin `Base58Check` (P2PKH/P2SH) and Bech32/Bech32m (segwit) checksum.
    Crypto,
    EinPrefixUsa,
    Iban,
    IpAddress,
    JwtHeader,
    /// Luhn checksum (12–19 digits).
    Luhn,
    /// Luhn checksum gated to 9 digits (Canadian SIN).
    LuhnSinCan,
    MedicalLicenseUsaDea,
    Mod11NhsGbr,
    NpiUsa,
    PrivateKeyType,
    SsnUsa,
    /// EU/UK VAT-number country-length, plus the German check digit.
    VatCountryLengthEur,
    /// German medical practice ID (Betriebsstättennummer / BSNR) structural check.
    MedicalPracticeIdDeu,
    /// German Krankenversicherungsnummer (KVNR) checksum.
    HealthInsuranceDeu,
    /// German lifetime physician number (Lebenslange Arztnummer / LANR) checksum.
    LifetimePhysicianNumberDeu,
    /// German Rentenversicherungsnummer (RVNR) checksum.
    SocialSecurityDeu,
    /// German Steueridentifikationsnummer ISO 7064 Mod 11, 10 checksum.
    TaxIdDeu,
    /// ICAO Doc 9303 check digit of a ten-character document number; abstains on other lengths.
    IcaoCheckDigit,
    /// Test-only: panics when invoked. Used to verify the redactor's
    /// fail-closed `catch_unwind` branch.
    #[cfg(test)]
    Panic,
}

impl Validator {
    #[must_use]
    pub fn validate(&self, candidate: &str) -> ValidationOutcome {
        match self {
            Self::Noop => ValidationOutcome::Unknown,
            Self::AwsSecret => aws_secret::validate(candidate),
            Self::AbaRoutingUsa => aba_routing_usa::validate(candidate),
            Self::BicCountry => bic_country::validate(candidate),
            Self::Crypto => crypto::validate(candidate),
            Self::EinPrefixUsa => ein_prefix_usa::validate(candidate),
            Self::Iban => iban::validate(candidate),
            Self::IpAddress => ip::validate(candidate),
            Self::JwtHeader => jwt_header::validate(candidate),
            Self::Luhn => luhn::validate(candidate),
            Self::LuhnSinCan => luhn_sin_can::validate(candidate),
            Self::MedicalLicenseUsaDea => medical_license_usa::validate(candidate),
            Self::Mod11NhsGbr => mod11_nhs_gbr::validate(candidate),
            Self::NpiUsa => npi_usa::validate(candidate),
            Self::PrivateKeyType => private_key_type::validate(candidate),
            Self::SsnUsa => ssn_usa::validate(candidate),
            Self::VatCountryLengthEur => vat_country_length_eur::validate(candidate),
            Self::MedicalPracticeIdDeu => medical_practice_id_deu::validate(candidate),
            Self::HealthInsuranceDeu => health_insurance_deu::validate(candidate),
            Self::LifetimePhysicianNumberDeu => lifetime_physician_number_deu::validate(candidate),
            Self::SocialSecurityDeu => social_security_deu::validate(candidate),
            Self::TaxIdDeu => tax_id_deu::validate(candidate),
            Self::IcaoCheckDigit => icao_check_digit::validate(candidate),
            #[cfg(test)]
            Self::Panic => panic!("intentional test panic"),
        }
    }

    /// Whether [`Self::validate`] can return [`ValidationOutcome::Valid`] and so lift a weak match.
    ///
    /// Exhaustive on purpose: a new variant must say whether it ever accepts.
    #[cfg(test)]
    pub(crate) const fn can_accept(&self) -> bool {
        match self {
            Self::Noop | Self::AwsSecret | Self::MedicalPracticeIdDeu | Self::Panic => false,
            Self::AbaRoutingUsa
            | Self::BicCountry
            | Self::Crypto
            | Self::EinPrefixUsa
            | Self::Iban
            | Self::IpAddress
            | Self::JwtHeader
            | Self::Luhn
            | Self::LuhnSinCan
            | Self::MedicalLicenseUsaDea
            | Self::Mod11NhsGbr
            | Self::NpiUsa
            | Self::PrivateKeyType
            | Self::SsnUsa
            | Self::VatCountryLengthEur
            | Self::HealthInsuranceDeu
            | Self::LifetimePhysicianNumberDeu
            | Self::SocialSecurityDeu
            | Self::TaxIdDeu
            | Self::IcaoCheckDigit => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Validator;
    use crate::ValidationOutcome;

    #[test]
    fn a_wrong_length_or_checksum_is_invalid() {
        let cases = [
            (Validator::HealthInsuranceDeu, "A12345678"),
            (Validator::HealthInsuranceDeu, "A1234567890"),
            (Validator::SocialSecurityDeu, "15070649C10"),
            (Validator::LifetimePhysicianNumberDeu, "12345660"),
            (Validator::LifetimePhysicianNumberDeu, "1234566010"),
            (Validator::MedicalPracticeIdDeu, "02123456"),
            (Validator::MedicalPracticeIdDeu, "0212345689"),
            (Validator::TaxIdDeu, "02345678903"),
            (Validator::TaxIdDeu, "1234567890"),
            (Validator::TaxIdDeu, "123456789030"),
            (Validator::NpiUsa, "1234567890"),
            (Validator::NpiUsa, "12345"),
            (Validator::NpiUsa, "12345678901"),
            (Validator::MedicalLicenseUsaDea, "AB"),
            (Validator::MedicalLicenseUsaDea, "AB12345"),
        ];
        for (validator, candidate) in cases {
            assert_eq!(
                validator.validate(candidate),
                ValidationOutcome::Invalid,
                "{validator:?} {candidate:?}"
            );
        }
    }
}
