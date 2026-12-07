//! Blog tag model (`tags` table and `post_tag` pivot).

use laravel::model::{BelongsToMany, model};

use super::Post;

/// Blog tag model stored in the `tags` table.
#[meridias_beacon::model]
#[model(table = "tags")]
pub struct Tag {
    /// Primary key.
    pub id: i64,
    /// Human-readable tag name.
    pub name: String,
    /// URL-friendly slug.
    pub slug: String,

    /// Posts associated with this tag.
    #[belongs_to_many(
        table = "post_tag",
        foreign_join_key = "tag_id",
        related_join_key = "post_id"
    )]
    #[meridias_beacon(relation(pivot_columns = ["featured"]))]
    pub posts: BelongsToMany<Post>,
}
