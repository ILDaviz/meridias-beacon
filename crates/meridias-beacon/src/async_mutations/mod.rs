//! Asynchronous GraphQL mutations (`@async`, `AsyncMutation`, `AsyncRoot`, `AsyncMutationQueue`).

pub mod directive;
pub mod job;

pub use directive::{ASYNC_DIRECTIVE_SDL, AsyncDirective};
pub use job::{
    AsyncDispatchMode, AsyncMutation, AsyncMutationExecutorFn, AsyncMutationQueue,
    AsyncMutationRecord, AsyncRoot, BoxAsyncMutationFuture,
};
