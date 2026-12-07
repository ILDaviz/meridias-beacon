//! Blog post model (`posts` table) and GraphQL query scopes.

use laravel::db::{Builder, col};
use laravel::model::{BelongsTo, BelongsToMany, HasMany, model};
use meridias_beacon::scopes;

use super::{Comment, Tag, User};

/// Blog post model stored in the `posts` table.
#[meridias_beacon::model]
#[model(table = "posts")]
pub struct Post {
    /// Primary key.
    pub id: i64,
    /// Optional foreign key referencing `users.id`.
    pub author_id: Option<i64>,
    /// Post title.
    pub title: String,
    /// Post markdown/text body.
    pub body: String,
    /// Whether the post is publicly visible.
    pub published: bool,
    /// Total view counter.
    pub views: i64,
    /// Internal editorial note restricted by `PostPolicy::view_internal_note`.
    pub internal_note: Option<String>,

    /// Author relationship.
    #[belongs_to(foreign_key = "author_id", owner_key = "id")]
    pub author: BelongsTo<Option<User>>,

    /// Comments attached to this post.
    #[has_many(foreign_key = "post_id", local_key = "id")]
    pub comments: HasMany<Comment>,

    /// Tags attached to this post via the `post_tag` pivot table.
    #[belongs_to_many(
        table = "post_tag",
        foreign_join_key = "post_id",
        related_join_key = "tag_id"
    )]
    #[meridias_beacon(relation(pivot_columns = ["featured"]))]
    pub tags: BelongsToMany<Tag>,
}

#[scopes]
impl Post {
    /// Filters public listings to published posts (`published = true`).
    #[scope(name = "published")]
    pub fn published_only(query: Builder<Post>) -> Builder<Post> {
        query.filter(col("published").eq(true))
    }
}
