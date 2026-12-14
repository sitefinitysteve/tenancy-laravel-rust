//! The `tenants:*` console commands.

use std::io::Write as _;

use laravel::console::{Console, command};
use laravel::container::Inject;
use laravel::db::Seeders;
use laravel::str::Str as _;
use laravel::task;

use crate::console::Tenants;
use crate::sync;
use crate::tenancy::Tenancy;
use crate::tenant::{Entry, not_turned_on};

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
///
/// Roll a risky migration out in stages with `--first` and `--chunk`: `--first acme` migrates
/// `acme` before anyone else, and `--chunk 50` migrates the rest 50 at a time. The rollout stops at
/// the first stage that has a failure, and the tenants after it are left as they were.
#[command("tenants:migrate")]
pub async fn migrate(
    #[command(flatten)] tenants: Tenants,
    /// How many tenants to migrate at the same time.
    #[arg(long, default_value_t = 4)]
    concurrency: usize,
    /// Migrate this tenant before the rest, and stop if it fails. Repeat the option to name
    /// several.
    #[arg(long = "first", value_name = "KEY")]
    first: Vec<String>,
    /// Migrate the rest this many at a time, and stop after the first group that has a failure.
    #[arg(long, value_name = "COUNT", value_parser = clap::value_parser!(u32).range(1..))]
    chunk: Option<u32>,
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
        .then(|| crate::framework::find_seeder(&seeders, seeder.as_deref()))
        .transpose()?;
    let mut rest = tenants.entries(&tenancy).await?;
    // Each tenant named with `--first` must be one this run migrates: a typo would otherwise
    // send the migration to everyone without the tenant meant to try it first.
    let mut stages = Vec::new();
    for key in &first {
        if stages
            .iter()
            .flatten()
            .any(|tenant: &Entry| tenant.key == *key)
        {
            continue;
        }
        let Some(at) = rest.iter().position(|tenant| tenant.key == *key) else {
            return Err(laravel::abort_with(
                404,
                format!("there's no tenant `{key}` among the tenants this run migrates"),
            ));
        };
        stages.push(vec![rest.remove(at)]);
    }
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    match chunk {
        Some(size) => stages.extend(rest.chunks(size as usize).map(<[Entry]>::to_vec)),
        None if !rest.is_empty() => stages.push(rest),
        None => {}
    }

    let mut outcomes = Vec::new();
    let mut stages = stages.into_iter();
    for stage in stages.by_ref() {
        // One tenant's failure doesn't stop the others in its stage, so each tenant's outcome is
        // collected.
        let done = task::map(stage, concurrency.max(1), async |tenant| {
            let outcome = async {
                let ran = tenancy.build(&tenant).await?;
                if let Some(seeder) = seeder {
                    tenancy.seed(&tenant, seeder).await?;
                }

                Ok(migrated(ran))
            }
            .await;

            Ok::<_, laravel::Error>((tenant.key, outcome))
        })
        .await?;
        let failed = done.iter().any(|(_, outcome)| outcome.is_err());
        outcomes.extend(done);
        if failed {
            break;
        }
    }
    let skipped: Vec<String> = stages.flatten().map(|tenant| tenant.key).collect();
    let code = report(outcomes, console);
    if !skipped.is_empty() {
        console.warn(format!(
            "The rollout stopped, so these tenants weren't migrated: {}",
            skipped.join(", ")
        ));
    }

    Ok(code)
}

/// Record that each tenant's existing database is its own, once, after upgrading to a version of
/// the package that records it.
///
/// A tenant runs only on a database that says it's the tenant's. Databases made before the
/// package recorded it say nothing, so each is adopted here. Only adopt databases you know are
/// their tenants': one a deleted tenant left behind under the same name would be adopted too.
#[command("tenants:adopt")]
pub async fn adopt(
    #[command(flatten)] tenants: Tenants,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    let tenants = tenants.entries(&tenancy).await?;
    let mut outcomes = Vec::new();
    for tenant in tenants {
        let outcome = tenancy.adopt(&tenant).await.map(|adopted| {
            if adopted {
                "adopted its database.".to_owned()
            } else {
                "its database was its own already.".to_owned()
            }
        });
        outcomes.push((tenant.key, outcome));
    }

    Ok(report(outcomes, console))
}

/// Drop each tenant's database and build it again from your tenant migrations.
#[command("tenants:migrate-fresh")]
pub async fn fresh(
    #[command(flatten)] tenants: Tenants,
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
        .then(|| crate::framework::find_seeder(&seeders, seeder.as_deref()))
        .transpose()?;
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    let tenants = tenants.entries(&tenancy).await?;

    let outcomes = task::map(tenants, concurrency.max(1), async |tenant| {
        let outcome = async {
            tenancy.drop_database(&tenant).await?;
            let ran = tenancy.build(&tenant).await?;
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
    #[command(flatten)] tenants: Tenants,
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
    let tenants = tenants.entries(&tenancy).await?;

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
    #[command(flatten)] tenants: Tenants,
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
    for tenant in tenants.entries(&tenancy).await? {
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
    #[command(flatten)] tenants: Tenants,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    seeders: Inject<Seeders>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let seeder = crate::framework::find_seeder(&seeders, seeder.as_deref())?;
    if !confirmed(force, console).await? {
        return Ok(1);
    }

    let mut outcomes = Vec::new();
    for tenant in tenants.entries(&tenancy).await? {
        let outcome = tenancy.seed(&tenant, seeder).await;
        outcomes.push((tenant.key, outcome.map(|()| "seeded.".to_owned())));
    }

    Ok(report(outcomes, console))
}

/// Put tenants down for maintenance, so their requests get a `503`.
#[command("tenants:down")]
pub async fn down(
    #[command(flatten)] tenants: Tenants,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    if !confirmed(force, console).await? {
        return Ok(1);
    }

    maintain(&tenancy, &tenants, true, console).await
}

/// Bring tenants back up after maintenance.
#[command("tenants:up")]
pub async fn up(
    #[command(flatten)] tenants: Tenants,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    maintain(&tenancy, &tenants, false, console).await
}

async fn maintain(
    tenancy: &Tenancy,
    tenants: &Tenants,
    down: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let command = if down { "tenants:down" } else { "tenants:up" };
    let maintain = tenancy
        .catalog
        .maintain
        .ok_or_else(|| not_turned_on("maintenance_mode", command))?;
    let mut outcomes = Vec::new();
    for tenant in tenants.entries(tenancy).await? {
        let outcome = maintain(tenant.key.clone(), down).await;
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
    let pool = tenancy
        .catalog
        .pending
        .ok_or_else(|| not_turned_on("pending_tenants", "tenants:pending-create"))?;
    let pending = (pool.all)().await?.len();
    if pending >= count {
        console.info(format!("There are {pending} pending tenants already."));

        return Ok(0);
    }

    let mut outcomes = Vec::new();
    for _ in pending..count {
        let tenant = (pool.create)().await?;
        // A tenant that isn't pending takes requests as soon as it exists, which a tenant made to
        // wait for a customer mustn't.
        if !tenant.pending {
            return Err(laravel::Error::msg(format!(
                "`HasPending::create_pending` made the tenant `{}`, which `is_pending` says isn't pending",
                tenant.key
            )));
        }
        let outcome = async {
            tenancy.refuse_reserved(&tenant.key)?;
            let ran = tenancy.build(&tenant).await?;

            Ok::<_, laravel::Error>(format!("created, {}", migrated(ran)))
        }
        .await;
        // A tenant whose database couldn't be built would wait in the supply for good, so it's
        // removed. `pull_pending` never hands out one that isn't built in the meantime.
        let outcome = match outcome {
            Err(error) => {
                // Claimed first, as `tenants:pending-clear` claims it: a listener may have failed
                // after the database was built, and a sign-up may have been given the tenant
                // since. That customer's tenant is never deleted under them.
                match (pool.claim)(tenant.key.clone()).await {
                    Ok(true) => {
                        // Quietly: no listener was told the database was ready. The row goes
                        // first, as the claimed tenant is no longer pending.
                        let _ = (tenancy.catalog.delete)(tenant.key.clone()).await;
                        let _ = tenancy.drop_database_then(&tenant, None).await;
                        Err(error.context("the tenant couldn't be built, so it was removed"))
                    }
                    Ok(false) => Err(error.context(
                        "the tenant couldn't be built, but it was given out since, so it was kept",
                    )),
                    Err(claim) => Err(error.context(format!(
                        "the tenant couldn't be built, and couldn't be claimed to be removed: {claim}"
                    ))),
                }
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
    let pool = tenancy
        .catalog
        .pending
        .ok_or_else(|| not_turned_on("pending_tenants", "tenants:pending-clear"))?;
    let pending: Vec<Entry> = (pool.all)().await?;
    if pending.is_empty() {
        console.info("There are no pending tenants.");

        return Ok(0);
    }

    let mut outcomes = Vec::new();
    for tenant in pending {
        let outcome = async {
            // The tenant is claimed first, as a sign-up would claim it, so one a customer has
            // been given since the list was read is never deleted under them.
            if !(pool.claim)(tenant.key.clone()).await? {
                return Ok("claimed since, so kept.".to_owned());
            }
            // Read before its row goes, so `DatabaseDropped` still carries it.
            let announce = tenancy.drop_announcer(&tenant).await?;
            // The row goes first. Claimed, the tenant is no longer pending, and would take
            // requests for as long as its row outlived its database.
            (tenancy.catalog.delete)(tenant.key.clone()).await?;
            tenancy
                .drop_database_then(&tenant, announce)
                .await
                .map_err(|error| {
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

/// Delete the tenants whose closing time has come, with their databases.
///
/// Turn closing tenants on with `.closing_tenants(Tenant::closes_at)` on
/// `TenancyServiceProvider`, which also schedules this command hourly.
#[command("tenants:prune")]
pub async fn prune(
    /// List the tenants that would be deleted, and delete nothing.
    #[arg(long)]
    dry_run: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let closing = tenancy
        .catalog
        .closing
        .ok_or_else(|| not_turned_on("closing_tenants(Tenant::closes_at)", "tenants:prune"))?;
    let now = laravel::now().timestamp();
    let due = (closing.due)(now).await?;
    if due.is_empty() {
        console.info("No tenant is due to close.");

        return Ok(0);
    }
    if dry_run {
        for (tenant, at) in &due {
            console.line(format!(
                "{} closed at {at}, and would be deleted.",
                tenant.key
            ));
        }

        return Ok(0);
    }

    let mut outcomes = Vec::new();
    for (tenant, _) in due {
        let outcome = async {
            // Read before its row goes, so `DatabaseDropped` still carries it.
            let announce = tenancy.drop_announcer(&tenant).await?;
            // The row is deleted only if the tenant is still due, so one reopened since the list
            // was read is kept. And it goes first: a tenant whose database outlived its row is
            // nobody's, while one whose row outlived its database would still take requests.
            if !(closing.delete_if_due)(tenant.id.clone(), now).await? {
                return Ok("no longer due: reopened, moved or deleted since.".to_owned());
            }
            tenancy
                .drop_database_then(&tenant, announce)
                .await
                .map_err(|error| {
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

/// Close tenants after a while: `tenants:prune` deletes them, with their databases, once it has
/// passed.
#[command("tenants:close")]
pub async fn close(
    /// The key of a tenant to close. Repeat it for more.
    #[arg(long = "tenant", value_name = "KEY", required = true)]
    keys: Vec<String>,
    /// How long until they close, such as `30d` or `12h`.
    #[arg(long = "in", value_name = "SPAN")]
    after: laravel::time::Span,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let closing = tenancy
        .catalog
        .closing
        .ok_or_else(|| not_turned_on("closing_tenants(Tenant::closes_at)", "tenants:close"))?;
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    let at = crate::closing::when(after)?;

    let mut outcomes = Vec::new();
    for key in keys {
        let outcome = match (closing.close)(key.clone(), at).await {
            Ok(true) => Ok(format!("closes at {at}.")),
            Ok(false) => Err(laravel::abort_with(
                404,
                format!("there's no tenant `{key}`"),
            )),
            Err(error) => Err(error),
        };
        outcomes.push((key, outcome));
    }

    Ok(report(outcomes, console))
}

/// Keep tenants that were closing.
#[command("tenants:reopen")]
pub async fn reopen(
    /// The key of a tenant to reopen. Repeat it for more.
    #[arg(long = "tenant", value_name = "KEY", required = true)]
    keys: Vec<String>,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let closing = tenancy
        .catalog
        .closing
        .ok_or_else(|| not_turned_on("closing_tenants(Tenant::closes_at)", "tenants:reopen"))?;

    let mut outcomes = Vec::new();
    for key in keys {
        let outcome = (closing.reopen)(key.clone()).await.map(|reopened| {
            if reopened {
                "reopened."
            } else {
                "wasn't closing."
            }
            .to_owned()
        });
        outcomes.push((key, outcome));
    }

    Ok(report(outcomes, console))
}

/// Run one of your commands once for each tenant, as that tenant, one tenant after another.
///
/// Register the command with `.tenant_command::<..>()` on `TenancyServiceProvider` first. Pass
/// its own arguments after `--`: `laravel tenants:run digest:send --tenant acme -- --dry-run`.
#[command("tenants:run")]
pub async fn run(
    /// The command to run, as it's named.
    #[arg(value_name = "COMMAND")]
    command: String,
    #[command(flatten)] tenants: Tenants,
    /// The command's own arguments and options, after `--`.
    #[arg(last = true, value_name = "ARGS")]
    args: Vec<String>,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let Some(registered) = tenancy
        .tenant_commands
        .iter()
        .find(|registered| registered.name == command)
        .cloned()
    else {
        let names: Vec<&str> = tenancy
            .tenant_commands
            .iter()
            .map(|registered| registered.name.as_str())
            .collect();
        let known = if names.is_empty() {
            "none are registered".to_owned()
        } else {
            format!("those registered are {}", names.join(", "))
        };
        return Err(laravel::Error::msg(format!(
            "`{command}` isn't a command `tenants:run` may run: register it with \
             `.tenant_command::<..>()` on `TenancyServiceProvider` ({known})"
        )));
    };
    let mut args = args;
    args.insert(0, command.clone());
    // Arguments the command doesn't take are refused before it runs for anyone.
    (registered.check)(&args)?;
    let tenants = tenants.entries(&tenancy).await?;

    let mut outcomes = Vec::new();
    for tenant in tenants {
        console.info(format!("{}: running `{command}`", tenant.key));
        let outcome = async {
            let bound = tenancy.bound(&tenant).await?;
            match crate::scope::enter(bound, (registered.run)(args.clone(), console)).await? {
                0 => Ok("done.".to_owned()),
                code => Err(laravel::Error::msg(format!("exited with {code}."))),
            }
        }
        .await;
        outcomes.push((tenant.key, outcome));
    }

    Ok(report(outcomes, console))
}

/// Check your tenants and their databases for problems, without changing anything.
///
/// Exits with `1` when it finds a problem that lets one tenant reach another's data or keeps a
/// tenant from working. Warnings don't change the exit code.
#[command("tenants:check")]
pub async fn check(
    /// Print what was found as JSON, for scripts.
    #[arg(long)]
    json: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let report = tenancy.check().await;
    let failed = report
        .findings
        .iter()
        .any(|finding| finding.level == crate::check::Level::Fail);
    if json {
        let json = serde_json::json!({
            "ok": !failed,
            "tenants": report.tenants,
            "findings": report.findings,
        });
        console.line(serde_json::to_string_pretty(&json)?);

        return Ok(u8::from(failed));
    }

    for finding in &report.findings {
        let line = match &finding.tenant {
            Some(tenant) => format!("{tenant}: {} [{}]", finding.message, finding.code),
            None => format!("{} [{}]", finding.message, finding.code),
        };
        match finding.level {
            crate::check::Level::Fail => console.error(line),
            crate::check::Level::Warn => console.warn(line),
        }
    }
    if report.findings.is_empty() {
        console.success(format!(
            "Checked {} tenant(s): no problems found.",
            report.tenants
        ));
    } else if !failed {
        console.info(format!(
            "Checked {} tenant(s): only warnings.",
            report.tenants
        ));
    }

    Ok(u8::from(failed))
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
    let [tenant] = <[Entry; 1]>::try_from(Tenants::only(tenant).entries(&tenancy).await?)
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
            "use laravel::db::Transaction;

pub async fn migrate({parameter}: &mut Transaction<'_>) -> laravel::Result<()> {{
{body}
}}
"
        )
    }
}
