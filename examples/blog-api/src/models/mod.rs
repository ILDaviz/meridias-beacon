//! Eloquent-style `laravel::model` definitions registered with `#[meridias_beacon::model]`.

pub mod comment;
pub mod post;
pub mod tag;
pub mod user;

pub use comment::Comment;
pub use post::Post;
pub use tag::Tag;
pub use user::User;
