//! Authentication, guards, authorization policies (`#[policy]` / `laravel::auth::Access`),
//! `@guard`/`@auth`/`@whereAuth`/`@can*` directives, and dedicated auth error handlers.

pub mod directives;
pub mod error_handlers;
pub mod guards;
pub mod policy;

pub use directives::{
    AUTH_DIRECTIVE_SDL, AuthDirective, CAN_DIRECTIVE_SDL, CAN_FIND_DIRECTIVE_SDL,
    CAN_MODEL_DIRECTIVE_SDL, CAN_QUERY_DIRECTIVE_SDL, CAN_RESOLVED_DIRECTIVE_SDL,
    CAN_ROOT_DIRECTIVE_SDL, CanDirective, CanFindDirective, CanModelDirective, CanQueryDirective,
    CanResolvedDirective, CanRootDirective, GUARD_DIRECTIVE_SDL, GuardDirective,
    WHERE_AUTH_DIRECTIVE_SDL, WhereAuthDirective, build_policy_args,
};
pub use error_handlers::{AuthenticationErrorHandler, AuthorizationErrorHandler};
pub use guards::{
    AuthGuard, AuthenticatedUser, BoxGuardFuture, ContextAuthGuard, FnAuthGuard, GuardFn,
    GuardRegistry,
};
pub(crate) use guards::RequestAuthCache;
pub use policy::{
    BoxAccessFuture, BoxQueryAuthFuture, GateCallback, GraphQLPolicy, PolicyContext,
    PolicyRegistry, QueryAuthorization, QueryPolicyCallback, access_to_result, box_policy,
    unbox_policy,
};
