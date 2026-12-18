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
#[cfg(test)]
mod tests;

pub(super) use commercial_register::commercial_register_deu;
pub(super) use driving_licence::driving_licence_deu;
pub(super) use health_insurance::health_insurance_deu;
pub(super) use id_card::id_card_deu;
pub(super) use license_plate::license_plate_deu;
pub(super) use lifetime_physician_number::lifetime_physician_number_deu;
pub(super) use medical_practice_id::medical_practice_id_deu;
pub(super) use passport::passport_deu;
pub(super) use postcode::CONTEXT as POSTCODE_DE_CONTEXT;
pub(super) use postcode::postcode_deu;
pub(super) use social_security::social_security_deu;
pub(super) use tax_id::tax_id_deu;
pub(super) use tax_number::tax_number_deu;
