//! Your own commands, run once for each tenant by `tenants:run`.

use std::future::Future;
use std::pin::Pin;

use laravel::console::{Command, Console, clap};

type Run = for<'a> fn(
    Vec<String>,
    &'a mut Console,
) -> Pin<Box<dyn Future<Output = laravel::Result<u8>> + Send + 'a>>;

/// A command of the application's that `tenants:run` may run as each tenant, from
/// [`tenant_command`](crate::TenancyServiceProvider::tenant_command).
#[derive(Clone)]
pub(crate) struct TenantCommand {
    pub name: String,
    /// Parses the arguments, the command's name first, and runs the command with them.
    pub run: Run,
    /// Checks that the arguments, the command's name first, are ones the command takes.
    pub check: fn(&[String]) -> laravel::Result<()>,
    /// Whether the command runs until something stops it, as a server or a worker does, or runs
    /// the application's ticks. Neither can be run once for each tenant.
    pub long_running: bool,
}

impl TenantCommand {
    pub(crate) fn of<C: Command>() -> Self {
        Self {
            name: <C as clap::CommandFactory>::command().get_name().to_owned(),
            run: run::<C>,
            check: |args| parse::<C>(args).map(drop),
            long_running: C::LONG_RUNNING || C::TICKS,
        }
    }
}

fn parse<C: Command>(args: &[String]) -> laravel::Result<C> {
    C::try_parse_from(args).map_err(|error| laravel::Error::msg(error.to_string()))
}

fn run<'a, C: Command>(
    args: Vec<String>,
    console: &'a mut Console,
) -> Pin<Box<dyn Future<Output = laravel::Result<u8>> + Send + 'a>> {
    // A command's `handle` takes it by value, so it's parsed again for each tenant.
    Box::pin(async move {
        let command = parse::<C>(&args)?;
        // Laravel takes an `isolated` command's lock around `handle` when it runs the command
        // itself. Run here, the lock is taken the same way, with the tenant in its name, so one
        // tenant's run doesn't stop another's.
        let Some(isolation) = C::ISOLATION.filter(|isolation| isolation.by_default) else {
            return command.handle(console).await;
        };
        let name = <C as clap::CommandFactory>::command().get_name().to_owned();
        let mut key = format!("framework/command:{}:{name}", name.len());
        if let Some(id) = command.isolatable_id() {
            key.push(':');
            key.push_str(&id);
        }
        let lock = laravel::cache::lock(
            &crate::cache::key(&key),
            command.isolation_lock_expires_at(),
        )?;
        if let Some(code) = lock.get(|| command.handle(console)).await? {
            return Ok(code);
        }
        console.line(format!("The [{name}] command is already running."));

        Ok(isolation.exit_code)
    })
}
