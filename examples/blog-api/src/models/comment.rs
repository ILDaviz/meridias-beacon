//! Blog comment model (`comments` table).

use laravel::model::{BelongsTo, model};

use super::{Post, User};

/// Blog comment model stored in the `comments` table.
#[meridias_beacon::model]
#[model(table = "comments")]
pub struct Comment {
    /// Primary key.
    pub id: i64,
    /// Parent post ID.
    pub post_id: i64,
    /// Comment author ID.
    pub author_id: i64,
    /// Comment text.
    pub body: String,

    /// Parent post relationship.
    #[belongs_to(foreign_key = "post_id", owner_key = "id")]
    pub post: BelongsTo<Post>,

    /// Comment author relationship.
    #[belongs_to(foreign_key = "author_id", owner_key = "id")]
    pub author: BelongsTo<User>,
}
