//! Authorization policies bridging `laravel::auth::Access` and `@can*`.

pub mod post_policy;

pub use post_policy::PostPolicy;
