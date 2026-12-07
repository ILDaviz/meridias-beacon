//! Blog author/reader model (`users` table).

use laravel::model::{HasMany, model};

use super::{Comment, Post};

/// Blog author/reader user model stored in the `users` table.
#[meridias_beacon::model]
#[model(table = "users")]
pub struct User {
    /// Primary key.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Email address.
    pub email: String,
    /// Authorization role (`"admin"`, `"editor"`, or `"reader"`).
    pub role: String,
    /// Bearer token checked by the `"bearer"` authentication guard.
    pub api_token: String,

    /// Posts authored by this user.
    #[has_many(foreign_key = "author_id", local_key = "id")]
    pub posts: HasMany<Post>,

    /// Comments authored by this user.
    #[has_many(foreign_key = "author_id", local_key = "id")]
    pub comments: HasMany<Comment>,
}
