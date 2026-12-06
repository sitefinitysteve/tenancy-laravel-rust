// Which users belong to which tenants. Attaching a user to a tenant records it here and gives the
// tenant a copy of the user in its `members` table, and the copies follow the user's changes.
tenancy::sync::tables!();
