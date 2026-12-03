//! The `tenants:*` console commands.

use std::io::Write as _;

use laravel::console::{Console, command};
use laravel::container::Inject;
use laravel::db::Seeders;
use laravel::str::Str as _;
use laravel::task;

use crate::sync;
use crate::tenancy::{Tenancy, is_key};
use crate::tenant::Entry;

/// The tenants a command runs for: the ones named with `--tenant`, or all of them, less the ones
/// named with `--skip-tenant`.
async fn selected(
    tenancy: &Tenancy,
    keys: &[String],
    skipped: &[String],
) -> laravel::Result<Vec<Entry>> {
    // A skipped key that names no tenant is refused. A typo would otherwise leave the tenant it
    // meant to protect in the run, which for `tenants:migrate-fresh` drops its database. The
    // tenants are skipped by the keys they were found with, since a database that compares
    // without case would find `acme` for `ACME`, which a comparison here wouldn't match.
    let mut skipping = Vec::new();
    for key in skipped {
        let found = if is_key(key) {
            (tenancy.catalog.find)(key.clone()).await?
        } else {
            None
        };
        let Some(tenant) = found else {
            return Err(laravel::abort_with(
                404,
                format!("there's no tenant `{key}` to skip"),
            ));
        };
        skipping.push(tenant.key);
    }

    let mut tenants: Vec<Entry> = Vec::new();
    if keys.is_empty() {
        tenants = (tenancy.catalog.all)().await?;
    }
    for key in keys {
        if tenants.iter().any(|tenant| tenant.key == *key) {
            continue;
        }
        let tenant = (tenancy.catalog.find)(key.clone())
            .await?
            .ok_or_else(|| laravel::abort_with(404, format!("there's no tenant `{key}`")))?;
        tenants.push(tenant);
    }
    tenants.retain(|tenant| !skipping.contains(&tenant.key));

    Ok(tenants)
}

/// List your tenants and their databases.
#[command("tenants:list")]
pub async fn list(tenancy: Inject<Tenancy>, console: &mut Console) -> laravel::Result<()> {
    let tenants = (tenancy.catalog.all)().await?;
    if tenants.is_empty() {
        console.info("There are no tenants yet.");

        return Ok(());
    }

    console.table(
        ["Tenant", "Database"],
        tenants.iter().map(|tenant| {
            [
                tenant.key.clone(),
                tenancy
                    .database(&tenant.key, tenant.database.as_deref())
                    .unwrap_or_else(|error| error.to_string()),
            ]
        }),
    );
    // A tenant given a key before it was reserved answers no request by that key, so it's
    // pointed out here rather than found by its customers.
    let reserved: Vec<&str> = tenants
        .iter()
        .map(|tenant| tenant.key.as_str())
        .filter(|key| tenancy.is_reserved(key))
        .collect();
    if !reserved.is_empty() {
        console.warn(format!(
            "These tenants have reserved keys, so no request reaches them by subdomain, path, or header: {}. \
             Give each a new key, or remove theirs from `TENANCY_RESERVED_KEYS`.",
            reserved.join(", ")
        ));
    }

    Ok(())
}

/// Asks before a command changes every tenant's database in production, as `migrate` does.
async fn confirmed(force: bool, console: &mut Console) -> laravel::Result<bool> {
    if force || !laravel::config().app.env.is_production() {
        return Ok(true);
    }

    console.warn("The application is in production.");
    let confirmed = console
        .confirm("Are you sure you want to run this command?")
        .default(false)
        .await?;
    if !confirmed {
        console.info("Command cancelled.");
    }

    Ok(confirmed)
}

/// Shows each tenant's outcome, and returns the command's exit code: `1` when any tenant failed.
fn report(outcomes: Vec<(String, laravel::Result<String>)>, console: &mut Console) -> u8 {
    let mut failed = false;
    for (tenant, outcome) in outcomes {
        match outcome {
            Ok(done) => console.success(format!("{tenant}: {done}")),
            Err(error) => {
                failed = true;
                console.error(format!("{tenant}: {error}"));
            }
        }
    }

    u8::from(failed)
}

fn migrated(ran: usize) -> String {
    match ran {
        0 => "nothing to migrate.".to_owned(),
        ran => format!("ran {ran} migration(s)."),
    }
}

/// Run the tenant migrations that haven't run yet, for every tenant or the ones you name.
///
/// A tenant whose database doesn't exist yet gets one first.
#[command("tenants:migrate")]
pub async fn migrate(
    /// Migrate only this tenant. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    tenants: Vec<String>,
    /// Leave out this tenant. Repeat the option to name several.
    #[arg(long = "skip-tenant", value_name = "KEY", conflicts_with = "tenants")]
    skipped: Vec<String>,
    /// How many tenants to migrate at the same time.
    #[arg(long, default_value_t = 4)]
    concurrency: usize,
    /// Seed each tenant's database afterwards, with the default seeder.
    #[arg(long)]
    seed: bool,
    /// Seed each tenant's database afterwards, with this seeder.
    #[arg(long, value_name = "SEEDER")]
    seeder: Option<String>,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    seeders: Inject<Seeders>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let seeder = (seed || seeder.is_some())
        .then(|| seeders.find(seeder.as_deref()))
        .transpose()?;
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    let tenants = selected(&tenancy, &tenants, &skipped).await?;

    // One tenant's failure doesn't stop the others, so each tenant's outcome is collected.
    let outcomes = task::map(tenants, concurrency.max(1), async |tenant| {
        let outcome = async {
            tenancy.create_database(&tenant).await?;
            let ran = tenancy.migrate(&tenant, |_| {}).await?;
            if let Some(seeder) = seeder {
                tenancy.seed(&tenant, seeder).await?;
            }

            Ok(migrated(ran))
        }
        .await;

        Ok::<_, laravel::Error>((tenant.key, outcome))
    })
    .await?;

    Ok(report(outcomes, console))
}

/// Drop each tenant's database and build it again from your tenant migrations.
#[command("tenants:migrate-fresh")]
pub async fn fresh(
    /// Rebuild only this tenant. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    tenants: Vec<String>,
    /// Leave out this tenant. Repeat the option to name several.
    #[arg(long = "skip-tenant", value_name = "KEY", conflicts_with = "tenants")]
    skipped: Vec<String>,
    /// How many tenants to rebuild at the same time.
    #[arg(long, default_value_t = 4)]
    concurrency: usize,
    /// Seed each tenant's database afterwards, with the default seeder.
    #[arg(long)]
    seed: bool,
    /// Seed each tenant's database afterwards, with this seeder.
    #[arg(long, value_name = "SEEDER")]
    seeder: Option<String>,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    seeders: Inject<Seeders>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let seeder = (seed || seeder.is_some())
        .then(|| seeders.find(seeder.as_deref()))
        .transpose()?;
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    let tenants = selected(&tenancy, &tenants, &skipped).await?;

    let outcomes = task::map(tenants, concurrency.max(1), async |tenant| {
        let outcome = async {
            tenancy.drop_database(&tenant).await?;
            tenancy.create_database(&tenant).await?;
            let ran = tenancy.migrate(&tenant, |_| {}).await?;
            // The rebuilt database lost the tenant's synced copies, which its attachments still
            // say it has.
            if !tenancy.synced.is_empty() {
                sync::sync_tenant(&tenancy, &tenant, &tenancy.synced).await?;
            }
            if let Some(seeder) = seeder {
                tenancy.seed(&tenant, seeder).await?;
            }

            Ok(format!("rebuilt, {}", migrated(ran)))
        }
        .await;

        Ok::<_, laravel::Error>((tenant.key, outcome))
    })
    .await?;

    Ok(report(outcomes, console))
}

/// Bring tenants' synced copies up to date: make missing ones, put back changed columns, and
/// remove copies of records no longer attached.
#[command("tenants:sync")]
pub async fn sync_copies(
    /// Sync only the copies of this model, named as its struct is, such as `User`.
    model: Option<String>,
    /// Sync only this tenant. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    tenants: Vec<String>,
    /// Leave out this tenant. Repeat the option to name several.
    #[arg(long = "skip-tenant", value_name = "KEY", conflicts_with = "tenants")]
    skipped: Vec<String>,
    /// How many tenants to sync at the same time.
    #[arg(long, default_value_t = 4)]
    concurrency: usize,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let resources: Vec<_> = tenancy
        .synced
        .iter()
        .filter(|resource| model.as_deref().is_none_or(|model| resource.model == model))
        .copied()
        .collect();
    if resources.is_empty() {
        return Err(laravel::abort_with(
            404,
            match model {
                Some(model) => {
                    format!("`{model}` isn't synced: register it with `.sync::<{model}>()`")
                }
                None => "no models are synced: register one with `.sync::<..>()`".to_owned(),
            },
        ));
    }
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    let tenants = selected(&tenancy, &tenants, &skipped).await?;

    let outcomes = task::map(tenants, concurrency.max(1), async |tenant| {
        let outcome = sync::sync_tenant(&tenancy, &tenant, &resources)
            .await
            .map(|copies| {
                format!(
                    "{copies} synced cop{}.",
                    if copies == 1 { "y" } else { "ies" }
                )
            });

        Ok::<_, laravel::Error>((tenant.key, outcome))
    })
    .await?;

    Ok(report(outcomes, console))
}

/// Drop tenants' databases, and keep their rows. Run it before `migrate:fresh`, which empties your
/// central database and would leave every tenant's database behind.
#[command("tenants:drop")]
pub async fn drop_databases(
    /// Drop only this tenant's database. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    tenants: Vec<String>,
    /// Leave out this tenant. Repeat the option to name several.
    #[arg(long = "skip-tenant", value_name = "KEY", conflicts_with = "tenants")]
    skipped: Vec<String>,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    if !confirmed(force, console).await? {
        return Ok(1);
    }

    let mut outcomes = Vec::new();
    for tenant in selected(&tenancy, &tenants, &skipped).await? {
        let outcome = tenancy.drop_database(&tenant).await;
        outcomes.push((tenant.key, outcome.map(|()| "dropped.".to_owned())));
    }

    Ok(report(outcomes, console))
}

/// Seed each tenant's database, with the default seeder or the one you name.
#[command("tenants:seed")]
pub async fn seed(
    /// The seeder to run, instead of the default.
    seeder: Option<String>,
    /// Seed only this tenant. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    tenants: Vec<String>,
    /// Leave out this tenant. Repeat the option to name several.
    #[arg(long = "skip-tenant", value_name = "KEY", conflicts_with = "tenants")]
    skipped: Vec<String>,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    seeders: Inject<Seeders>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let seeder = seeders.find(seeder.as_deref())?;
    if !confirmed(force, console).await? {
        return Ok(1);
    }

    let mut outcomes = Vec::new();
    for tenant in selected(&tenancy, &tenants, &skipped).await? {
        let outcome = tenancy.seed(&tenant, seeder).await;
        outcomes.push((tenant.key, outcome.map(|()| "seeded.".to_owned())));
    }

    Ok(report(outcomes, console))
}

/// Put tenants down for maintenance, so their requests get a `503`.
#[command("tenants:down")]
pub async fn down(
    /// Put only this tenant down. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    tenants: Vec<String>,
    /// Leave out this tenant. Repeat the option to name several.
    #[arg(long = "skip-tenant", value_name = "KEY", conflicts_with = "tenants")]
    skipped: Vec<String>,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    if !confirmed(force, console).await? {
        return Ok(1);
    }

    maintain(&tenancy, &tenants, &skipped, true, console).await
}

/// Bring tenants back up after maintenance.
#[command("tenants:up")]
pub async fn up(
    /// Bring only this tenant up. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    tenants: Vec<String>,
    /// Leave out this tenant. Repeat the option to name several.
    #[arg(long = "skip-tenant", value_name = "KEY", conflicts_with = "tenants")]
    skipped: Vec<String>,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    maintain(&tenancy, &tenants, &skipped, false, console).await
}

async fn maintain(
    tenancy: &Tenancy,
    tenants: &[String],
    skipped: &[String],
    down: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let mut outcomes = Vec::new();
    for tenant in selected(tenancy, tenants, skipped).await? {
        let outcome = (tenancy.catalog.maintain)(tenant.key.clone(), down).await;
        let done = if down { "down." } else { "up." };
        outcomes.push((tenant.key, outcome.map(|()| done.to_owned())));
    }

    Ok(report(outcomes, console))
}

/// Create pending tenants, with their databases built, until there are as many as you ask for.
#[command("tenants:pending-create")]
pub async fn pending_create(
    /// How many pending tenants to keep ready.
    #[arg(long, default_value_t = 5)]
    count: usize,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let pending = (tenancy.catalog.pending)().await?.len();
    if pending >= count {
        console.info(format!("There are {pending} pending tenants already."));

        return Ok(0);
    }

    let mut outcomes = Vec::new();
    for _ in pending..count {
        let tenant = (tenancy.catalog.create_pending)().await?;
        // A tenant that isn't pending takes requests as soon as it exists, which a tenant made to
        // wait for a customer mustn't.
        if !tenant.pending {
            return Err(laravel::abort_with(
                500,
                format!(
                    "`Tenantable::create_pending` made the tenant `{}`, which `is_pending` says isn't pending",
                    tenant.key
                ),
            ));
        }
        let outcome = async {
            tenancy.refuse_reserved(&tenant.key)?;
            tenancy.create_database(&tenant).await?;
            let ran = tenancy.migrate(&tenant, |_| {}).await?;

            Ok::<_, laravel::Error>(format!("created, {}", migrated(ran)))
        }
        .await;
        // A tenant whose database couldn't be built would wait in the supply for good, so it's
        // removed. `pull_pending` never hands out one that isn't built in the meantime.
        let outcome = match outcome {
            Err(error) => {
                let _ = tenancy.drop_database(&tenant).await;
                let _ = (tenancy.catalog.delete)(tenant.key.clone()).await;
                Err(error.context("the tenant couldn't be built, so it was removed"))
            }
            built => built,
        };
        outcomes.push((tenant.key, outcome));
    }

    Ok(report(outcomes, console))
}

/// Delete every pending tenant, with its database.
#[command("tenants:pending-clear")]
pub async fn pending_clear(
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    let pending: Vec<Entry> = (tenancy.catalog.pending)().await?;
    if pending.is_empty() {
        console.info("There are no pending tenants.");

        return Ok(0);
    }

    let mut outcomes = Vec::new();
    for tenant in pending {
        let outcome = async {
            // The tenant is claimed first, as a sign-up would claim it, so one a customer has
            // been given since the list was read is never deleted under them.
            if !(tenancy.catalog.claim)(tenant.key.clone()).await? {
                return Ok("claimed since, so kept.".to_owned());
            }
            // The row goes first. Claimed, the tenant is no longer pending, and would take
            // requests for as long as its row outlived its database.
            (tenancy.catalog.delete)(tenant.key.clone()).await?;
            tenancy.drop_database(&tenant).await.map_err(|error| {
                error.context(format!(
                    "`{}` was deleted, but its database is still there",
                    tenant.key
                ))
            })?;

            Ok("deleted.".to_owned())
        }
        .await;
        outcomes.push((tenant.key, outcome));
    }

    Ok(report(outcomes, console))
}

/// Dump a tenant's database schema, so new tenants' databases are built from it.
///
/// The dump holds the schema and the `migrations` table's rows, and none of the tenant's own data.
#[command("tenants:dump")]
pub async fn dump(
    /// The tenant whose database to dump.
    #[arg(long = "tenant", value_name = "KEY")]
    tenant: String,
    /// Where to write the dump, instead of `database/schema/tenant-schema.sql`.
    #[arg(long, value_name = "PATH")]
    path: Option<String>,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<()> {
    let [tenant] = <[Entry; 1]>::try_from(selected(&tenancy, &[tenant], &[]).await?)
        .map_err(|_| laravel::abort(404))?;
    let shown = path.unwrap_or_else(|| {
        format!(
            "database/schema/{}-schema.sql",
            crate::framework::TENANT_DUMP
        )
    });
    let path = laravel::config().app.base_path.join(&shown);
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }

    tenancy.dump(&tenant, &path).await?;
    console.success(format!(
        "Tenant schema dumped to `{shown}` from `{}`.",
        tenant.key
    ));

    Ok(())
}

/// Create a tenant migration, in `database/migrations/tenant`.
#[command("make:tenant-migration")]
pub async fn make(
    /// What the migration does, such as `create_projects_table`.
    name: String,
    /// The table to create.
    #[arg(long, value_name = "TABLE", conflicts_with = "table")]
    create: Option<String>,
    /// The table to change.
    #[arg(long, value_name = "TABLE")]
    table: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let name = name.snake();
    if name.is_empty()
        || !name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        return Err(laravel::abort_with(
            422,
            format!("migration name `{name}` can only have letters, digits, and underscores"),
        ));
    }

    let stub = match (table, create) {
        (None, Some(table)) => Stub::Create(table),
        (Some(table), _) => Stub::Alter(table),
        (None, None) => Stub::guess(&name),
    };
    let path = format!(
        "database/migrations/tenant/{}_{name}.rs",
        laravel::now().strftime("%Y_%m_%d_%H%M%S")
    );
    let file = laravel::config().app.base_path.join(&path);
    if let Some(directory) = file.parent() {
        std::fs::create_dir_all(directory)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)?
        .write_all(stub.contents().as_bytes())?;
    console.success(format!("Tenant migration created at `{path}`."));

    Ok(())
}

/// The migration `make:tenant-migration` writes, the same one `make:migration` would.
enum Stub {
    Create(String),
    Alter(String),
    Blank,
}

impl Stub {
    /// Guesses the table from a name such as `create_posts_table` or `add_slug_to_posts_table`.
    fn guess(name: &str) -> Self {
        let table = |name: &str| name.strip_suffix("_table").unwrap_or(name).to_owned();

        if let Some(created) = name.strip_prefix("create_") {
            return Self::Create(table(created));
        }

        ["_to_", "_from_", "_in_"]
            .into_iter()
            .find_map(|word| name.rsplit_once(word))
            .map_or(Self::Blank, |(_, changed)| Self::Alter(table(changed)))
    }

    fn contents(&self) -> String {
        let (parameter, body) = match self {
            Self::Create(table) => (
                "tx",
                format!(
                    "    tx.schema()
        .create({table:?}, |table| {{
            table.id();
            table.timestamps();
        }})
        .await"
                ),
            ),
            Self::Alter(table) => (
                "tx",
                format!("    tx.schema().alter({table:?}, |_table| {{}}).await"),
            ),
            Self::Blank => ("_tx", "    Ok(())".to_owned()),
        };

        format!(
            "use laravel::db::AnyTransaction;

pub async fn migrate({parameter}: &mut AnyTransaction<'_>) -> laravel::Result<()> {{
{body}
}}
"
        )
    }
}
