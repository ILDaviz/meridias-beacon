//! Axum / Laravel HTTP GraphQL endpoint, controller, middleware, and route registration.

pub mod controller;
pub mod middleware;

use laravel::container::Registrar;

use crate::config::MeridiasBeaconConfig;
use crate::provider::MeridiasBeaconRegistry;

pub use controller::{
    GraphQLController, GraphQLGetQuery, GraphQLRequest, GraphQLRequestPayload, GraphQLService,
    graphql_handler,
};
pub use middleware::{
    AcceptJson, AttemptAuthentication, AttemptedAuth, EnsureXHR, GraphQLQueryLog,
    LogGraphQLQueries, LoggedGraphQLQuery,
};

use middleware::apply_configured_middleware;

/// Registers [`GraphQLService`] and mounts the `POST` and `GET` GraphQL routes on `app`.
///
/// Uses `app.routing().routes(...)` so the configured URI (e.g. `"/graphql"`) is mounted
/// verbatim without `/api` prefixing or CSRF session middleware, while applying all
/// middleware configured in [`MeridiasBeaconConfig::route`].
pub fn register_graphql_endpoint(app: &mut Registrar, registry: &MeridiasBeaconRegistry) {
    let config = app.config().section::<MeridiasBeaconConfig>().clone();
    let service = GraphQLService::from_config_and_registry(&config, registry);
    let query_log = GraphQLQueryLog::new();
    #[cfg(feature = "subscriptions")]
    crate::subscriptions::SubscriptionRouter::register(
        app,
        service.subscription_service().clone(),
    );
    app.instance(service);
    app.instance(query_log.clone());

    let uri = build_route_uri(&config);
    let domain = config.route.domain.clone();
    let middlewares = config.route.middleware.clone();

    app.routing().routes(move |route| {
        let mount = |router: &mut laravel::routing::Router| {
            let post_route = router.post(&uri, GraphQLController::post);
            apply_configured_middleware(post_route, &middlewares, &query_log);

            let get_route = router.get(&uri, GraphQLController::get);
            apply_configured_middleware(get_route, &middlewares, &query_log);
        };

        if let Some(domain_pattern) = domain.as_deref() {
            route.domain(domain_pattern).group(mount);
        } else {
            mount(route);
        }
    });
}

/// Computes the normalized GraphQL route URI from [`MeridiasBeaconConfig::route`].
#[must_use]
pub fn build_route_uri(config: &MeridiasBeaconConfig) -> String {
    let prefix = config.route.prefix.trim_matches('/');
    let uri = config.route.uri.trim_start_matches('/');
    if prefix.is_empty() {
        format!("/{uri}")
    } else if uri.is_empty() {
        format!("/{prefix}")
    } else {
        format!("/{prefix}/{uri}")
    }
}
