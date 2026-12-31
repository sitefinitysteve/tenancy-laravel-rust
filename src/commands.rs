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
use crate::tenant::{Entry, Removal, not_turned_on};

mod rollout;

/// List your tenants and their databases.
#[command("tenants:list")]
pub async fn list(
    #[command(flatten)] selection: Tenants,
    /// Only tenants marked pending in the central catalog.
    #[arg(long)]
    pending: bool,
    /// Print a JSON array for scripts.
    #[arg(long)]
    json: bool,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<()> {
    let catalog = &tenancy.catalog;
    if pending && catalog.pending.is_none() {
        return Err(not_turned_on("pending_tenants", "tenants:list --pending"));
    }
    let mut tenants = selection.inventory(&tenancy).await?;
    if pending {
        tenants.retain(|tenant| tenant.pending);
    }
    if json {
        // Only catalog metadata. Never serialize an Entry (it can contain a server URL)
        // or turn a missing capability into an assertion that a tenant is ready.
        let rows: Vec<_> = tenants
            .iter()
            .map(|tenant| {
                let mode = tenancy.isolation_of(tenant).ok();
                serde_json::json!({
                    "tenant": tenant.key,
                    "isolation": mode.map(|value| value.to_string()),
                    "target": mode.filter(|value| *value != crate::Isolation::Rows)
                        .and_then(|_| tenancy.database(tenant).ok()),
                    "maintenance": catalog.maintain.map(|_| tenant.down),
                    "pending": catalog.pending.as_ref().map(|_| tenant.pending),
                    "reserved": tenancy.is_reserved(&tenant.key),
                })
            })
            .collect();
        console.line(serde_json::to_string(&rows)?);
        return Ok(());
    }
    if tenants.is_empty() {
        console.info("No tenants match this selection.");

        return Ok(());
    }

    if tenancy.mixed() {
        console.table(
            ["Tenant", "Isolation", "Target"],
            tenants.iter().map(|tenant| {
                [
                    tenant.key.clone(),
                    tenancy
                        .isolation_of(tenant)
                        .map(|mode| mode.to_string())
                        .unwrap_or_else(|_| "invalid".to_owned()),
                    tenancy
                        .database(tenant)
                        .unwrap_or_else(|error| error.to_string()),
                ]
            }),
        );
    } else {
        console.table(
            ["Tenant", "Database"],
            tenants.iter().map(|tenant| {
                [
                    tenant.key.clone(),
                    tenancy
                        .database(tenant)
                        .unwrap_or_else(|error| error.to_string()),
                ]
            }),
        );
    }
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

/// What a command that changes tenants' databases reports for a tenant it leaves alone because
/// its provisioning hasn't made it ready: its database is its provisioning's to build.
const NOT_READY: &str = "skipped: its provisioning hasn't made it ready.";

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
///
/// `--plan` prints the stages the same options would run, and changes nothing.
///
/// `--rollout release-42` keeps the rollout on disk under that name. `--pause`, `--resume`,
/// `--retry-failed` and `--status` then act on it, from any process on the machine.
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
    /// Print the stages these options would run, in order, and change nothing.
    #[arg(long)]
    plan: bool,
    #[command(flatten)] rollout: rollout::Options,
    tenancy: Inject<Tenancy>,
    seeders: Inject<Seeders>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let rollout = match rollout.request(&tenancy)? {
        rollout::Request::None => None,
        rollout::Request::Start(rollout) => Some(rollout),
        rollout::Request::Status(rollout) => return rollout.status(&tenancy, console).await,
        rollout::Request::Pause(rollout) => return rollout.pause(console).await,
        rollout::Request::Continue(rollout, work) => {
            if !confirmed(force, console).await? {
                return Ok(1);
            }
            return rollout.carry_on(&tenancy, work, concurrency, console).await;
        }
    };
    let seeding = seed || seeder.is_some();
    let seeder_name = seeder.clone();
    let seeder = seeding
        .then(|| crate::framework::find_seeder(&seeders, seeder.as_deref()))
        .transpose()?;
    let (stages, canaries) = stages(tenants.entries(&tenancy).await?, &first, chunk)?;
    if plan {
        print_plan(
            &tenancy,
            &stages,
            canaries,
            concurrency,
            seeding.then_some(seeder_name),
            console,
        );
        return Ok(0);
    }
    if !confirmed(force, console).await? {
        return Ok(1);
    }
    if let Some(rollout) = rollout {
        return rollout
            .start(&tenancy, stages, canaries, concurrency, console)
            .await;
    }

    let mut outcomes = Vec::new();
    let mut stages = stages.into_iter();
    for (index, stage) in stages.by_ref().enumerate() {
        let canary = index < canaries;
        // One tenant's failure doesn't stop the others in its stage, so each tenant's outcome is
        // collected.
        let done = task::map(stage, concurrency.max(1), async |tenant| {
            let outcome = async {
                if !crate::provisioning::is_ready(&tenancy, &tenant).await? {
                    // A tenant named to try the migration first that can't try it stops the
                    // rollout: the rest would otherwise get a migration nobody tried.
                    if canary {
                        return Err(laravel::Error::msg(
                            "its provisioning hasn't made it ready, so it can't try the migration \
                             first",
                        ));
                    }
                    return Ok(NOT_READY.to_owned());
                }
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

/// The stages `tenants:migrate` runs `tenants` in, and how many of them are tenants named with
/// `--first`, which come first, one to a stage. `--plan` prints what this returns, so a plan and the
/// run it describes can't drift apart.
fn stages(
    mut rest: Vec<Entry>,
    first: &[String],
    chunk: Option<u32>,
) -> laravel::Result<(Vec<Vec<Entry>>, usize)> {
    // Each tenant named with `--first` must be one this run migrates: a typo would otherwise
    // send the migration to everyone without the tenant meant to try it first.
    let mut stages: Vec<Vec<Entry>> = Vec::new();
    for key in first {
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
    let canaries = stages.len();
    match chunk {
        Some(size) => stages.extend(rest.chunks(size as usize).map(<[Entry]>::to_vec)),
        None if !rest.is_empty() => stages.push(rest),
        None => {}
    }

    Ok((stages, canaries))
}

/// Prints the stages `tenants:migrate --plan` found.
fn print_plan(
    tenancy: &Tenancy,
    stages: &[Vec<Entry>],
    canaries: usize,
    concurrency: usize,
    seeder: Option<Option<String>>,
    console: &mut Console,
) {
    if stages.is_empty() {
        console.info("There are no tenants to migrate.");
        return;
    }
    for (index, stage) in stages.iter().enumerate() {
        let keys: Vec<std::borrow::Cow<'_, str>> = stage
            .iter()
            .map(|tenant| {
                if tenancy.mixed() {
                    let mode = tenancy
                        .isolation_of(tenant)
                        .map_or("invalid", |mode| mode.as_str());
                    format!("{} ({mode})", tenant.key).into()
                } else {
                    tenant.key.as_str().into()
                }
            })
            .collect();
        let first = if index < canaries { " (first)" } else { "" };
        console.line(format!("Stage {}{first}: {}", index + 1, keys.join(", ")));
    }
    let tenants: usize = stages.iter().map(Vec::len).sum();
    let seeding = match seeder {
        None => "without seeding".to_owned(),
        Some(None) => "then seeded with the default seeder".to_owned(),
        Some(Some(name)) => format!("then seeded with `{name}`"),
    };
    console.info(format!(
        "{tenants} tenant(s) in {} stage(s), up to {} at a time, {seeding}. Nothing was migrated.",
        stages.len(),
        concurrency.max(1),
    ));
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
            if !crate::provisioning::is_ready(&tenancy, &tenant).await? {
                return Ok(NOT_READY.to_owned());
            }
            let ran = tenancy.fresh(&tenant).await?;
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
        // A tenant that isn't ready gets its copies once it is.
        let ready = crate::provisioning::is_ready(&tenancy, &tenant).await;
        if !matches!(ready, Ok(true)) {
            return Ok((tenant.key, ready.map(|_| NOT_READY.to_owned())));
        }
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
    // A run for every tenant leaves out those with a teardown, which drops their databases
    // itself. One that hasn't finished may have left a database, which `migrate:fresh` would
    // then leave behind with nothing that remembers it, so it's reported, and the run fails.
    if crate::lifecycle::turned_on(&tenancy) {
        for (id, key, status, stage, _, _) in crate::lifecycle::unfinished().await? {
            if tenants.every_but(&key) {
                outcomes.push((
                    key,
                    Err(laravel::Error::msg(format!(
                        "its teardown `{id}` is unfinished ({}, at its {stage} stage), so its \
                         database may still be there: finish it with `tenants:prune \
                         --operation {id}` first",
                        status.label()
                    ))),
                ));
            }
        }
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
        let outcome = match crate::provisioning::is_ready(&tenancy, &tenant).await {
            Ok(true) => tenancy
                .seed(&tenant, seeder)
                .await
                .map(|()| "seeded.".to_owned()),
            ready => ready.map(|_| NOT_READY.to_owned()),
        };
        outcomes.push((tenant.key, outcome));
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
        let key = tenant.key.clone();
        let outcome = maintain(tenant, down).await;
        let done = if down { "down." } else { "up." };
        outcomes.push((key, outcome.map(|()| done.to_owned())));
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
    let mut pending = 0;
    for tenant in (pool.all)().await? {
        if tenancy.uses_default_isolation(&tenant) {
            pending += 1;
        }
    }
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
            if tenancy.isolation_of(&tenant)? != tenancy.config.isolation {
                return Err(laravel::Error::msg(
                    "a pending tenant must use the configured default isolation",
                ));
            }
            let ran = tenancy.build(&tenant).await?;

            Ok::<_, laravel::Error>(format!("created, {}", migrated(ran)))
        }
        .await;
        // A tenant whose database couldn't be built would wait in the supply for good, so it's
        // removed. `pull_pending` never hands out one that isn't built in the meantime.
        let outcome = match outcome {
            Err(error) => {
                // Claimed and deleted at once, as `tenants:pending-clear` removes it: a listener
                // may have failed after the database was built, and a sign-up may have been given
                // the tenant since. That customer's tenant is never deleted under them, and nor is
                // a tenant given its key since.
                let guard = match tenancy.coordinate(&tenant, false).await {
                    Ok(guard) => guard,
                    Err(busy) => {
                        outcomes.push((
                            tenant.key,
                            Err(error.context(format!("cleanup deferred: {busy}"))),
                        ));
                        continue;
                    }
                };
                match (pool.remove)(tenant.clone()).await {
                    Ok(Removal::Removed(deleted)) => {
                        // Quietly: no listener was told the database was ready. The row went
                        // first, as the claimed tenant is no longer pending. Dropped even when a
                        // listener of the deletion failed, since the row is gone either way.
                        let error = match tenancy.drop_database_then(&tenant, None, guard).await {
                            Ok(_) => error.context("the tenant couldn't be built, so it was removed"),
                            Err(dropped) => error.context(format!(
                                "the tenant couldn't be built, so it was deleted, but its database \
                                 is still there: {dropped:#}"
                            )),
                        };
                        Err(match deleted {
                            Some(deleted) => error.context(format!(
                                "a listener of the tenant's deletion failed: {deleted:#}"
                            )),
                            None => error,
                        })
                    }
                    Ok(Removal::Kept) => Err(error.context(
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
            // Its database's name is checked first: a pending tenant whose stored name isn't
            // one the package can use has its row removed, and nothing is dropped.
            let valid = tenancy.location(&tenant).is_ok();
            // Read before its row goes, so `DatabaseDropped` still carries it.
            let subject = if valid {
                tenancy.database_subject(&tenant).await?
            } else {
                None
            };
            // Claimed and deleted at once, as a sign-up would claim it, so one a customer has been
            // given since the list was read is never deleted under them, and a tenant given its
            // key since is left alone. The row goes before the database: claimed, the tenant is
            // no longer pending, and would take requests for as long as its row outlived its
            // database.
            // Take the target lock before removing the row so a busy drop leaves it discoverable.
            let guard = if valid { tenancy.coordinate(&tenant, false).await? } else { None };
            let Removal::Removed(deleted) = (pool.remove)(tenant.clone()).await? else {
                return Ok("claimed or changed since, so kept.".to_owned());
            };
            // The row is gone, so the database goes too, even when a listener of the deletion
            // failed: nothing would find the database again to drop it later.
            if valid {
                tenancy
                    .drop_database_then(&tenant, subject, guard)
                    .await
                    .map_err(|error| {
                        error.context(format!(
                            "`{}` was deleted, but its database is still there",
                            tenant.key
                        ))
                    })?
                    .map_err(|error| {
                        error.context(format!(
                            "`{}` was deleted with its database, but a listener of \
                             `DatabaseDropped` failed",
                            tenant.key
                        ))
                    })?;
            }
            if let Some(deleted) = deleted {
                return Err(deleted.context(format!(
                    "`{}` was deleted, but a listener of its deletion failed",
                    tenant.key
                )));
            }
            if !valid {
                return Ok(
                    "deleted. Its database name isn't one the package can use, so nothing was dropped."
                        .to_owned(),
                );
            }

            Ok("deleted.".to_owned())
        }
        .await;
        outcomes.push((tenant.key, outcome));
    }

    Ok(report(outcomes, console))
}

/// Tear down the tenants whose closing time has come, with their databases, and take up every
/// teardown that stopped partway.
///
/// Turn it on with `.closing_tenants(Tenant::closes_at)` or `.deprovisioning()` on
/// `TenancyServiceProvider`, which also schedules this command hourly.
#[command("tenants:prune")]
pub async fn prune(
    /// List what would be torn down or taken up again, and change nothing.
    #[arg(long)]
    dry_run: bool,
    /// Take up only the teardown with this ID.
    #[arg(long, value_name = "ID")]
    operation: Option<String>,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    if !crate::lifecycle::turned_on(&tenancy) {
        return Err(not_turned_on(
            "closing_tenants(Tenant::closes_at)` or `.deprovisioning()",
            "tenants:prune",
        ));
    }
    // Checked even with nothing due, so a missing migration is found before it's needed.
    crate::lifecycle::require_now(&tenancy, crate::lifecycle::Needs::of(&tenancy)).await?;
    if let Some(id) = operation {
        return prune_one(&tenancy, &id, dry_run, console).await;
    }

    let mut outcomes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Teardowns that stopped partway first, found by their own records: a failed one is taken
    // up again even when no tenant is due.
    let mut after: Option<String> = None;
    loop {
        let page = crate::lifecycle::resumable(after.as_deref()).await?;
        let Some(last) = page.last() else {
            break;
        };
        after = Some(last.id.clone());
        for resumable in page {
            let crate::lifecycle::Resumable { id, key, .. } = &resumable;
            if !seen.insert(id.clone()) {
                continue;
            }
            if dry_run {
                console.line(format!(
                    "{key}: its teardown `{id}` would be taken up again: {}, at its {} stage, and \
                     its row then {}.",
                    resumable.status.label(),
                    resumable.stage,
                    if resumable.deletes_row {
                        "deleted"
                    } else {
                        "kept"
                    }
                ));
                continue;
            }
            let outcome = taken_up(&tenancy, id).await;
            outcomes.push((key.clone(), outcome));
        }
    }
    if let Some(closing) = tenancy.catalog.closing {
        let now = laravel::now().timestamp();
        for (tenant, at) in (closing.due)(now).await? {
            if dry_run {
                // One with a teardown already was listed above, or is complete.
                let found = crate::lifecycle::find_for(&tenant.id).await?;
                if !found.is_some_and(|found| found.is_of(&tenant)) {
                    console.line(format!(
                        "{} closed at {at}, and would be torn down.",
                        tenant.key
                    ));
                }
                continue;
            }
            let outcome = async {
                match crate::lifecycle::claim(
                    &tenancy,
                    &tenant,
                    crate::lifecycle::Intent::Delete,
                    Some((at, now)),
                )
                .await?
                {
                    crate::lifecycle::Claimed::Operation(operation) => {
                        if operation.status() == crate::lifecycle::Status::Held {
                            return Ok(None);
                        }
                        if !seen.insert(operation.id().to_owned()) {
                            return Ok(None);
                        }
                        taken_up(&tenancy, operation.id()).await.map(Some)
                    }
                    crate::lifecycle::Claimed::NotDue | crate::lifecycle::Claimed::Gone => Ok(
                        Some("no longer due: reopened, moved or deleted since.".to_owned()),
                    ),
                }
            }
            .await;
            match outcome {
                Ok(None) => {}
                Ok(Some(done)) => outcomes.push((tenant.key, Ok(done))),
                Err(error) => outcomes.push((tenant.key, Err(error))),
            }
        }
    }
    if outcomes.is_empty() && !dry_run {
        console.info("No tenant is due to close. No teardown is waiting.");
    }

    Ok(report(outcomes, console))
}

/// Takes up the teardown `id`, and says what came of it.
async fn taken_up(tenancy: &Tenancy, id: &str) -> laravel::Result<String> {
    match crate::lifecycle::run(tenancy, id).await {
        Ok(crate::lifecycle::Ran::Completed(after)) => {
            if let Some(error) = after.dropped {
                return Err(error.context(format!(
                    "torn down (`{id}`), but a listener of `DatabaseDropped` failed"
                )));
            }
            if let Some(error) = after.deleted {
                return Err(error.context(format!(
                    "torn down (`{id}`), but a listener of its deletion failed"
                )));
            }
            if after.deleted_row {
                Ok("deleted.".to_owned())
            } else {
                Ok("torn down, and its row kept.".to_owned())
            }
        }
        Ok(crate::lifecycle::Ran::Busy) => Ok(format!(
            "its teardown `{id}` is held by another worker now."
        )),
        Ok(crate::lifecycle::Ran::AlreadyComplete) => {
            Ok(format!("its teardown `{id}` is complete already."))
        }
        Err(error) => Err(error.context(format!(
            "its teardown `{id}` stopped, and will be taken up again"
        ))),
    }
}

async fn prune_one(
    tenancy: &Tenancy,
    id: &str,
    dry_run: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let Some((status, key)) = crate::lifecycle::status_of(id).await? else {
        return Err(laravel::Error::msg(format!(
            "there's no tenant teardown `{id}`"
        )));
    };
    if dry_run {
        console.line(format!(
            "{key}: its teardown `{id}` is {}, and would be taken up if it's waiting.",
            status.label()
        ));

        return Ok(0);
    }
    let outcome = taken_up(tenancy, id).await;

    Ok(report(vec![(key, outcome)], console))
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
    /// Stop before the next tenant if this command fails.
    #[arg(long)]
    stop_on_failure: bool,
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

    use crate::events::CommandOutcome;
    let batch = laravel::str::ulid().to_string();
    let mut outcomes = Vec::new();
    for tenant in tenants {
        crate::events::command_starting(&tenant, &command, &batch).await;
        let started = std::time::Instant::now();
        console.info(format!("{}: running `{command}`", tenant.key));
        let result = async {
            if !crate::provisioning::is_ready(&tenancy, &tenant).await? {
                return Ok(None);
            }
            let bound = tenancy.bound_checked(&tenant).await?;
            let current = (tenancy.catalog.fresh_by_id)(tenant.id.clone())
                .await?
                .filter(|current| tenant.same_target(current))
                .ok_or_else(|| laravel::Error::msg("the selected tenant changed or was deleted"))?;
            if !crate::provisioning::is_ready(&tenancy, &current).await? {
                return Ok(None);
            }
            crate::scope::enter(bound, (registered.run)(args.clone(), console))
                .await
                .map(Some)
        }
        .await;
        let (status, outcome) = match result {
            Ok(None) => (CommandOutcome::Skipped, Ok(NOT_READY.to_owned())),
            Ok(Some(0)) => (CommandOutcome::Completed, Ok("done.".to_owned())),
            Ok(Some(code)) => (
                CommandOutcome::Failed,
                Err(laravel::Error::msg(format!("exited with {code}."))),
            ),
            Err(error) => (CommandOutcome::Failed, Err(error)),
        };
        crate::events::command_finished(&tenant, &command, &batch, status, started.elapsed()).await;
        outcomes.push((tenant.key, outcome));
        if stop_on_failure && status == CommandOutcome::Failed {
            break;
        }
    }

    Ok(report(outcomes, console))
}

/// Check your tenants and their databases for problems, without changing anything.
///
/// Exits with `1` when it finds a problem that lets one tenant reach another's data or keeps a
/// tenant from working. Warnings don't change the exit code. With `--require-migrated`, a tenant
/// whose database hasn't run every tenant migration, or whose migration history can't be read, is
/// a problem too, so a deploy can wait for a rollout to finish.
#[command("tenants:check")]
pub async fn check(
    /// Print what was found as JSON, for scripts.
    #[arg(long)]
    json: bool,
    /// Fail when a ready tenant's database hasn't run every tenant migration, or its migration
    /// history can't be read.
    #[arg(long)]
    require_migrated: bool,
    /// Include local pool leases, storage bytes and database sessions where measurable.
    #[arg(long)]
    resources: bool,
    #[command(flatten)] disks: crate::check::Disks,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let mut report = tenancy.check(resources, disks.scan()?).await;
    if require_migrated {
        report.require_migrated(tenancy.config.isolation);
    }
    let failed = report
        .findings
        .iter()
        .any(|finding| finding.level == crate::check::Level::Fail);
    if json {
        let mut json = serde_json::json!({
            "ok": !failed,
            "tenants": report.tenants,
            "findings": report.findings,
        });
        if resources {
            json["resources"] = serde_json::to_value(&report.usage)?;
        }
        console.line(serde_json::to_string_pretty(&json)?);

        return Ok(u8::from(failed));
    }

    for usage in &report.usage {
        let display =
            |value: Option<i64>| value.map_or_else(|| "unavailable".to_owned(), |v| v.to_string());
        console.line(format!(
            "{}: {} local leases, storage bytes {}, database sessions {}",
            usage.tenant,
            usage.local_leases,
            display(usage.storage_bytes),
            display(usage.database_sessions)
        ));
        for disk in &usage.disks {
            console.line(format!("{}: {disk}", usage.tenant));
        }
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

/// Start the tenant provisionings whose start was lost, and run `on_ready` again for ready
/// tenants it didn't finish for. The provider schedules it every minute.
#[command("provisioning:dispatch")]
pub async fn provisioning_dispatch(
    /// Start a provisioning only when its start was last dispatched at least this many seconds
    /// ago: newer ones are still on their way to a worker.
    #[arg(long, value_name = "SECONDS", default_value_t = 60)]
    after: u32,
    /// Dispatch `on_ready` again only when it was last dispatched at least this many seconds
    /// ago, which leaves time for its own job's retries.
    #[arg(long, value_name = "SECONDS", default_value_t = 600)]
    notify_after: u32,
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let dispatched = crate::provisioning::dispatch(i64::from(after), i64::from(notify_after)).await;
    if let Ok(dispatched) = &dispatched {
        console.info(format!(
            "Started {} provisioning(s), and dispatched `on_ready` for {} ready tenant(s).",
            dispatched.started, dispatched.notified
        ));
    }
    // Tried even when the provisionings couldn't be looked at: a ready event mustn't wait on
    // them.
    let delivered = async {
        crate::lifecycle::require_now(&tenancy, crate::lifecycle::Needs::of(&tenancy)).await?;
        Box::pin(crate::scope::central(crate::lifecycle::drain(
            None,
            Some(crate::lifecycle::Source::Recipe),
        )))
        .await
    }
    .await;
    if let Ok(delivered) = &delivered {
        console.info(delivered_events(delivered));
    }
    match (dispatched, delivered) {
        (Err(error), Err(events)) => {
            laravel::report(events);
            Err(error)
        }
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error),
        (Ok(_), Ok(delivered)) => Ok(u8::from(delivered.failed > 0)),
    }
}

/// What a sweep of lifecycle events did, for the console.
fn delivered_events(delivered: &crate::lifecycle::Drained) -> String {
    let mut line = format!("Delivered {} tenant event(s).", delivered.delivered);
    if delivered.failed > 0 {
        line.push_str(&format!(
            " {} failed, and will be tried again: see the reported errors.",
            delivered.failed
        ));
    }

    line
}

/// Deliver the tenant lifecycle events that are due, such as `TenantReady`, and delete the
/// records of those delivered over a week ago. The provider schedules it every minute when it
/// turns on provisioning, pending tenants or closing tenants.
#[command("tenants:dispatch-events")]
pub async fn dispatch_events(
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let needs = crate::lifecycle::Needs::of(&tenancy);
    if !needs.events {
        return Err(laravel::Error::msg(
            "add `.provision_with::<..>()`, `.pending_tenants()`, `.closing_tenants(..)` or \
             `.deprovisioning()` to `TenancyServiceProvider` to use `tenants:dispatch-events`: without them no tenant \
             lifecycle events are recorded",
        ));
    }
    crate::lifecycle::require_now(&tenancy, needs).await?;
    let delivered = Box::pin(crate::scope::central(crate::lifecycle::drain(None, None))).await?;
    let pruned = crate::scope::central(crate::lifecycle::prune()).await?;
    console.info(delivered_events(&delivered));
    if pruned > 0 {
        console.info(format!(
            "Deleted the records of {pruned} delivered event(s)."
        ));
    }

    Ok(u8::from(delivered.failed > 0))
}

/// Record tenants made before provisioning was turned on as ready, once each one's database is
/// checked to be its own and fully migrated. Until then they stay closed.
#[command("provisioning:adopt")]
pub async fn provisioning_adopt(
    /// The tenant to adopt. Repeat the option to name several.
    #[arg(long = "tenant", value_name = "KEY", required = true)]
    keys: Vec<String>,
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
    for key in keys {
        let outcome = async {
            // From the writer, as `adopt` checks the tenant again.
            let keyed = (tenancy.catalog.keyed)(key.clone()).await?;
            let [tenant] = keyed.as_slice() else {
                return Err(laravel::abort_with(
                    404,
                    format!("there's no tenant `{key}`, or more than one has the key"),
                ));
            };
            if crate::provisioning::adopt(&tenancy, tenant).await? {
                Ok("adopted: it's ready.".to_owned())
            } else {
                Ok("it has a provisioning already.".to_owned())
            }
        }
        .await;
        outcomes.push((key, outcome));
    }

    Ok(report(outcomes, console))
}

/// Retry tenant provisionings that failed, each from the step that failed.
#[command("provisioning:retry")]
pub async fn provisioning_retry(
    /// The provisionings' IDs.
    #[arg(required = true, value_name = "ID")]
    ids: Vec<String>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let mut failing = false;
    for given in &ids {
        // Read as a ULID, which Laravel shows in lowercase and reads in either case.
        let id = given
            .parse::<laravel::str::Ulid>()
            .map_or_else(|_| given.clone(), |ulid| ulid.to_string());
        // One that can't be retried doesn't keep the others from being retried.
        match crate::provisioning::retry(&id).await {
            Ok(true) => console.success(format!("The provisioning `{id}` was retried.")),
            Ok(false) => {
                console.error(format!(
                    "The provisioning `{id}` wasn't retried: there's no failed provisioning with \
                     that ID."
                ));
                failing = true;
            }
            Err(error) => {
                // The run may have been reset before the error, as when its job couldn't be
                // queued, and `workflow:recover` would then go on with it.
                console.error(format!(
                    "Retrying the provisioning `{id}` returned an error: {error}. Check its \
                     status before you retry it again."
                ));
                failing = true;
            }
        }
    }

    Ok(u8::from(failing))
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
