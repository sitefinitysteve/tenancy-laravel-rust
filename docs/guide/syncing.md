# Syncing resources

Some records belong to your central application, but need a copy inside each tenant they belong to. The common case is one person who works in several tenants: a central `User` signs in once, and each tenant they join gets a local `Member` row with their name and email. Tenant tables such as `tasks` can then reference `members.id`, and tenant queries stay inside the tenant's own database.

Resource syncing copies a central model's listed columns into each tenant that record is attached to. Your central model is the source of truth: changes flow one way, from central to attached tenants, and tenants never write back. Resource syncing works with `database` and `schema` isolation; `rows` isolation is not supported yet.

## How it works

When you update or delete a synced central model, the package marks each attached tenant's membership inside the same transaction. If the transaction rolls back, those marks roll back with it and nothing syncs. Once the transaction commits, the package dispatches one job per attached tenant to your central queue. Each job enters its tenant's scope and upserts (or removes) the local copy.

Because delivery runs through your queue workers, copies catch up shortly after a central write commits rather than instantaneously inside the same request.

<figure class="sync-diagram-figure">
  <svg
    class="sync-diagram"
    viewBox="0 0 640 534"
    role="img"
    aria-label="Resource syncing flow: a central write commits and marks attached memberships in the same transaction; after commit, the central queue dispatches one job per attached tenant; each job enters its tenant scope and upserts the copy; a down tenant retries on its own; unattached tenants receive nothing; laravel tenants:sync creates missing copies, repairs drift, and removes unattached copies."
  >
    <title>How resource syncing flows from central to attached tenants</title>
    <desc>A central write commits and marks attached tenant memberships inside the same transaction. After commit, one sync job per attached tenant is queued. Each job enters its tenant scope, re-reads the central row, checks the tenant primary key and key, and upserts the copy. If a tenant is down, its job retries independently and lands in failed_jobs after finite tries. Unattached tenants receive no job and no copy. Running laravel tenants:sync creates missing copies, repairs drift, and removes copies with no membership.</desc>
    <defs>
      <marker id="sync-arrow-brand" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto">
        <polygon points="0,1 8,4 0,7" fill="var(--vp-c-brand-1)" />
      </marker>
      <marker id="sync-arrow-warn" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto">
        <polygon points="0,1 8,4 0,7" fill="var(--vp-c-warning-1)" />
      </marker>
      <marker id="sync-arrow-muted" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto">
        <polygon points="0,1 8,4 0,7" fill="var(--vp-c-text-3)" />
      </marker>
    </defs>

    <!-- Central database transaction -->
    <rect x="16" y="12" width="608" height="112" rx="10" class="sync-group" />
    <text x="30" y="32" class="sync-group-label">CENTRAL DATABASE · SAME TRANSACTION</text>

    <rect x="30" y="44" width="246" height="66" rx="8" class="sync-card sync-card-brand" />
    <text x="153" y="68" text-anchor="middle" class="sync-title">Central write commits</text>
    <text x="153" y="88" text-anchor="middle" class="sync-mono">update!(user { .. })</text>
    <text x="153" y="103" text-anchor="middle" class="sync-muted">Rollbacks sync nothing</text>

    <line x1="276" y1="77" x2="334" y2="77" class="sync-edge-brand" marker-end="url(#sync-arrow-brand)" />

    <rect x="338" y="44" width="272" height="66" rx="8" class="sync-card" />
    <text x="474" y="68" text-anchor="middle" class="sync-title">Memberships marked stale</text>
    <text x="474" y="88" text-anchor="middle" class="sync-mono">synced_at = NULL</text>
    <text x="474" y="103" text-anchor="middle" class="sync-muted">Attached tenants only</text>

    <!-- After commit connector -->
    <line x1="320" y1="124" x2="320" y2="162" class="sync-edge-brand" marker-end="url(#sync-arrow-brand)" />
    <text x="332" y="147" class="sync-edge-label">after commit</text>

    <!-- Central queue fan-out -->
    <rect x="16" y="166" width="608" height="94" rx="10" class="sync-group" />
    <text x="30" y="186" class="sync-group-label">CENTRAL QUEUE · ONE JOB PER ATTACHED TENANT</text>

    <rect x="30" y="198" width="164" height="48" rx="8" class="sync-card" />
    <text x="112" y="219" text-anchor="middle" class="sync-title-sm">Sync job → acme</text>
    <text x="112" y="236" text-anchor="middle" class="sync-muted">Scalar IDs only</text>

    <rect x="238" y="198" width="164" height="48" rx="8" class="sync-card" />
    <text x="320" y="219" text-anchor="middle" class="sync-title-sm">Sync job → globex</text>
    <text x="320" y="236" text-anchor="middle" class="sync-muted">Scalar IDs only</text>

    <rect x="446" y="198" width="164" height="48" rx="8" class="sync-card-empty" />
    <text x="528" y="219" text-anchor="middle" class="sync-muted-strong">No job queued</text>
    <text x="528" y="236" text-anchor="middle" class="sync-muted">Not attached</text>

    <!-- Delivery arrows -->
    <line x1="112" y1="246" x2="112" y2="298" class="sync-edge-brand" marker-end="url(#sync-arrow-brand)" />
    <text x="122" y="280" class="sync-edge-label">enters scope</text>

    <line x1="320" y1="246" x2="320" y2="298" class="sync-edge-warn" marker-end="url(#sync-arrow-warn)" />
    <text x="330" y="280" class="sync-edge-label">enters scope</text>

    <text x="528" y="280" text-anchor="middle" class="sync-muted">nothing sent</text>

    <!-- Tenant databases -->
    <rect x="16" y="302" width="192" height="128" rx="10" class="sync-card sync-card-brand" />
    <text x="112" y="325" text-anchor="middle" class="sync-title">acme</text>
    <text x="112" y="342" text-anchor="middle" class="sync-badge-brand">attached</text>
    <line x1="32" y1="352" x2="192" y2="352" class="sync-divider" />
    <text x="112" y="372" text-anchor="middle" class="sync-body">Re-reads central row</text>
    <text x="112" y="392" text-anchor="middle" class="sync-body">Checks tenant PK + key</text>
    <text x="112" y="414" text-anchor="middle" class="sync-title-sm">Upserts copy</text>

    <rect x="224" y="302" width="192" height="128" rx="10" class="sync-card sync-card-warn" />
    <text x="320" y="325" text-anchor="middle" class="sync-title">globex</text>
    <text x="320" y="342" text-anchor="middle" class="sync-badge-warn">attached · down</text>
    <line x1="240" y1="352" x2="400" y2="352" class="sync-divider" />
    <text x="320" y="372" text-anchor="middle" class="sync-body">Job retries on its own</text>
    <text x="320" y="392" text-anchor="middle" class="sync-body">Other tenants keep going</text>
    <text x="320" y="414" text-anchor="middle" class="sync-mono-sm">→ failed_jobs after tries</text>

    <rect x="432" y="302" width="192" height="128" rx="10" class="sync-card-empty" />
    <text x="528" y="325" text-anchor="middle" class="sync-muted-strong">initech</text>
    <text x="528" y="342" text-anchor="middle" class="sync-muted">unattached</text>
    <line x1="448" y1="352" x2="608" y2="352" class="sync-divider" />
    <text x="528" y="382" text-anchor="middle" class="sync-muted">No membership row</text>
    <text x="528" y="402" text-anchor="middle" class="sync-muted">Gets nothing</text>

    <!-- Drift repair arrows -->
    <line x1="112" y1="464" x2="112" y2="434" class="sync-edge-dashed" marker-end="url(#sync-arrow-muted)" />
    <line x1="320" y1="464" x2="320" y2="434" class="sync-edge-dashed" marker-end="url(#sync-arrow-muted)" />
    <line x1="528" y1="464" x2="528" y2="434" class="sync-edge-dashed" marker-end="url(#sync-arrow-muted)" />

    <!-- Repair command -->
    <rect x="16" y="464" width="608" height="58" rx="10" class="sync-group" />
    <text x="320" y="487" text-anchor="middle" class="sync-mono-title">laravel tenants:sync</text>
    <text x="320" y="508" text-anchor="middle" class="sync-body">Creates missing copies, repairs drift, and removes unattached copies</text>
  </svg>
</figure>

## Setting it up

### Central migration

Memberships live in your central database. Add a migration in `database/migrations` using the `tables!` macro:

```rust
// database/migrations/2026_12_02_000000_create_tenant_resources_table.rs
tenancy::sync::tables!();
```

Each membership row records the tenant's primary key and its [tenant key](/guide/tenants#the-tenant-key), along with `synced_at` and `detached_at` timestamps. On MySQL and MariaDB, the table compares keys exactly, case included, so a tenant `abc` never shares memberships with a deleted tenant `AbC`. If you made the table before 0.19, change its collation as the [upgrade guide](/guide/upgrade) shows.

With [provisioning](/guide/provisioning), a tenant that isn't ready yet still has its copies kept up to date once its database is built, though nothing else runs as it, and every copy is brought up to date again just before it opens.

### Tenant migration

Create the copy table in `database/migrations/tenant`. Include a link column with a unique index of its own for the central record's primary key (`user_id`), the columns you want synced (`name`, `email`), and a database default for every column that isn't synced (such as `role`):

```rust
// database/migrations/tenant/2026_12_02_000000_create_members_table.rs
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("members", |table| {
            table.id();
            table.big_integer("user_id");
            table.unique("user_id");
            table.string("name");
            table.string("email");
            table.string("role").default("member");
            table.timestamps();
        })
        .await
}
```

When a copy is created, the package writes only the synced columns and relies on your table's defaults for tenant-local columns.

### Both models

Pin the central model to your central connection, just like `Tenant`. Leave the tenant copy model unpinned (so it follows the tenant scope), and add `#[model(hooks)]` if you want the package's optional guards to run on it:

```rust
// src/models/user.rs
use laravel::hash::PasswordHash;
use laravel::model::model;

#[model(connection = "postgres")]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub password: PasswordHash,
}
```

```rust
// src/models/member.rs
use laravel::model::model;

#[model(hooks)]
pub struct Member {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
}
```

### Declaring synced columns

Implement `tenancy::Synced` on the central model to name its tenant model, the link column on the copy table, and the exact column pairs to sync:

```rust
use tenancy::sync::Columns;

use crate::models::{Member, User};

impl tenancy::Synced for User {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::user_id)
            .column(User::name, Member::name)
            .column(User::email, Member::email)
    }
}
```

`Columns::linked_by` names the unique column on the copy table that holds the central record's primary key. Each `.column(..)` call pairs a central column with a tenant column of the same type. Nothing syncs unless you list it here. `columns()` must list at least one column and cannot include the copy's primary key or the link column.

::: danger Do not sync password hashes or credentials
Password hashes are not rejected by type, so keep `password` and other credentials out of `columns()`. Copying password hashes into tenant databases lets anyone with the password on one tenant sign in on another, and because sync jobs run asynchronously, a password change or revocation would not take effect across tenants immediately.
:::

### Guarding the copy model

Adding `Hooks` guards on the copy model is optional, though recommended. They protect the copy's integrity, not tenant isolation: a local edit inside a tenant can only drift that tenant's own copy, and `laravel tenants:sync` repairs it.

```rust
use laravel::model::{Changes, Draft, Hooks};

use crate::models::{Member, User};

impl Hooks for Member {
    async fn creating(_: &mut Draft<Self>) -> laravel::Result<()> {
        tenancy::sync::creating::<User>()
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> laravel::Result<()> {
        tenancy::sync::updating::<User>(changes)
    }

    async fn deleting(&self) -> laravel::Result<()> {
        tenancy::sync::deleting::<User>()
    }
}
```

Together, these enforce one rule: only the package creates or deletes a copy, or changes its synced columns. A refused write returns a `403` that tells the caller to change the central record instead. They are plain functions with no database lookups; the `::<User>` type parameter lets the error message tell the caller to change `User` centrally.

### Registering with the provider

Register each synced central model on `TenancyServiceProvider`:

```rust
TenancyServiceProvider::<Tenant>::new()
    .migrations(tenant_migrations())
    .sync::<User>();
```

The provider validates each synced model at boot and fails closed if any check fails:

- The synced central model must be pinned to the central connection.
- `TenantModel` must not be pinned to the central connection (otherwise copies would be written into the central database).
- `TENANCY_ISOLATION=rows` is refused in v1: a plain unique link column cannot coexist with `belongs_to_tenant`, and the upsert's conflict target would differ. Use `database` or `schema` isolation.
- `columns()` must be non-empty and must not include the copy's primary key or the link column.

Calling `attach`, `detach`, `attached_tenants`, or `tenancy::sync::resync` on a model that was not registered with `.sync::<M>()` returns an error instructing you to add `.sync::<User>()` to `TenancyServiceProvider`.

## Attaching and detaching

Call `attach` to add a central record to a tenant, `detach` to remove it, and `attached_tenants` to query which tenants it belongs to:

```rust
use tenancy::Synced;

user.attach(&acme).await?;
let removed: u64 = user.detach(&acme).await?;

let tenants: Vec<Tenant> = user.attached_tenants().await?;
```

`attached_tenants()` reads the attachments from your central database and returns the tenants they name. It is named `attached_tenants` rather than `tenants` so an app-declared `#[belongs_to_many] tenants` relationship (an inherent method) cannot silently shadow it and attach membership rows without creating copies.

`detach` returns `u64`, the number of membership rows removed.

When a copy is created, it gets the synced columns plus your tenant table's database defaults. Set tenant-local columns (such as `role`) afterwards inside the tenant's own scope. Later updates to the central record touch only columns listed in `columns()`, so tenant-local columns stay under the tenant's control.

`attach` and `detach` write the membership row inside your active transaction, if there is one:

- **Outside a transaction:** the attachment and the copy are made together. If the copy can't be made, such as when the tenant's database hasn't been migrated yet, `attach` returns the error and the record isn't attached. Calling `attach` for a tenant that is already attached changes nothing.
- **Inside a central transaction:** the copy is made after the transaction commits (`db::after_commit`). If it can't be made then, the error is reported through your error handler, and a job makes the copy later. That keeps one unreachable tenant database from turning an unrelated transaction into an `AfterCommitError` and stopping its other after-commit work.
- **Inside a tenant's transaction:** that transaction is on the tenant's database, and the attachment is central, so it doesn't wait for it. The attachment and its copy stand whatever the tenant's transaction does.

`detach` works the same way: outside a transaction, a copy that can't be removed leaves the record attached.

`attach` locks the tenant's row in your central database and checks that it's still the tenant you passed: one deleted, or whose primary key now belongs to another tenant, gets an error, and nothing is attached. A `Tenant` value you kept from before can't attach a record to a tenant given its primary key since, and `detach` and `is_attached_to` with it never touch that tenant's attachments.

With [provisioning](/guide/provisioning), a tenant that isn't ready yet stays closed until every attachment made or ended inside a transaction has its copy in place, so it never opens with a copy that should be gone. An attach or detach that comes while the tenant is being opened waits for it to open.

Deleting a tenant through its model forgets its attachments inside the transaction that deletes it, and a tenant created through its model starts with none of the attachments left under its primary key. Never give a new tenant a primary key an earlier tenant had: see [A primary key is for good](/guide/tenants#a-primary-key-is-for-good).

### Attaching in a seeder

Laravel runs each `db:seed` in one transaction, so a record attached in a seeder gets its copy only once the seed commits. If your seed also writes rows that need the copies, such as a member's role or a project that points at a member, attach after the commit with `db::after_commit`. By then no transaction is open, so `attach` makes each copy before it returns:

```rust
use laravel::db::{self, seeder};
use laravel::model::{create, update};
use tenancy::Synced;
use tenancy::prelude::*;

#[seeder(default)]
pub async fn database() -> laravel::Result<()> {
    let acme = create!(Tenant { slug: "acme", name: "Acme" }).await?;
    acme.create_database().await?;
    let ada = create!(User::factory() { name: "Ada" }).await?;

    db::after_commit(async move || {
        ada.attach(&acme).await?;

        acme.run(async {
            let mut member = Member::query().filter(Member::user_id.eq(ada.id)).first_or_fail().await?;
            update!(member { role: "owner" }).await
        })
        .await
    })
    .await
}
```

A seeder runs in one transaction, and a user attached inside a transaction gets their copy only once it commits. When the seeder goes on to change those copies, as the role above does, attach inside `db::after_commit(async move || { .. })`.

To check one tenant, call `is_attached_to`:

```rust
if user.is_attached_to(&acme).await? {
    // ...
}
```

Deleting a tenant through its model removes that tenant's membership rows from your central database. Renaming it with [`rename`](/guide/tenants#a-primary-key-is-for-good) keeps them: those made under the key its row had follow it to its new key, before the model's `Updated` is dispatched, so a listener inside the rename's transaction finds them there. `rename` refuses a key under which attachments are recorded for the tenant's primary key, as ones a tenant removed without its model's events left. A record attached or detached in the same transaction as the rename is brought up to date under the new key once it commits. An update that changes the model's route key returns an error and carries nothing. A tenant renamed by a query, or by such an update outside a transaction, loses them until it's given its old key back and renamed, since nothing tells it from a tenant given another's primary key. `tenants:check` warns about memberships under a key their tenant doesn't have.

Only one copy job runs for a given tenant and record at a time. Each holds a lock on the membership until the copy matches it, so a detach and a late update can't race to bring back a copy that was just removed.

## Updates and deletes

Ordinary updates and deletes on the central model need no extra code:

```rust
use laravel::model::update;

update!(user { name: "Ada Lovelace" }).await?;
user.delete().await?;
```

Inside the transaction, the package marks every attached tenant's membership stale (`synced_at = NULL` on update, or `detached_at` on delete). If the transaction rolls back, the marks roll back with it and nothing is queued. If an update does not touch any column listed in `columns()`, nothing fans out.

After the transaction commits, the package dispatches one job per attached tenant to your central queue:

- Each job carries scalar IDs only and re-reads the central row when it runs.
- If the central row is missing when the job runs (for example, deleted quietly or through a query), the job treats that as removing the copy.
- Before writing, the job checks that the tenant's primary key still matches its key, so a newer tenant that reused a deleted tenant's key never receives an earlier tenant's copies.
- The job enters the tenant's scope and upserts the copy with `db::table(..).upsert` (skipping the copy model's hooks), or removes it on delete.
- Each tenant's job is tried up to three times, 10 seconds and then a minute apart, and a job that still fails lands in `failed_jobs`. A down tenant never blocks updates to other tenants.

To skip syncing for a specific central write, wrap it in `laravel::model::without_events`, which mutes the model lifecycle events that drive syncing.

## Bulk writes and repairing drift

Quiet writes (`delete_quietly`, `update().quietly()`), bulk query writes (`User::query().filter(..).update()..`), and raw SQL fire no model events, so they do not sync by themselves. After a quiet or bulk write, call `tenancy::sync::resync(..)` with a model, a list, or a query to sync the affected rows to their attached tenants:

```rust
tenancy::sync::resync(User::query().filter(User::id.is_in([3, 7, 42]))).await?;
```

To reconcile synced copies across your tenants—for example after a bulk migration, a failed queue job, or a direct database edit—run `tenants:sync`:

```shell
laravel tenants:sync
laravel tenants:sync User
laravel tenants:sync User --tenant acme --tenant globex
laravel tenants:sync --skip-tenant globex --concurrency 4
```

`tenants:sync` creates missing copies, overwrites drifted synced columns, and removes copies that no longer have a matching membership. It uses the same `--tenant`, `--skip-tenant`, and `--concurrency` flags and per-tenant reporting as `tenants:migrate`, and asks for confirmation in production unless you pass `--force`.

Running [`tenants:migrate-fresh`](/guide/commands#tenants-migrate-fresh) automatically resyncs that tenant's memberships afterwards, because rebuilding the tenant's database wipes its copies.

## Foreign keys to the copy

When a central record is detached or deleted, the package calls `Synced::remove(copy)`. By default, that hard-deletes the copy row from the tenant's database.

With the default delete behavior, use `ON DELETE SET NULL` rather than `ON DELETE CASCADE` on tenant foreign keys that reference the copy table (such as `tasks.assignee_id` referencing `members.id`). With `CASCADE`, removing a user from a tenant would silently delete every task or record assigned to them.

When deleting the row isn't what you want—for example, keeping the copy for history and marking it inactive (assuming `members` has an `active` column)—override `remove` on your `Synced` implementation:

```rust
use laravel::model::update;

impl tenancy::Synced for User {
    type TenantModel = Member;

    fn columns() -> Columns<Self, Member> {
        Columns::linked_by(Member::user_id)
            .column(User::name, Member::name)
            .column(User::email, Member::email)
    }

    async fn remove(copy: Member) -> laravel::Result<()> {
        update!(copy { active: false }).await
    }
}
```

When you override `remove`, the package does not require the copy row to be deleted—it only requires `remove` to return `Ok(())`.

A row that `remove` keeps needs undoing when the record is attached again. Override `restore` to do that. It runs each time an existing copy is brought up to date while the record is attached, so make it, and `remove`, safe to run more than once. `tenants:sync` calls `remove` again for rows it finds with no membership.

```rust
async fn restore(copy: Member) -> laravel::Result<()> {
    update!(copy { active: true }).await
}
```

The link column needs a unique index of its own. On MySQL, an upsert updates whichever row any unique index matches, so the package checks for it before the first copy on each tenant connection, and refuses to write a copy without it.

## What tenants can and can't do to a copy

With the optional `Hooks` guards in place on `Member`:

- Tenants **can** query `Member`, reference it from tenant tables, and update tenant-local columns not listed in `columns()` (such as `role`).
- Tenants **cannot** create a copy locally.
- Tenants **cannot** edit any column listed in `columns()` (`name`, `email`).
- Tenants **cannot** delete a copy locally.

The package's own sync upserts bypass copy hooks (`db::table(..).upsert`), and its removals are permitted while local deletes from tenant code are refused.

Because `Hooks` run only on model operations, guards do not intercept bulk queries (`Member::query().update()..`) or raw SQL. Even without guards, a tenant write can only drift that tenant's own copy—never central data or another tenant's copy—and `laravel tenants:sync` overwrites the drift and removes copies with no membership.

## Why changes flow only one way

Syncing in this package intentionally flows only from central to attached tenants, never from a tenant back to central.

In a two-way setup (such as Tenancy for Laravel's bubble-up syncing), editing a synced user inside Tenant A writes the change back to the central user, which then fans out to every other tenant that user belongs to. A tenant admin—or a bug or compromised endpoint—in Tenant A could change a shared user's email address or profile and have that rewrite propagate into Tenant B, hijacking or tampering with their identity in a tenant Tenant A has no access to.

Keeping central authoritative prevents that class of cross-tenant interference. Shared attributes are edited centrally and pushed outward; tenants own only their local columns (like `role`).

## What isn't here yet

These capabilities are not part of v1:

- **Relationship-style handles and reverse queries:** there is no `user.tenants().attach(..)`, `.sync([..])`, or `acme.synced::<User>()`. An app-declared `#[belongs_to_many] tenants` is an inherent method and would shadow a trait method named `tenants` (and its `attach` writes no copy), which is why the read method is named `attached_tenants()`.
- **Tenant-local values on attach:** there is no `attach((&acme, values! { .. }))`. `Values` holds expressions rather than data, so they cannot be stored for retries and an unstored value could be lost if delivery retries later. Use database defaults on the tenant table, then set tenant-local columns inside the tenant's scope.
- **Detach/delete policies and nullable link columns:** there are no `Keep` or `Unlink` policies and no nullable link column; overriding `Synced::remove` is the one extension point.
- **Attach defaults, separate global IDs, and multiple tenant models:** there is no `creation_defaults`, no separate `global_id`, no string resource names, and one central model syncs to one tenant model.
- **Tenant-to-central or two-way syncing:** omitted by design; see [Why changes flow only one way](#why-changes-flow-only-one-way).
- **A `without_syncing` helper:** `laravel::model::without_events` already mutes the model events that drive syncing.
- **`TENANCY_SYNC_*` environment variables and configurable table names:** there are no sync environment variables or custom membership table names.
- **`rows` isolation:** `.sync` is refused at boot under `TENANCY_ISOLATION=rows` in v1; use `database` or `schema` isolation.
- **Soft-delete and restore syncing:** Laravel Rust does not have soft deletes yet.
