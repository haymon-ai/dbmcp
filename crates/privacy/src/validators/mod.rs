//! Checksum and shape validators, dispatched by [`Validator`].

mod aba_routing_usa;
mod aws_secret;
mod bic_country;
mod crypto;
mod digits;
mod ein_prefix_usa;
mod health_insurance_deu;
mod iban;
mod icao_check_digit;
mod ip;
mod iso7064;
mod jwt_header;
mod lifetime_physician_number_deu;
mod luhn;
mod luhn_sin_can;
mod medical_license_usa;
mod medical_practice_id_deu;
mod mod11_nhs_gbr;
mod npi_usa;
mod prelude;
mod private_key_type;
mod social_security_deu;
mod ssn_usa;
mod tax_id_deu;
mod validator;
mod vat_country_length_eur;

pub use validator::Validator;
