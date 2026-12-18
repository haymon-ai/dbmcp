//! United States-specific recognizers (ISO 3166-1 alpha-3 `USA`).

mod bank_account;
mod driver_license;
mod itin;
mod mbi;
mod medical_license;
mod npi;
mod passport;
mod routing_number;
mod ssn;
mod tax_id_ein;

pub(super) use bank_account::bank_account_usa;
pub(super) use driver_license::driver_license_usa;
pub(super) use itin::itin_usa;
pub(super) use mbi::mbi_usa;
pub(super) use medical_license::medical_license_usa;
pub(super) use npi::npi_usa;
pub(super) use passport::passport_usa;
pub(super) use routing_number::{bank_code_usa, routing_number_usa};
pub(super) use ssn::ssn_usa;
pub(super) use tax_id_ein::tax_id_ein_usa;
