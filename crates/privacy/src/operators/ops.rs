//! Operators that rewrite a single matched span.

use std::borrow::Cow;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::Entity;

use super::hash;

/// Label the column rules' hash subkey is derived over.
const RULE_KEY_LABEL: &[u8] = b"dbmcp privacy.rules hash key v1";

/// Algorithm used to rewrite a single PII span.
///
/// The derived `Debug` never shows the `Hash` key: `Hmac` prints `Hmac { ... }`.
#[derive(Debug, Clone)]
pub enum Operator {
    /// Replace the span with its entity placeholder `<{TYPE}>`.
    Replace,
    /// Replace each code point of the span with `*`.
    Mask,
    /// Replace the span with the empty string.
    Redact,
    /// Replace the span with a keyed token `<{TYPE}_{16 hex}>`.
    Hash {
        /// HMAC-SHA-256 state, already keyed; the raw key is not kept.
        mac: Hmac<Sha256>,
    },
}

impl Operator {
    /// Construct a keyed hash operator from the raw HMAC key bytes.
    ///
    /// Only the keyed HMAC state is kept, never `key` itself.
    ///
    /// # Panics
    ///
    /// Never in practice: HMAC accepts keys of any length.
    #[must_use]
    pub fn hash(key: &[u8]) -> Self {
        Self::Hash {
            mac: Hmac::new_from_slice(key).expect("HMAC accepts any key length"),
        }
    }

    /// Construct the column rules' hash operator, keyed by a subkey of `key`.
    ///
    /// The subkey is HMAC-SHA-256 under `key` over [`RULE_KEY_LABEL`], so
    /// rule tokens never equal the tokens [`Self::hash`] gives for `key`.
    /// Only the keyed HMAC state is kept, never `key` or the subkey.
    #[must_use]
    pub(crate) fn rule_hash(key: &[u8]) -> Self {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(RULE_KEY_LABEL);
        Self::hash(&mac.finalize().into_bytes())
    }

    pub(crate) fn apply<'a>(&'a self, entity: Entity, candidate: &str) -> Cow<'a, str> {
        match self {
            Self::Replace => Cow::Borrowed(entity.placeholder()),
            Self::Mask => Cow::Owned(candidate.chars().map(|_| '*').collect()),
            Self::Redact => Cow::Borrowed(""),
            Self::Hash { mac } => Cow::Owned(hash::apply(mac, entity, candidate)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Operator;
    use crate::Entity;

    #[test]
    fn rule_hash_differs_from_hash_under_the_same_key() {
        let key = b"0123456789abcdef0123456789abcdef";
        let span = "jane.doe@example.com";
        let global = Operator::hash(key).apply(Entity::EmailAddress, span).into_owned();
        let rule = Operator::rule_hash(key).apply(Entity::EmailAddress, span).into_owned();
        assert_eq!(global, "<EMAIL_ADDRESS_4e1f0dd69c51e84c>");
        assert_ne!(rule, global);
        assert_eq!(rule, Operator::rule_hash(key).apply(Entity::EmailAddress, span));
    }

    #[test]
    fn mask_writes_one_star_per_code_point() {
        let cases = [
            ("", ""),
            ("4111-1111-1111-1111", "*******************"),
            ("公司机密", "****"),
            ("café 🎉", "******"),
        ];
        for (span, masked) in cases {
            assert_eq!(Operator::Mask.apply(Entity::CreditCard, span), masked, "{span:?}");
        }
    }

    #[test]
    fn hash_debug_hides_the_key() {
        let key = "0123456789abcdef0123456789abcdef";
        let debug = format!("{:?}", Operator::hash(key.as_bytes()));
        assert_eq!(debug, "Hash { mac: Hmac { ... } }");
        assert!(!debug.contains(key));
    }
}
