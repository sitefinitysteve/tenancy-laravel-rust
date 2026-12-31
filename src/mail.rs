//! Start a Laravel message with the current tenant's approved sender and reply address.

use crate::{scope, tenancy::Tenancy};
use laravel::mail::{Address, Message};

/// Store this as the tenant's `mail.identity` setting. Approve both addresses, including
/// display names, against an independent list of identities for this tenant ID.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub from: Address,
    pub reply_to: Option<Address>,
}

/// Start a message inside the sending job, after tenant admission. Reads the setting from
/// the central writer at that time. The resulting Laravel message is a snapshot.
///
/// Returns an error for central work, a closed or replaced tenant, or a missing or
/// unapproved identity. The application must verify its sending domains.
pub fn message(
    approve: impl FnOnce(&str, &Identity) -> bool,
) -> impl Future<Output = laravel::Result<Message>> {
    let guard = scope::Guard::capture();
    async move {
        guard?
            .run(async {
                let bound = scope::current().ok_or_else(|| laravel::abort(403))?;
                let tenancy = Tenancy::resolve().await;
                let identity: Identity = crate::settings()
                    .read("mail.identity", true)
                    .await?
                    .ok_or_else(|| laravel::Error::msg("the tenant has no mail identity"))?;
                let current = (tenancy.catalog.fresh_by_id)(bound.id.clone())
                    .await?
                    .filter(|entry| {
                        entry.key == bound.key && scope::same_id(&bound.id, &entry.id, entry.ulid)
                    })
                    .ok_or_else(|| laravel::abort(403))?
                    .open()?;
                crate::lifecycle::admit(&tenancy, &current).await?;
                scope::central_read(crate::provisioning::admit(&tenancy, &current)).await??;
                if !approve(&bound.id, &identity) {
                    return Err(laravel::abort(403));
                }
                let message = Message::new().from(identity.from);
                Ok(match identity.reply_to {
                    Some(reply) => message.reply_to(reply),
                    None => message,
                })
            })
            .await
    }
}
