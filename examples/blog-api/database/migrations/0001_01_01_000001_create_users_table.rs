use laravel::db::AnyTransaction;

/// Creates the `users` table.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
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
