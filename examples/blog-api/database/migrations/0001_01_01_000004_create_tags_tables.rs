use laravel::db::AnyTransaction;

/// Creates the `tags` and `post_tag` pivot tables.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tags", |table| {
            table.id();
            table.string("name");
            table.string("slug");
        })
        .await?;

    tx.schema()
        .create("post_tag", |table| {
            table.integer("post_id");
            table.integer("tag_id");
            table.boolean("featured").nullable();
        })
        .await
}
