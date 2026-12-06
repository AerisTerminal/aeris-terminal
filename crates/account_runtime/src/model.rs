//! `Aeris`-owned account and plan identity.

use core::fmt;
use std::error::Error;

/// Maximum serialized length for an account identifier.
pub const MAXIMUM_ACCOUNT_ID_BYTES: usize = 128;
/// Maximum display-name length carried in a sanitized account view.
pub const MAXIMUM_PROFILE_NAME_BYTES: usize = 128;
/// Maximum email length carried in a sanitized account view.
pub const MAXIMUM_PROFILE_EMAIL_BYTES: usize = 320;
/// Maximum photo-URL length carried in a sanitized account view.
pub const MAXIMUM_PROFILE_PHOTO_URL_BYTES: usize = 2048;

/// Canonical `Aeris` account identity: the identity provider's verified
/// subject. Email and other profile claims are display data, never this value.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AccountId(String);

impl AccountId {
    /// Creates an account identifier from a verified subject.
    ///
    /// # Errors
    ///
    /// Returns [`AccountValidationError`] when the value is empty or too long.
    pub fn try_new(value: impl Into<String>) -> Result<Self, AccountValidationError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(AccountValidationError::EmptyAccountId);
        }
        if value.len() > MAXIMUM_ACCOUNT_ID_BYTES {
            return Err(AccountValidationError::AccountIdTooLong);
        }
        Ok(Self(value))
    }

    /// Returns the serialized identifier value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Subscription plan. Every signed-in account currently has the unlimited plan.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PlanId {
    Unlimited,
}

impl PlanId {
    /// Returns the canonical lowercase wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unlimited => "unlimited",
        }
    }
}

/// Validation failures for account identity contracts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountValidationError {
    EmptyAccountId,
    AccountIdTooLong,
}

impl fmt::Display for AccountValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyAccountId => formatter.write_str("account identity is empty"),
            Self::AccountIdTooLong => formatter.write_str("account identity is too long"),
        }
    }
}

impl Error for AccountValidationError {}

#[cfg(test)]
mod tests {
    use super::{AccountId, AccountValidationError};

    #[test]
    fn account_id_rejects_empty_and_overlong_values() {
        assert_eq!(
            AccountId::try_new("").expect_err("empty identity fails"),
            AccountValidationError::EmptyAccountId
        );
        assert_eq!(
            AccountId::try_new("   ").expect_err("blank identity fails"),
            AccountValidationError::EmptyAccountId
        );
        assert_eq!(
            AccountId::try_new("a".repeat(129)).expect_err("overlong identity fails"),
            AccountValidationError::AccountIdTooLong
        );
        assert_eq!(
            AccountId::try_new("acct_01")
                .expect("valid identity passes")
                .as_str(),
            "acct_01"
        );
    }
}
