//! Authorization policy governing [`Post`] queries, mutations, and private fields.

use laravel::auth::{Access, policy as laravel_policy};

use crate::models::{Post, User};

/// Authorization policy governing [`Post`] queries, mutations, and private fields.
#[derive(Debug, Default)]
pub struct PostPolicy;

#[meridias_beacon::policy(name = "PostPolicy", model = "Post")]
#[laravel_policy]
impl PostPolicy {
    /// Admins bypass all post policy checks.
    pub fn before(user: &User) -> Option<bool> {
        (user.role == "admin").then_some(true)
    }

    /// Published posts are public; drafts are visible only to their author.
    pub fn view(user: Option<&User>, post: &Post) -> Access {
        if post.published {
            return Access::allow();
        }
        if let Some(u) = user
            && post.author_id == Some(u.id)
        {
            return Access::allow();
        }
        Access::deny("Only the author or an admin may view an unpublished draft.")
    }

    /// Editors and admins may create posts.
    pub fn create(user: &User) -> Access {
        if user.role == "editor" {
            Access::allow()
        } else {
            Access::deny("Only editors or admins may create posts.")
        }
    }

    /// Authors may update their own posts.
    pub fn update(user: &User, post: &Post) -> Access {
        if post.author_id == Some(user.id) {
            Access::allow()
        } else {
            Access::deny("You do not own this post.")
        }
    }

    /// Authors may delete their own posts.
    pub fn delete(user: &User, post: &Post) -> Access {
        if post.author_id == Some(user.id) {
            Access::allow()
        } else {
            Access::deny("You do not own this post.")
        }
    }

    /// Only the post author (or admin via `before`) can read `Post.internal_note`.
    pub fn view_internal_note(user: &User, post: &Post) -> Access {
        if post.author_id == Some(user.id) {
            Access::allow()
        } else {
            Access::deny("Only the author can read internal editorial notes.")
        }
    }
}
