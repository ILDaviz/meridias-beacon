use laravel::db::AnyTransaction;

/// Creates the `comments` table.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("comments", |table| {
            table.id();
            table.integer("post_id");
            table.integer("author_id");
            table.text("body");
        })
        .await
}
