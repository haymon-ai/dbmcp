//! Region-neutral recognizers.

mod api_key;
mod bic;
mod credit_card;
mod crypto;
mod cvv;
mod date_of_birth;
mod email;
mod iban;
mod ip;
mod jwt_token;
mod mac_address;
mod passport;
mod password_hash;
mod phone;
mod postcode;
mod private_key;
mod url;

pub(super) use api_key::{api_key_aws_secret, api_key_strong};
pub(super) use bic::bic_code;
pub(super) use credit_card::credit_card;
pub(super) use crypto::crypto;
pub(super) use cvv::cvv;
pub(super) use date_of_birth::date_of_birth;
pub(super) use email::email;
pub(super) use iban::iban;
pub(super) use ip::ip_address;
pub(super) use jwt_token::jwt_token;
pub(super) use mac_address::mac_address;
pub(super) use passport::passport;
pub(super) use password_hash::password_hash;
pub(super) use phone::phone_number;
pub(super) use postcode::postcode;
pub(super) use private_key::private_key;
pub(super) use url::url;
