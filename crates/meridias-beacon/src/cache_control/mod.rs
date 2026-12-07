//! HTTP `Cache-Control` header calculation (`CacheControl`, `@cacheControl`, `CacheControlScope`).

pub mod collector;
pub mod directives;

pub use collector::CacheControl;
pub use directives::{CACHE_CONTROL_DIRECTIVE_SDL, CacheControlDirective, CacheControlScope};
