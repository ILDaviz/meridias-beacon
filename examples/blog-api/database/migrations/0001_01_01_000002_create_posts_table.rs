use laravel::db::Transaction;

/// Creates the `posts` table.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("posts", |table| {
            table.id();
            table.integer("author_id").nullable();
            table.string("title");
            table.text("body");
            table.boolean("published");
            table.integer("views").default(0);
            table.text("internal_note").nullable();
        })
        .await
}
