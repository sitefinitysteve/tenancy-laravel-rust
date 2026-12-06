use laravel::inertia;
use laravel::prelude::*;
use laravel::storage::{self, FileResponse};
use serde_json::json;

use crate::jobs::ExportProjects;

/// Queues an export of the tenant's projects. It runs as this tenant on a worker.
pub async fn store() -> laravel::Result<Redirect> {
    ExportProjects.dispatch().await?;

    inertia::flash(
        "toast",
        json!({ "type": "success", "message": "Export queued. Refresh in a moment to download it." }),
    )?;

    Ok(Redirect::back())
}

/// Downloads the tenant's latest export. The file is private: only this route, behind the tenant's
/// membership check, hands it out, and it only ever reads the tenant's own folder.
pub async fn show() -> laravel::Result<FileResponse> {
    Ok(storage::download(&ExportProjects::path())?.name("projects.csv"))
}
