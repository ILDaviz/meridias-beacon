use laravel::db::Transaction;

/// Creates the `users` table.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email");
            table.string("role");
            table.string("api_token");
        })
        .await
}
