//! Checking a tenant key a customer picks, such as at sign-up.

use laravel::validation::{Field, RuleError, ValidationRule};

use crate::tenancy::{is_key, is_reserved};

/// Accepts a key that a new tenant can have: made of lowercase letters, digits, `-`, and `_`, at
/// most 48 characters long, and not [reserved](crate::is_reserved).
///
/// ```no_run
/// # use laravel::prelude::*;
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/tenant.rs"));
/// # impl Tenantable for Tenant {}
/// use tenancy::validation::TenantKey;
///
/// #[laravel::input]
/// pub struct SignUp {
///     #[validate(bail, required, TenantKey, unique(Tenant::slug))]
///     slug: String,
/// }
/// # fn main() {}
/// ```
///
/// It doesn't check that no tenant has the key already. Add a `unique` rule for that.
#[derive(Debug, Clone, Copy)]
pub struct TenantKey;

impl ValidationRule for TenantKey {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        let key = field
            .value
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if !is_key(key) {
            return Err(field.reject(
                "The :attribute field must only contain lowercase letters, numbers, dashes, and \
                 underscores, and must not be greater than 48 characters.",
            ));
        }
        if is_reserved(key) {
            // As a key another tenant has already would read, so a reserved name isn't advertised.
            return Err(field.reject("The :attribute has already been taken."));
        }

        Ok(())
    }
}
