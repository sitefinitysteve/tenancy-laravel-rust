use laravel::prelude::*;

use crate::models::Project;

pub async fn index() -> laravel::Result<Json<Vec<Project>>> {
    Ok(Json(Project::query().get().await?))
}
