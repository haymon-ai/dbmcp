//! Recognizer catalog: region-based grouping (`generic/`, `{usa,gbr,can,eur,deu}/`).
//!
//! [`Recognizer`] is the generic regex/checksum recognizer used by every
//! built-in entity type. [`all`] returns the deterministic registration order.

pub mod can;
pub mod deu;
pub mod eur;
mod families;
pub mod gbr;
pub mod generic;
mod prelude;
mod recognizer;
mod registry;
pub mod usa;

pub use recognizer::Recognizer;
pub use registry::all;

// Flat re-exports preserve the `dbmcp_privacy::recognizers::<name>` public API.
pub use can::sin_can;
pub use deu::{
    commercial_register_deu, driving_licence_deu, health_insurance_deu, id_card_deu, license_plate_deu,
    lifetime_physician_number_deu, medical_practice_id_deu, passport_deu, postcode_deu, social_security_deu,
    tax_id_deu, tax_number_deu,
};
pub use eur::vat_number_eur;
pub use gbr::{
    bank_account_gbr, driving_licence_gbr, nhs_number_gbr, nino_gbr, passport_gbr, postcode_gbr, sort_code_gbr,
    vehicle_registration_gbr,
};
pub use generic::{
    api_key_aws_secret, api_key_strong, bic_code, credit_card, crypto, cvv, date_of_birth, email, iban, ip_address,
    jwt_token, mac_address, passport, password_hash, phone_number, postcode, private_key, url,
};
pub use usa::{
    bank_account_usa, bank_code_usa, driver_license_usa, itin_usa, mbi_usa, medical_license_usa, npi_usa, passport_usa,
    routing_number_usa, ssn_usa, tax_id_ein_usa,
};
