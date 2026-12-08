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

pub use api_key::{api_key_aws_secret, api_key_strong};
pub use bic::bic_code;
pub use credit_card::credit_card;
pub use crypto::crypto;
pub use cvv::cvv;
pub use date_of_birth::date_of_birth;
pub use email::email;
pub use iban::iban;
pub use ip::ip_address;
pub use jwt_token::jwt_token;
pub use mac_address::mac_address;
pub use passport::passport;
pub use password_hash::password_hash;
pub use phone::phone_number;
pub use postcode::postcode;
pub use private_key::private_key;
pub use url::url;
