use laravel::db::{Driver, Transaction};

mod framework {
    laravel::ai::tables!();
}

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if !matches!(tx.driver(), Driver::MySql | Driver::MariaDb) {
        return framework::migrate(tx).await;
    }

    // Laravel Rust 0.5.0 generates two index names longer than MySQL's 64 characters.
    // Keep the same columns and indexes, with shorter names.
    tx.schema()
        .create("agent_conversations", |table| {
            table.string("id").length(36).primary();
            table.string("participant_type");
            table.string("participant_id");
            table.string("title");
            table.long_text("meta").nullable();
            table.timestamp("created_at");
            table.timestamp("updated_at");
            table
                .index(["participant_type", "participant_id", "updated_at"])
                .name("conversations_by_participant");
            table.index("updated_at");
        })
        .await?;
    tx.schema()
        .create("agent_conversation_messages", |table| {
            table.id();
            table.string("conversation_id").length(36);
            table.string("agent");
            table.string("role").length(32);
            table.string("status").length(32);
            table.long_text("content");
            table.long_text("payload");
            table.long_text("usage").nullable();
            table.long_text("meta").nullable();
            table.timestamp("created_at");
            table.index(["conversation_id", "id"]);
            table
                .index(["conversation_id", "status", "created_at"])
                .name("messages_by_conversation_status");
        })
        .await
}
