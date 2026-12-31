//! Rollouts of `tenants:migrate` that are kept on disk, so they can be paused, resumed, and have
//! their failed tenants tried again, by this process or a later one.
//!
//! A rollout is a file in the directory given to `coordinate_migrations`, beside the locks that
//! keep two processes off one tenant's database. It's written before a tenant's migrations start
//! and again when they end, so a tenant that was started and never finished is known to be one.

use std::fs::{File, TryLockError};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use laravel::Result;
use laravel::console::{Console, clap};
use laravel::task;
use serde::{Deserialize, Serialize};

use super::{NOT_READY, migrated};
use crate::tenancy::{Tenancy, central_database};
use crate::tenant::Entry;
use crate::{Isolation, MigrationBusy, framework, scope};

/// The options that choose which tenants a run migrates, or how. A rollout keeps its own.
const PLANNING: [&str; 7] = [
    "keys", "skipped", "first", "chunk", "seed", "seeder", "plan",
];

/// How long a command waits for another to finish writing the rollout's file.
const PATIENCE: Duration = Duration::from_secs(10);

/// The format of the file. One written by a version that keeps something else is refused.
const FORMAT: u32 = 1;

#[derive(Debug, clap::Args)]
pub struct Options {
    /// Keep the rollout under this name, so it can be paused and resumed. Needs
    /// `coordinate_migrations`.
    #[arg(
        long = "rollout",
        value_name = "NAME",
        value_parser = name,
        conflicts_with_all = ["seed", "seeder", "plan"]
    )]
    rollout: Option<String>,
    /// Show how far the rollout has come, and change nothing.
    #[arg(
        long,
        requires = "rollout",
        conflicts_with_all = PLANNING,
        conflicts_with_all = ["pause", "resume", "retry_failed", "concurrency", "force"]
    )]
    status: bool,
    /// Start no more of the rollout's tenants. Those being migrated now finish.
    #[arg(
        long,
        requires = "rollout",
        conflicts_with_all = PLANNING,
        conflicts_with_all = ["resume", "retry_failed", "concurrency", "force"]
    )]
    pause: bool,
    /// Carry on with the tenants the rollout hasn't migrated yet.
    #[arg(
        long,
        requires = "rollout",
        conflicts_with_all = PLANNING,
        conflicts_with = "retry_failed"
    )]
    resume: bool,
    /// Migrate the rollout's failed and interrupted tenants again, and no others.
    #[arg(long, requires = "rollout", conflicts_with_all = PLANNING)]
    retry_failed: bool,
}

/// What `tenants:migrate` was asked to do with a rollout.
pub(super) enum Request {
    /// Nothing: migrate as ever, and keep no record.
    None,
    Start(Rollout),
    Status(Rollout),
    Pause(Rollout),
    Continue(Rollout, Work),
}

/// Which of a rollout's tenants a run migrates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Work {
    /// Those that haven't been migrated.
    Waiting,
    /// Those that failed, or were started and never finished.
    Failed,
}

impl Options {
    pub(super) fn request(&self, tenancy: &Tenancy) -> Result<Request> {
        let Some(name) = &self.rollout else {
            return Ok(Request::None);
        };
        let rollout = Rollout::named(tenancy, name)?;

        Ok(if self.status {
            Request::Status(rollout)
        } else if self.pause {
            Request::Pause(rollout)
        } else if self.resume {
            Request::Continue(rollout, Work::Waiting)
        } else if self.retry_failed {
            Request::Continue(rollout, Work::Failed)
        } else {
            Request::Start(rollout)
        })
    }
}

/// A rollout's name, which names its files: nothing in it can lead out of the directory, or name
/// one file two ways where file names ignore case.
fn name(text: &str) -> std::result::Result<String, String> {
    let safe =
        |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte);
    if text.is_empty() || text.len() > 64 || !text.bytes().all(safe) {
        return Err(
            "a rollout's name is 1 to 64 lowercase letters, digits, `-`, and `_`".to_owned(),
        );
    }

    Ok(text.to_owned())
}

/// What the file holds. It names tenants by key and primary key, and says where each one's
/// database is only as a digest, so it never holds a server's address or password.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    format: u32,
    name: String,
    /// A digest of where the central database is: a primary key means nothing in another one.
    central: String,
    /// The names of the tenant migrations the rollout is of.
    migrations: Vec<String>,
    paused: bool,
    /// How many of the first stages are a tenant named with `--first`.
    canaries: usize,
    stages: Vec<Vec<Planned>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Planned {
    key: String,
    /// The tenant's primary key, as text. A key alone may be a later tenant's.
    id: String,
    /// A digest of where the tenant's data was when the rollout was planned.
    location: String,
    progress: Progress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Progress {
    Waiting,
    /// Written before the tenant's migrations start. With no process running the rollout, it says
    /// the one that was stopped partway, and what it did to the tenant isn't known.
    Started,
    Migrated,
    /// Its provisioning hadn't made it ready. Resuming looks again.
    Skipped,
    Failed(Reason),
}

/// Why a tenant failed. The error itself is only logged: it may quote a query or a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Changed,
    NotReady,
    Busy,
    Error,
}

impl std::fmt::Display for Reason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Changed => {
                "it was deleted, or its key or database changed, since the rollout was planned. \
                 Start a new rollout for the tenants as they are now"
            }
            Self::NotReady => {
                "its provisioning hasn't made it ready, so it can't try the migration first"
            }
            Self::Busy => "its database is busy with another migration or drop",
            Self::Error => "its migration failed. The error is in your application's logs",
        })
    }
}

impl Work {
    fn includes(self, progress: Progress) -> bool {
        match self {
            Self::Waiting => matches!(progress, Progress::Waiting | Progress::Skipped),
            Self::Failed => matches!(progress, Progress::Started | Progress::Failed(_)),
        }
    }
}

impl State {
    fn count(&self, matching: impl Fn(Progress) -> bool) -> usize {
        self.stages
            .iter()
            .flatten()
            .filter(|tenant| matching(tenant.progress))
            .count()
    }

    fn unfinished(&self, work: Work) -> usize {
        self.count(|progress| work.includes(progress))
    }

    fn is_complete(&self) -> bool {
        self.stages
            .iter()
            .flatten()
            .all(|tenant| tenant.progress == Progress::Migrated)
    }

    /// Refuses to go on with a rollout of another application, or of other migrations than this
    /// build has: its first tenants would have tried something the rest don't get.
    fn check(&self, tenancy: &Tenancy) -> Result<()> {
        if self.migrations != framework::migration_names(&tenancy.migrations) {
            return Err(laravel::Error::msg(format!(
                "the rollout `{}` was planned with other tenant migrations than this build has: \
                 run it with the build it was planned with, or start a new rollout under another \
                 name",
                self.name
            )));
        }

        Ok(())
    }
}

fn central(tenancy: &Tenancy) -> Result<String> {
    let url = tenancy.central_url()?;

    tenancy.location_on(Isolation::Database, &central_database(url), url)
}

/// A file lock, let go of when it's dropped, or when the process ends however it ends.
struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        // Said outright, as for a tenant's own lock: a process being spawned may have a copy of
        // the descriptor for a moment.
        let _ = self.0.unlock();
    }
}

/// Takes the lock at `path`, or `None` when it's taken. The file is never removed: whoever had it
/// open would hold a lock that nobody else sees.
fn take(path: &Path) -> Result<Option<Held>> {
    let mut options = File::options();
    options.create(true).append(true);
    private(&mut options);
    let file = options.open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Held(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        // As on a filesystem without locks: with none, nothing keeps two runs apart.
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Makes a new file its owner's alone.
fn private(options: &mut std::fs::OpenOptions) {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    #[cfg(not(unix))]
    let _ = options;
}

/// A rollout by name, and where its files are. Two locks go with it: one held for as long as a
/// process runs the rollout, and one held only while its file is read and written, which is how a
/// rollout is paused while it runs.
pub(super) struct Rollout {
    name: String,
    central: String,
    directory: PathBuf,
}

impl Rollout {
    fn named(tenancy: &Tenancy, name: &str) -> Result<Self> {
        // Elsewhere a directory can't be synced, so a rename that a crash undoes would bring back
        // a file that says a started tenant wasn't.
        if !cfg!(unix) {
            return Err(laravel::Error::msg(
                "`--rollout` needs Unix, where a file can be replaced so that a crash keeps the \
                 new one",
            ));
        }
        let Some(directory) = &tenancy.migration_locks else {
            return Err(laravel::Error::msg(
                "`--rollout` needs `coordinate_migrations` on your `TenancyServiceProvider`: the \
                 rollout is kept in its directory, and its locks keep other processes off each \
                 tenant's database",
            ));
        };

        Ok(Self {
            name: name.to_owned(),
            directory: directory.join("rollouts"),
            central: central(tenancy)?,
        })
    }

    fn file(&self, extension: &str) -> PathBuf {
        self.directory.join(format!("{}.{extension}", self.name))
    }

    /// Takes the lock on the rollout's file, waiting for another command to finish with it.
    async fn lock(&self) -> Result<Held> {
        let started = Instant::now();
        loop {
            if let Some(held) = take(&self.file("lock"))? {
                return Ok(held);
            }
            if started.elapsed() > PATIENCE {
                return Err(laravel::Error::msg(format!(
                    "another command is holding the rollout `{}`, retry later",
                    self.name
                )));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Takes the lock a process holds while it runs the rollout. Only with [`lock`](Self::lock)
    /// held, so `--status` looking at it never makes a run believe it's taken.
    fn running(&self) -> Result<Option<Held>> {
        take(&self.file("running.lock"))
    }

    fn claim(&self) -> Result<Held> {
        self.running()?.ok_or_else(|| {
            laravel::Error::msg(format!(
                "the rollout `{}` is being run by another process",
                self.name
            ))
        })
    }

    /// As [`lock`](Self::lock), for a rollout that must be there already.
    async fn lock_existing(&self) -> Result<Held> {
        // Looked for first, so a mistyped name leaves no files behind.
        if !self.file("json").try_exists()? {
            return Err(laravel::abort_with(
                404,
                format!("there's no rollout `{}`", self.name),
            ));
        }

        self.lock().await
    }

    /// Reads the rollout, with its lock held. One that can't be read whole is an error, never an
    /// empty rollout.
    fn read(&self) -> Result<State> {
        let text = match std::fs::read(self.file("json")) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(laravel::Error::msg(format!(
                    "the file of the rollout `{}` is gone",
                    self.name
                )));
            }
            Err(error) => return Err(error.into()),
        };
        let state = serde_json::from_slice::<State>(&text)
            .ok()
            .filter(|state| state.format == FORMAT && state.name == self.name)
            .ok_or_else(|| {
                laravel::Error::msg(format!(
                    "the file of the rollout `{}` is damaged, or another version of the package \
                     wrote it: check your tenants with `tenants:check --require-migrated`, then \
                     start a new rollout under another name",
                    self.name
                ))
            })?;
        // Status and pause must respect the same boundary as resume, even if two applications
        // accidentally share a lock directory.
        if state.central != self.central {
            return Err(laravel::Error::msg(format!(
                "the rollout `{}` was planned with another central database",
                self.name
            )));
        }
        Ok(state)
    }

    /// Replaces the rollout's file, with its lock held. When this returns, a crash or a power cut
    /// keeps what was written.
    fn write(&self, state: &State) -> Result<()> {
        let new = self.file("json.new");
        let mut options = File::options();
        options.create(true).write(true).truncate(true);
        private(&mut options);
        let mut file = options.open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(state)?)?;
        file.sync_all()?;
        std::fs::rename(&new, self.file("json"))?;
        File::open(&self.directory)?.sync_all()?;

        Ok(())
    }

    /// Makes the directory rollouts are kept in.
    fn prepare(&self) -> Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        match builder.create(&self.directory) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error.into()),
            _ => {}
        }
        if let Some(parent) = self.directory.parent() {
            File::open(parent)?.sync_all()?;
        }

        Ok(())
    }

    /// Plans the rollout, and migrates its tenants.
    pub(super) async fn start(
        self,
        tenancy: &Tenancy,
        stages: Vec<Vec<Entry>>,
        canaries: usize,
        concurrency: usize,
        console: &mut Console,
    ) -> Result<u8> {
        if stages.is_empty() {
            console.info("There are no tenants to migrate.");
            return Ok(0);
        }
        let stages = stages
            .iter()
            .map(|stage| {
                stage
                    .iter()
                    .map(|tenant| {
                        Ok(Planned {
                            key: tenant.key.clone(),
                            id: tenant.id.clone(),
                            location: tenancy.location(tenant)?,
                            progress: Progress::Waiting,
                        })
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .collect::<Result<Vec<_>>>()?;
        let state = State {
            format: FORMAT,
            name: self.name.clone(),
            central: self.central.clone(),
            migrations: framework::migration_names(&tenancy.migrations),
            paused: false,
            canaries,
            stages,
        };
        self.prepare()?;
        let running = {
            let _lock = self.lock().await?;
            if self.file("json").try_exists()? {
                return Err(laravel::Error::msg(format!(
                    "there's a rollout `{}` already: look at it with `--status`, carry on with it \
                     with `--resume`, or give this one another name",
                    self.name
                )));
            }
            let running = self.claim()?;
            self.write(&state)?;
            running
        };

        self.run(tenancy, running, state, Work::Waiting, concurrency, console)
            .await
    }

    /// Carries on with the rollout, or tries its failed tenants again.
    pub(super) async fn carry_on(
        self,
        tenancy: &Tenancy,
        work: Work,
        concurrency: usize,
        console: &mut Console,
    ) -> Result<u8> {
        let (running, state) = {
            let _lock = self.lock_existing().await?;
            let mut state = self.read()?;
            state.check(tenancy)?;
            let running = self.claim()?;
            let failed = state.unfinished(Work::Failed);
            if work == Work::Waiting && failed > 0 {
                return Err(laravel::Error::msg(format!(
                    "the rollout `{}` has {failed} failed or interrupted tenant(s), which \
                     `--status` names: once you've fixed them, migrate them with \
                     `--retry-failed`, then resume",
                    self.name
                )));
            }
            if state.unfinished(work) == 0 {
                console.info(match work {
                    Work::Waiting => "The rollout is complete.",
                    Work::Failed => "The rollout has no failed tenants to migrate again.",
                });
                return Ok(0);
            }
            state.paused = false;
            self.write(&state)?;
            (running, state)
        };

        self.run(tenancy, running, state, work, concurrency, console)
            .await
    }

    async fn run(
        &self,
        tenancy: &Tenancy,
        running: Held,
        planned: State,
        work: Work,
        concurrency: usize,
        console: &mut Console,
    ) -> Result<u8> {
        let (mut failed, mut paused) = (false, false);
        for (index, stage) in planned.stages.iter().enumerate() {
            let chosen: Vec<(usize, &str)> = stage
                .iter()
                .enumerate()
                .filter(|(_, tenant)| work.includes(tenant.progress))
                .map(|(position, tenant)| (position, tenant.key.as_str()))
                .collect();
            // An error here is one tenant's outcome too. `task::map` drops the work under way when
            // it's given an error, and a tenant's migration mustn't be dropped halfway because
            // another's couldn't be recorded.
            let done = task::map(chosen, concurrency.max(1), async |(position, key)| {
                let outcome = Box::pin(self.one(
                    tenancy,
                    (index, position),
                    &stage[position],
                    index < planned.canaries,
                ))
                .await;

                Ok::<_, laravel::Error>((key, outcome))
            })
            .await?;
            for (key, outcome) in done {
                match outcome {
                    Ok(Outcome::Migrated(ran)) => {
                        console.success(format!("{key}: {}", migrated(ran)));
                    }
                    Ok(Outcome::Skipped) => console.success(format!("{key}: {NOT_READY}")),
                    Ok(Outcome::Failed(reason)) => {
                        failed = true;
                        console.error(format!("{key}: {reason}."));
                    }
                    Ok(Outcome::Paused) => paused = true,
                    Err(error) => {
                        failed = true;
                        laravel::report(error);
                        console.error(format!(
                            "{key}: its progress couldn't be read or saved. The error is in your \
                             application's logs."
                        ));
                    }
                }
            }
            if failed || paused {
                break;
            }
        }

        let state = {
            let _lock = self.lock_existing().await?;
            self.read()?
        };
        // Snapshot this run while it still owns the journal. Release both locks before calling
        // application code, even when a listener wants to check the status of this same rollout.
        drop(running);
        crate::events::rollout_stopped(crate::events::MigrationRolloutStopped {
            rollout: self.name.clone(),
            paused,
            migrated: state.count(|progress| progress == Progress::Migrated),
            waiting: state.count(|progress| progress == Progress::Waiting),
            skipped: state.count(|progress| progress == Progress::Skipped),
            failed: state.count(|progress| matches!(progress, Progress::Failed(_))),
            interrupted: state.count(|progress| progress == Progress::Started),
        })
        .await;
        // A failed or interrupted tenant is also missing a recorded success.
        let left = state.count(|progress| progress != Progress::Migrated);
        if failed {
            console.warn(format!(
                "The rollout stopped with {left} tenant(s) without a recorded success. See `--status`."
            ));
        } else if paused {
            let next = if state.unfinished(Work::Failed) > 0 {
                "--retry-failed"
            } else {
                "--resume"
            };
            console.warn(format!(
                "The rollout is paused, with {left} tenant(s) not migrated. Carry on with `{next}`."
            ));
        } else if left > 0 {
            console.info(format!(
                "{left} tenant(s) haven't been migrated. Carry on with `--resume` once they are ready."
            ));
        } else {
            console.info(
                "The rollout is complete. Check for tenants added or skipped since it was planned \
                 with `tenants:check --require-migrated`.",
            );
        }

        Ok(u8::from(failed || paused))
    }

    /// Migrates one tenant, with its progress saved before and after.
    async fn one(
        &self,
        tenancy: &Tenancy,
        (stage, position): (usize, usize),
        selected: &Planned,
        canary: bool,
    ) -> Result<Outcome> {
        let tenant = {
            let _lock = self.lock().await?;
            let mut state = self.read()?;
            if state.paused {
                return Ok(Outcome::Paused);
            }
            let tenant = state.tenant(stage, position, selected, selected.progress)?;
            tenant.progress = Progress::Started;
            let tenant = tenant.clone();
            self.write(&state)?;
            tenant
        };
        let outcome = attempt(tenancy, &tenant, canary).await;
        let _lock = self.lock().await?;
        let mut state = self.read()?;
        state
            .tenant(stage, position, selected, Progress::Started)?
            .progress = match outcome {
            Outcome::Migrated(_) => Progress::Migrated,
            Outcome::Skipped => Progress::Skipped,
            Outcome::Failed(reason) => Progress::Failed(reason),
            Outcome::Paused => Progress::Waiting,
        };
        self.write(&state)?;

        Ok(outcome)
    }

    pub(super) async fn pause(self, console: &mut Console) -> Result<u8> {
        let _lock = self.lock_existing().await?;
        let mut state = self.read()?;
        if state.is_complete() {
            console.info("The rollout is complete, so there's nothing to pause.");
            return Ok(0);
        }
        state.paused = true;
        self.write(&state)?;
        if self.running()?.is_none() {
            console.info("The rollout is pausing: the tenants being migrated now will finish.");
        } else {
            console.info("The rollout is paused.");
        }

        Ok(0)
    }

    pub(super) async fn status(self, tenancy: &Tenancy, console: &mut Console) -> Result<u8> {
        let (state, running) = {
            let _lock = self.lock_existing().await?;
            (self.read()?, self.running()?.is_none())
        };
        let failed = state.unfinished(Work::Failed);
        console.line(format!(
            "Rollout {}: {}",
            state.name,
            match (running, state.paused) {
                (true, true) => "pausing",
                (true, false) => "running",
                (false, _) if state.is_complete() => "complete",
                (false, _) if failed > 0 => "stopped",
                (false, true) => "paused",
                (false, false) if state.count(|p| p == Progress::Waiting) == 0 => {
                    "waiting for skipped tenants"
                }
                (false, false) => "not running",
            }
        ));
        for (index, stage) in state.stages.iter().enumerate() {
            let first = if index < state.canaries {
                " (first)"
            } else {
                ""
            };
            let migrated = stage
                .iter()
                .filter(|tenant| tenant.progress == Progress::Migrated)
                .count();
            console.line(format!(
                "Stage {}{first}: {migrated} of {} migrated",
                index + 1,
                stage.len()
            ));
            for tenant in stage {
                let key = &tenant.key;
                match tenant.progress {
                    Progress::Started if running => {
                        console.line(format!("  {key}: being migrated"));
                    }
                    Progress::Started => console.line(format!(
                        "  {key}: interrupted. Check its database for a statement still running, \
                         or a change left half made"
                    )),
                    Progress::Failed(reason) => {
                        console.line(format!("  {key}: failed: {reason}"));
                    }
                    Progress::Skipped => console.line(format!("  {key}: {NOT_READY}")),
                    Progress::Waiting | Progress::Migrated => {}
                }
            }
        }
        if let Err(error) = state.check(tenancy) {
            console.warn(format!("{error}."));
        }

        Ok(0)
    }
}

impl State {
    fn tenant(
        &mut self,
        stage: usize,
        position: usize,
        selected: &Planned,
        expected: Progress,
    ) -> Result<&mut Planned> {
        self.stages
            .get_mut(stage)
            .and_then(|stage| stage.get_mut(position))
            .filter(|record| {
                record.key == selected.key
                    && record.id == selected.id
                    && record.location == selected.location
                    && record.progress == expected
            })
            .ok_or_else(|| laravel::Error::msg("the rollout's file changed while it ran"))
    }
}

enum Outcome {
    Migrated(usize),
    Skipped,
    Failed(Reason),
    /// It wasn't started.
    Paused,
}

/// Migrates the tenant the rollout planned, once it's known to be that tenant still, with its
/// data where it was.
async fn attempt(tenancy: &Tenancy, planned: &Planned, canary: bool) -> Outcome {
    let attempt = async {
        // By its primary key, from the writer. The build reads it once more, with the lock on its
        // database held, and refuses a tenant that changed after this.
        let current = (tenancy.catalog.fresh_by_id)(planned.id.clone())
            .await?
            .filter(|current| {
                scope::same_id(&planned.id, &current.id, current.ulid) && current.key == planned.key
            });
        let Some(current) = current else {
            return Ok(Outcome::Failed(Reason::Changed));
        };
        if tenancy.location(&current)? != planned.location {
            return Ok(Outcome::Failed(Reason::Changed));
        }
        if !crate::provisioning::is_ready(tenancy, &current).await? {
            return Ok(if canary {
                Outcome::Failed(Reason::NotReady)
            } else {
                Outcome::Skipped
            });
        }

        tenancy.build(&current).await.map(Outcome::Migrated)
    };

    match attempt.await {
        Ok(outcome) => outcome,
        Err(error) if error.downcast_ref::<MigrationBusy>().is_some() => {
            Outcome::Failed(Reason::Busy)
        }
        Err(error) => {
            laravel::report(error);
            Outcome::Failed(Reason::Error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selecting_a_saved_tenant_matches_the_lean_model() {
        let cases = include_str!("../../proofs/rollouts.txt");
        let states = [
            ("waiting", Progress::Waiting),
            ("started", Progress::Started),
            ("migrated", Progress::Migrated),
            ("skipped", Progress::Skipped),
            ("failed", Progress::Failed(Reason::Busy)),
        ];
        assert_eq!(cases.lines().count(), states.len());
        for ((name, progress), line) in states.into_iter().zip(cases.lines()) {
            let selected = Planned {
                key: "acme".into(),
                id: "7".into(),
                location: "east".into(),
                progress,
            };
            let mut journal = State {
                format: FORMAT,
                name: "example".into(),
                central: "central".into(),
                migrations: vec![],
                paused: false,
                canaries: 0,
                stages: vec![vec![
                    selected.clone(),
                    Planned {
                        key: "new".into(),
                        ..selected.clone()
                    },
                    Planned {
                        id: "8".into(),
                        ..selected.clone()
                    },
                    Planned {
                        location: "west".into(),
                        ..selected.clone()
                    },
                    Planned {
                        progress: Progress::Failed(Reason::Error),
                        ..selected.clone()
                    },
                ]],
            };
            let mut decisions = |work: Work| -> String {
                (0..5)
                    .map(|slot| {
                        if work.includes(progress)
                            && journal.tenant(0, slot, &selected, progress).is_ok()
                        {
                            '1'
                        } else {
                            '0'
                        }
                    })
                    .collect()
            };
            let resume = decisions(Work::Waiting);
            let retry = decisions(Work::Failed);
            assert_eq!(line, format!("{name} {resume} {retry}"));
        }
    }
}
