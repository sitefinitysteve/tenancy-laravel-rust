//! The `tenants:*` console commands.

use laravel::console::{Console, command};
use laravel::container::Inject;
use laravel::task;

use crate::tenancy::Tenancy;
use crate::tenant::Entry;

/// The tenants a command runs for: the ones named with `--tenant`, or all of them.
async fn selected(tenancy: &Tenancy, keys: &[String]) -> laravel::Result<Vec<Entry>> {
    if keys.is_empty() {
        return (tenancy.catalog.all)().await;
    }

    let mut tenants = Vec::new();
    for key in keys {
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
    tenancy: Inject<Tenancy>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let tenants = selected(&tenancy, &tenants).await?;

    // One tenant's failure doesn't stop the others, so each tenant's outcome is collected.
    let outcomes = task::map(tenants, concurrency.max(1), async |tenant| {
        let outcome = async {
            tenancy.create_database(&tenant).await?;
            tenancy.migrate(&tenant, |_| {}).await
        }
        .await;

        Ok::<_, laravel::Error>((tenant.key, outcome))
    })
    .await?;

    let mut failed = false;
    for (tenant, outcome) in outcomes {
        match outcome {
            Ok(0) => console.info(format!("{tenant}: nothing to migrate.")),
            Ok(ran) => console.success(format!("{tenant}: ran {ran} migration(s).")),
            Err(error) => {
                failed = true;
                console.error(format!("{tenant}: {error}"));
            }
        }
    }

    Ok(u8::from(failed))
}
