use laravel::queue::{Queueable, job};
use laravel::storage;
use tenancy::queue::TenantAware;

use crate::models::Project;

/// Writes the tenant's projects to a CSV file in the tenant's folder of the storage disk.
///
/// A worker starts every job on the central database. `TenantAware` moves this one onto the
/// database of the tenant that dispatched it, so it reads that tenant's projects and nobody else's.
#[derive(Queueable)]
pub struct ExportProjects;

#[job]
impl ExportProjects {
    fn middleware(&self) -> TenantAware {
        TenantAware
    }

    async fn handle(self) -> laravel::Result<()> {
        let projects = Project::query()
            .with(Project::member)
            .order_by(Project::id)
            .get()
            .await?;

        let mut csv = String::from("id,name,added_by\n");
        for project in projects {
            let added_by = project
                .member
                .as_ref()
                .map(|member| member.name.as_str())
                .unwrap_or_default();
            csv.push_str(&format!(
                "{},{},{}\n",
                project.id,
                field(&project.name),
                field(added_by)
            ));
        }

        storage::put(&Self::path(), csv).await
    }
}

impl ExportProjects {
    /// Where the current tenant's export is kept, in the tenant's own folder of the disk.
    pub fn path() -> String {
        tenancy::storage::path("exports/projects.csv")
    }
}

fn field(value: &str) -> String {
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}
