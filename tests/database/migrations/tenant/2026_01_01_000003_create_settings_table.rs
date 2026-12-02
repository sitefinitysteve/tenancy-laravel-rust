use laravel::db::{self, AnyTransaction, values};

/// A migration that writes a row as well as making a table, the way one that fills in defaults
/// does. The row is written through the default connection, as a model would write it.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("settings", |table| {
            table.id();
            table.string("name");
            table.string("value");
        })
        .await?;

    db::table("settings")
        .insert(values! { name: "theme", value: "light" })
        .await
        .map(drop)
}
