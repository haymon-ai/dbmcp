//! United Kingdom-specific recognizers (ISO 3166-1 alpha-3 `GBR`).

mod bank_account;
mod driving_licence;
mod nhs_number;
mod nino;
mod passport;
mod postcode;
mod sort_code;
mod vehicle_registration;

pub(super) use bank_account::bank_account_gbr;
pub(super) use driving_licence::driving_licence_gbr;
pub(super) use nhs_number::nhs_number_gbr;
pub(super) use nino::nino_gbr;
pub(super) use passport::passport_gbr;
pub(super) use postcode::postcode_gbr;
pub(super) use sort_code::sort_code_gbr;
pub(super) use vehicle_registration::vehicle_registration_gbr;
