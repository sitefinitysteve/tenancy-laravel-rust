use laravel::inertia;
use laravel::model::create;
use laravel::prelude::*;
use serde_json::json;

use crate::models::Project;

#[laravel::input(fills = Project)]
#[validate(authenticated)]
pub struct NewProject {
    #[validate(required, max_length(255))]
    pub name: String,
}

pub async fn index() -> laravel::Result<Json<Vec<Project>>> {
    Ok(Json(Project::query().get().await?))
}

pub async fn store(Valid(input): Valid<NewProject>) -> laravel::Result<Redirect> {
    let project = create!(Project { ..input }).await?;

    inertia::flash(
        "toast",
        json!({ "type": "success", "message": format!("Added {}.", project.name) }),
    )?;

    Ok(Redirect::back())
}

/// Deletes a project of the request's tenant. The ID is looked up in that tenant's database only,
/// so `/globex/projects/1` can never reach Acme's project `1`.
pub async fn destroy(Params((_, id)): Params<(String, i64)>) -> laravel::Result<Redirect> {
    let project = Project::find_or_fail(id).await?;
    let message = format!("Deleted {}.", project.name);
    project.delete().await?;

    inertia::flash("toast", json!({ "type": "success", "message": message }))?;

    Ok(Redirect::back())
}
