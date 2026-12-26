use laravel::db::{self, Transaction, values};

pub async fn migrate(_: &mut Transaction<'_>) -> laravel::Result<()> {
    db::table("settings").insert(values! { name: "increment", value: "1" }).await?;
    if let Some(directory) = std::env::var_os("TENANCY_COUNTER_BARRIER") {
        let directory = std::path::PathBuf::from(directory);
        std::fs::write(directory.join("entered"), "")?;
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while !directory.join("release").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await?;
    }
    Ok(())
}
