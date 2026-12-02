//! The `tenants:*` console commands.

use std::io::Write as _;

use laravel::console::{Console, command};
use laravel::container::Inject;
use laravel::db::Seeders;
use laravel::str::Str as _;
use laravel::task;

use crate::tenancy::Tenancy;
use crate::tenant::Entry;

/// The tenants a command runs for: the ones named with `--tenant`, or all of them.
async fn selected(tenancy: &Tenancy, keys: &[String]) -> laravel::Result<Vec<Entry>> {
    if keys.is_empty() {
        return (tenancy.catalog.all)().await;
    }

    let mut tenants: Vec<Entry> = Vec::new();
    for key in keys {
        if tenants.iter().any(|tenant| tenant.key == *key) {
            continue;
        }
        let tenant = (tenancy.catalog.find)(key.clone())
            .await?
            .ok_or_else(|| laravel::abort_with(404, format!("there's no tenant `{key}`")))?;
        tenants.push(tenant);
    }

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
    let tenants = selected(&tenancy, &tenants).await?;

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
    let tenants = selected(&tenancy, &tenants).await?;

    let outcomes = task::map(tenants, concurrency.max(1), async |tenant| {
        let outcome = async {
            tenancy.drop_database(&tenant).await?;
            tenancy.create_database(&tenant).await?;
            let ran = tenancy.migrate(&tenant, |_| {}).await?;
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

/// Seed each tenant's database, with the default seeder or the one you name.
#[command("tenants:seed")]
pub async fn seed(
    /// The seeder to run, instead of the default.
    seeder: Option<String>,
    /// Seed only this tenant. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY")]
    tenants: Vec<String>,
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
    for tenant in selected(&tenancy, &tenants).await? {
        let outcome = tenancy.seed(&tenant, seeder).await;
        outcomes.push((tenant.key, outcome.map(|()| "seeded.".to_owned())));
    }

    Ok(report(outcomes, console))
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
