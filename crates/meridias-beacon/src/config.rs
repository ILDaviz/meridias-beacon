//! Typed configuration for `meridias-beacon`, inspired by `config/lighthouse.php`.

use std::path::PathBuf;

use laravel::config::{Env, Section};
use serde::{Deserialize, Serialize};

/// Primary configuration section for `meridias-beacon`.
///
/// Mirrors `config/lighthouse.php` from `nuwave/lighthouse`, supporting `.env`
/// overrides and `Application::configure().with_config(...)` customization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Section)]
pub struct MeridiasBeaconConfig {
    /// HTTP route configuration for the GraphQL endpoint.
    #[env(with = RouteConfig::from_env_override)]
    pub route: RouteConfig,

    /// Path to the root `.graphql` schema file.
    #[env("BEACON_SCHEMA_PATH", default = "graphql/schema.graphql")]
    pub schema_path: PathBuf,

    /// Configuration for caching the parsed and manipulated schema AST.
    #[env(with = SchemaCacheConfig::from_env_override)]
    pub schema_cache: SchemaCacheConfig,

    /// Configuration for caching parsed executable query documents.
    #[env(with = QueryCacheConfig::from_env_override)]
    pub query_cache: QueryCacheConfig,

    /// Default namespaces/module prefixes used for component lookup.
    #[env(with = NamespacesConfig::from_env_override)]
    pub namespaces: NamespacesConfig,

    /// Ordered list of registered GraphQL error handler names.
    #[env(
        "BEACON_ERROR_HANDLERS",
        separator = ",",
        default = default_error_handlers()
    )]
    pub error_handlers: Vec<String>,

    /// Default authentication guard names used by `@guard`.
    #[env(
        "BEACON_GUARDS",
        separator = ",",
        default = vec!["web".to_owned()]
    )]
    pub guards: Vec<String>,

    /// Default pagination limits for `@paginate`.
    #[env(with = PaginationConfig::from_env_override)]
    pub pagination: PaginationConfig,

    /// Configuration for `@orderBy` behavior.
    #[env(with = OrderByConfig::from_env_override)]
    pub order_by: OrderByConfig,

    /// Configuration for `@whereConditions`, `@whereHasConditions`, and `@whereDoesntHaveConditions`.
    #[env(with = WhereConditionsConfig::from_env_override)]
    pub where_conditions: WhereConditionsConfig,

    /// Whether relation fields are batch-loaded by default to prevent N+1 queries.
    #[env("BEACON_BATCHLOAD_RELATIONS", default = true)]
    pub batchload_relations: bool,

    /// Whether mutations automatically run inside a database transaction.
    #[env("BEACON_TRANSACTIONAL_MUTATIONS", default = true)]
    pub transactional_mutations: bool,

    /// Real-time GraphQL subscription configuration.
    #[env(with = SubscriptionsConfig::from_env_override)]
    pub subscriptions: SubscriptionsConfig,

    /// Apollo Federation configuration.
    #[env(with = FederationConfig::from_env_override)]
    pub federation: FederationConfig,

    /// Query execution tracing configuration.
    #[env(with = TracingConfig::from_env_override)]
    pub tracing: TracingConfig,

    /// Query security limits (complexity, depth, introspection).
    #[env(with = SecurityConfig::from_env_override)]
    pub security: SecurityConfig,

    /// Debug flags controlling whether internal error messages and traces are exposed.
    #[env("BEACON_DEBUG", default = 0)]
    pub debug: u8,
}

impl MeridiasBeaconConfig {
    /// Builds a hardened production configuration with debug output redacted (`debug = 0`),
    /// GraphQL introspection disabled, bounded query/batch/pagination/cache limits,
    /// webhook signature verification enabled, on-demand `ftv1` tracing disabled,
    /// and strict HTTP body and multipart upload limits.
    ///
    /// ```
    /// use meridias_beacon::MeridiasBeaconConfig;
    ///
    /// let cfg = MeridiasBeaconConfig::production();
    /// assert_eq!(cfg.debug, 0);
    /// assert!(cfg.security.disable_introspection);
    /// assert!(cfg.subscriptions.verify_webhook_signature);
    /// assert!(!cfg.tracing.allow_ftv1_header);
    /// ```
    #[must_use]
    pub fn production() -> Self {
        Self {
            pagination: PaginationConfig {
                default_count: Some(25),
                max_count: Some(100),
                allow_unlimited: false,
                cursor_mode: crate::pagination::CursorMode::Offset,
            },
            query_cache: QueryCacheConfig {
                enable: true,
                store: None,
                ttl: Some(1800),
                max_documents: 1024,
                max_entries: 4096,
            },
            subscriptions: SubscriptionsConfig {
                verify_webhook_signature: true,
                ..SubscriptionsConfig::default()
            },
            tracing: TracingConfig {
                allow_ftv1_header: false,
                ..TracingConfig::default()
            },
            security: SecurityConfig {
                max_query_complexity: 250,
                max_query_depth: 15,
                disable_introspection: true,
                max_batch_size: 10,
                max_batch_complexity: None,
                max_body_bytes: 1024 * 1024,
                max_upload_file_bytes: 5 * 1024 * 1024,
                max_upload_files: 10,
                max_upload_total_bytes: 10 * 1024 * 1024,
            },
            debug: 0,
            ..Self::default()
        }
    }
}

fn default_error_handlers() -> Vec<String> {
    vec![
        "AuthenticationErrorHandler".to_owned(),
        "AuthorizationErrorHandler".to_owned(),
        "ValidationErrorHandler".to_owned(),
        "ReportingErrorHandler".to_owned(),
    ]
}

/// HTTP route settings for the GraphQL endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteConfig {
    /// Endpoint URI path (defaults to `"/graphql"`).
    pub uri: String,
    /// Named route identifier (defaults to `"graphql"`).
    pub name: String,
    /// Optional route URI prefix.
    pub prefix: String,
    /// Optional domain constraint for the route.
    pub domain: Option<String>,
    /// Middleware names applied to the GraphQL route.
    pub middleware: Vec<String>,
}

impl Default for RouteConfig {
    fn default() -> Self {
        Self {
            uri: "/graphql".to_owned(),
            name: "graphql".to_owned(),
            prefix: String::new(),
            domain: None,
            middleware: vec!["AcceptJson".to_owned()],
        }
    }
}

impl RouteConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(uri) = env
            .get::<String>("BEACON_ROUTE_URI")
            .or_else(|| env.get::<String>("BEACON_ROUTE"))
        {
            cfg.uri = uri;
            changed = true;
        }
        if let Some(name) = env.get::<String>("BEACON_ROUTE_NAME") {
            cfg.name = name;
            changed = true;
        }
        if let Some(prefix) = env.get::<String>("BEACON_ROUTE_PREFIX") {
            cfg.prefix = prefix;
            changed = true;
        }
        if let Some(domain) = env.get::<String>("BEACON_ROUTE_DOMAIN") {
            cfg.domain = Some(domain);
            changed = true;
        }
        if let Some(middleware) = env.get::<String>("BEACON_ROUTE_MIDDLEWARE") {
            cfg.middleware = split_csv(&middleware);
            changed = true;
        }

        changed.then_some(cfg)
    }
}

/// Schema AST cache settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaCacheConfig {
    /// Whether schema caching is enabled.
    pub enable: bool,
    /// Path where the cached expanded schema is stored.
    pub path: PathBuf,
}

impl Default for SchemaCacheConfig {
    fn default() -> Self {
        Self {
            enable: false,
            path: PathBuf::from("bootstrap/cache/beacon-schema.graphql"),
        }
    }
}

impl SchemaCacheConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(enable) = parse_env_override::<bool>(env, "BEACON_SCHEMA_CACHE_ENABLE") {
            cfg.enable = enable;
            changed = true;
        }
        if let Some(path) = env.get::<PathBuf>("BEACON_SCHEMA_CACHE_PATH") {
            cfg.path = path;
            changed = true;
        }

        changed.then_some(cfg)
    }
}

/// Parsed query document cache settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryCacheConfig {
    /// Whether executable query document caching is enabled.
    pub enable: bool,
    /// Optional cache store name (`None` uses the default Laravel cache store).
    pub store: Option<String>,
    /// Cache TTL in seconds (`None` caches indefinitely).
    pub ttl: Option<u64>,
    /// Maximum number of parsed executable documents kept in memory (`0` = unlimited).
    pub max_documents: usize,
    /// Maximum number of fallback field-cache entries kept in memory (`0` = unlimited).
    pub max_entries: usize,
}

impl Default for QueryCacheConfig {
    fn default() -> Self {
        Self {
            enable: true,
            store: None,
            ttl: Some(1800),
            max_documents: 1024,
            max_entries: 4096,
        }
    }
}

impl QueryCacheConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(enable) = parse_env_override::<bool>(env, "BEACON_QUERY_CACHE_ENABLE") {
            cfg.enable = enable;
            changed = true;
        }
        if let Some(store) = env.get::<String>("BEACON_QUERY_CACHE_STORE") {
            cfg.store = Some(store);
            changed = true;
        }
        if let Some(ttl) = parse_env_override::<u64>(env, "BEACON_QUERY_CACHE_TTL") {
            cfg.ttl = Some(ttl);
            changed = true;
        }
        if let Some(max_docs) =
            parse_env_override::<usize>(env, "BEACON_QUERY_CACHE_MAX_DOCUMENTS")
        {
            cfg.max_documents = max_docs;
            changed = true;
        }
        if let Some(max_entries) =
            parse_env_override::<usize>(env, "BEACON_QUERY_CACHE_MAX_ENTRIES")
        {
            cfg.max_entries = max_entries;
            changed = true;
        }

        changed.then_some(cfg)
    }
}

/// Default namespace/module search paths for GraphQL components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespacesConfig {
    /// Model namespaces.
    pub models: Vec<String>,
    /// Root query resolver namespaces.
    pub queries: Vec<String>,
    /// Root mutation resolver namespaces.
    pub mutations: Vec<String>,
    /// Subscription namespaces.
    pub subscriptions: Vec<String>,
    /// Interface type resolver namespaces.
    pub interfaces: Vec<String>,
    /// Union type resolver namespaces.
    pub unions: Vec<String>,
    /// Custom scalar namespaces.
    pub scalars: Vec<String>,
    /// Custom directive namespaces.
    pub directives: Vec<String>,
    /// Custom validator namespaces.
    pub validators: Vec<String>,
}

impl Default for NamespacesConfig {
    fn default() -> Self {
        Self {
            models: vec!["crate::models".to_owned()],
            queries: vec!["crate::graphql::queries".to_owned()],
            mutations: vec!["crate::graphql::mutations".to_owned()],
            subscriptions: vec!["crate::graphql::subscriptions".to_owned()],
            interfaces: vec!["crate::graphql::interfaces".to_owned()],
            unions: vec!["crate::graphql::unions".to_owned()],
            scalars: vec!["crate::graphql::scalars".to_owned()],
            directives: vec!["crate::graphql::directives".to_owned()],
            validators: vec!["crate::graphql::validators".to_owned()],
        }
    }
}

impl NamespacesConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(v) = env.get::<String>("BEACON_NAMESPACES_MODELS") {
            cfg.models = split_csv(&v);
            changed = true;
        }
        if let Some(v) = env.get::<String>("BEACON_NAMESPACES_QUERIES") {
            cfg.queries = split_csv(&v);
            changed = true;
        }
        if let Some(v) = env.get::<String>("BEACON_NAMESPACES_MUTATIONS") {
            cfg.mutations = split_csv(&v);
            changed = true;
        }

        changed.then_some(cfg)
    }
}

/// Pagination defaults for `@paginate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaginationConfig {
    /// Default page size when the client omits `first`.
    pub default_count: Option<u64>,
    /// Maximum allowed page size (`None` means unlimited).
    pub max_count: Option<u64>,
    /// Allow clients to fetch all items at once by passing `first: null`.
    /// Requires `max_count` to be `None` unless fields explicitly set `maxCount: null`.
    #[serde(default)]
    pub allow_unlimited: bool,
    /// Default Relay connection cursor mode (`Offset` default, `Keyset` opt-in).
    #[serde(default)]
    pub cursor_mode: crate::pagination::CursorMode,
}

impl Default for PaginationConfig {
    fn default() -> Self {
        Self {
            default_count: None,
            max_count: Some(100),
            allow_unlimited: false,
            cursor_mode: crate::pagination::CursorMode::Offset,
        }
    }
}

impl PaginationConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(v) = parse_env_override::<u64>(env, "BEACON_PAGINATION_DEFAULT_COUNT") {
            cfg.default_count = Some(v);
            changed = true;
        }
        if let Some(v) = parse_env_override::<u64>(env, "BEACON_PAGINATION_MAX_COUNT") {
            cfg.max_count = Some(v);
            changed = true;
        }
        if let Some(v) = parse_env_override::<bool>(env, "BEACON_PAGINATION_ALLOW_UNLIMITED") {
            cfg.allow_unlimited = v;
            changed = true;
        }
        if let Some(raw) = env.get::<String>("BEACON_PAGINATION_CURSOR_MODE")
            && let Ok(mode) = crate::pagination::CursorMode::from_graphql_name(&raw)
        {
            cfg.cursor_mode = mode;
            changed = true;
        }

        changed.then_some(cfg)
    }
}

const fn default_order_by_max_in_memory_rows() -> Option<usize> {
    Some(crate::order_by::DEFAULT_MAX_IN_MEMORY_ORDER_BY_ROWS)
}

/// Settings for `@orderBy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderByConfig {
    /// Column name used by default for most-recent ordering.
    pub most_recent_column: String,
    /// Maximum rows allowed when an `@orderBy` relation clause falls back to in-memory sorting
    /// (`None` disables the cap; defaults to `Some(50_000)`).
    #[serde(default = "default_order_by_max_in_memory_rows")]
    pub max_in_memory_rows: Option<usize>,
}

impl Default for OrderByConfig {
    fn default() -> Self {
        Self {
            most_recent_column: "created_at".to_owned(),
            max_in_memory_rows: default_order_by_max_in_memory_rows(),
        }
    }
}

impl OrderByConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(most_recent_column) = env.get::<String>("BEACON_ORDER_BY_MOST_RECENT_COLUMN") {
            cfg.most_recent_column = most_recent_column;
            changed = true;
        }
        if let Some(cap) = parse_env_override::<usize>(env, "BEACON_ORDER_BY_MAX_IN_MEMORY_ROWS") {
            cfg.max_in_memory_rows = (cap > 0).then_some(cap);
            changed = true;
        }

        changed.then_some(cfg)
    }
}

/// Settings for `@whereConditions`, `@whereHasConditions`, and `@whereDoesntHaveConditions`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WhereConditionsConfig {
    /// Allow custom operator handlers in dynamic where conditions.
    pub allow_custom_operators: bool,
}

impl WhereConditionsConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        parse_env_override::<bool>(env, "BEACON_WHERE_CONDITIONS_ALLOW_CUSTOM_OPERATORS")
            .map(|allow_custom_operators| Self {
                allow_custom_operators,
            })
    }
}

/// Real-time GraphQL subscription settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionsConfig {
    /// Storage backend name (e.g. `"cache"`, `"redis"`).
    pub storage: String,
    /// Default broadcaster driver (`"reverb"`, `"pusher"`, `"echo"`, `"log"`).
    pub broadcaster: String,
    /// Optional storage TTL in seconds.
    pub storage_ttl: Option<u64>,
    /// Skip broadcasting when no subscribers match the topic.
    pub exclude_empty: bool,
    /// Dispatch subscription broadcasts onto `laravel::queue`.
    pub queue_broadcasts: bool,
    /// Optional queue name for queued broadcasts.
    pub broadcasts_queue_name: Option<String>,
    /// Subscription protocol version (`1` or `2`).
    pub version: u8,
    /// Require HMAC-SHA256 signature verification on `POST /graphql/subscriptions/webhook`.
    pub verify_webhook_signature: bool,
    /// Optional explicit HMAC secret used to verify incoming subscription webhooks
    /// (falls back to the active Reverb/Pusher driver secret when `None`).
    pub webhook_secret: Option<String>,
    /// Maximum allowed age in seconds for webhook `time_ms` timestamps (`None` disables replay check).
    pub webhook_max_age_secs: Option<u64>,
}

impl Default for SubscriptionsConfig {
    fn default() -> Self {
        Self {
            storage: "cache".to_owned(),
            broadcaster: "reverb".to_owned(),
            storage_ttl: None,
            exclude_empty: false,
            queue_broadcasts: false,
            broadcasts_queue_name: None,
            version: 2,
            verify_webhook_signature: false,
            webhook_secret: None,
            webhook_max_age_secs: Some(300),
        }
    }
}

impl SubscriptionsConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(v) = env.get::<String>("BEACON_SUBSCRIPTIONS_STORAGE") {
            cfg.storage = v;
            changed = true;
        }
        if let Some(v) = env.get::<String>("BEACON_BROADCASTER") {
            cfg.broadcaster = v;
            changed = true;
        }
        if let Some(v) = parse_env_override::<u64>(env, "BEACON_SUBSCRIPTIONS_STORAGE_TTL") {
            cfg.storage_ttl = Some(v);
            changed = true;
        }
        if let Some(v) = parse_env_override::<bool>(env, "BEACON_SUBSCRIPTIONS_EXCLUDE_EMPTY") {
            cfg.exclude_empty = v;
            changed = true;
        }
        if let Some(v) = parse_env_override::<bool>(env, "BEACON_SUBSCRIPTIONS_QUEUE_BROADCASTS") {
            cfg.queue_broadcasts = v;
            changed = true;
        }
        if let Some(v) = env.get::<String>("BEACON_SUBSCRIPTIONS_BROADCASTS_QUEUE_NAME") {
            cfg.broadcasts_queue_name = Some(v);
            changed = true;
        }
        if let Some(v) = parse_env_override::<u8>(env, "BEACON_SUBSCRIPTIONS_VERSION") {
            cfg.version = v;
            changed = true;
        }
        if let Some(v) =
            parse_env_override::<bool>(env, "BEACON_SUBSCRIPTIONS_VERIFY_WEBHOOK_SIGNATURE")
        {
            cfg.verify_webhook_signature = v;
            changed = true;
        }
        if let Some(v) = env.get::<String>("BEACON_SUBSCRIPTIONS_WEBHOOK_SECRET") {
            cfg.webhook_secret = (!v.is_empty()).then_some(v);
            changed = true;
        }
        if let Some(v) = parse_env_override::<u64>(env, "BEACON_SUBSCRIPTIONS_WEBHOOK_MAX_AGE") {
            cfg.webhook_max_age_secs = (v > 0).then_some(v);
            changed = true;
        }

        changed.then_some(cfg)
    }
}

/// Apollo Federation settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationConfig {
    /// Namespace prefix for federated entity resolvers.
    pub entities_resolver_namespace: String,
}

impl Default for FederationConfig {
    fn default() -> Self {
        Self {
            entities_resolver_namespace: "crate::graphql::entities".to_owned(),
        }
    }
}

impl FederationConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        env.get::<String>("BEACON_FEDERATION_ENTITIES_NAMESPACE")
            .map(|entities_resolver_namespace| Self {
                entities_resolver_namespace,
            })
    }
}

/// GraphQL tracing and observability settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TracingConfig {
    /// Tracing driver name (e.g. `"apollo"`, `"federated"`).
    pub driver: String,
    /// Whether query tracing is enabled.
    pub enabled: bool,
    /// Whether requests carrying `apollo-federation-include-trace: ftv1` trigger on-demand tracing.
    pub allow_ftv1_header: bool,
}

impl Default for TracingConfig {
    fn default() -> Self {
        Self {
            driver: "apollo".to_owned(),
            enabled: false,
            allow_ftv1_header: true,
        }
    }
}

impl TracingConfig {
    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(v) = env.get::<String>("BEACON_TRACING_DRIVER") {
            cfg.driver = v;
            changed = true;
        }
        if let Some(v) = parse_env_override::<bool>(env, "BEACON_TRACING_ENABLED") {
            cfg.enabled = v;
            changed = true;
        }
        if let Some(v) = parse_env_override::<bool>(env, "BEACON_TRACING_ALLOW_FTV1_HEADER") {
            cfg.allow_ftv1_header = v;
            changed = true;
        }

        changed.then_some(cfg)
    }
}

/// Query and HTTP security validation limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityConfig {
    /// Maximum allowed query complexity (`0` disables the limit).
    pub max_query_complexity: usize,
    /// Maximum allowed query selection depth (`0` disables the limit).
    pub max_query_depth: usize,
    /// Disable GraphQL introspection queries (`__schema`, `__type`).
    pub disable_introspection: bool,
    /// Maximum number of operations allowed in a single batched request (`0` disables).
    pub max_batch_size: usize,
    /// Optional aggregate complexity cap across all operations in a batch
    /// (`None` inherits `max_query_complexity` when `> 0`; `Some(0)` disables).
    pub max_batch_complexity: Option<usize>,
    /// Maximum allowed HTTP JSON request body size in bytes.
    pub max_body_bytes: usize,
    /// Maximum allowed byte size for each uploaded multipart file.
    pub max_upload_file_bytes: usize,
    /// Maximum number of uploaded files allowed in a single multipart request.
    pub max_upload_files: usize,
    /// Maximum combined byte size of all uploaded files in a single multipart request.
    pub max_upload_total_bytes: usize,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            max_query_complexity: 500,
            max_query_depth: 15,
            disable_introspection: false,
            max_batch_size: 20,
            max_batch_complexity: None,
            max_body_bytes: 2 * 1024 * 1024,
            max_upload_file_bytes: 10 * 1024 * 1024,
            max_upload_files: 20,
            max_upload_total_bytes: 20 * 1024 * 1024,
        }
    }
}

impl SecurityConfig {
    /// Returns the effective aggregate complexity limit across all operations in a batch
    /// (`None` means unlimited).
    ///
    /// - `Some(0)` disables batch complexity checks (`None`).
    /// - `Some(n)` enforces `n`.
    /// - `None` inherits `max_query_complexity` when `> 0`.
    #[must_use]
    pub const fn effective_max_batch_complexity(&self) -> Option<usize> {
        match self.max_batch_complexity {
            Some(0) => None,
            Some(n) => Some(n),
            None if self.max_query_complexity > 0 => Some(self.max_query_complexity),
            None => None,
        }
    }

    fn from_env_override(env: &Env) -> Option<Self> {
        let mut cfg = Self::default();
        let mut changed = false;

        if let Some(v) =
            parse_env_override::<usize>(env, "BEACON_SECURITY_MAX_QUERY_COMPLEXITY")
        {
            cfg.max_query_complexity = v;
            changed = true;
        }
        if let Some(v) = parse_env_override::<usize>(env, "BEACON_SECURITY_MAX_QUERY_DEPTH") {
            cfg.max_query_depth = v;
            changed = true;
        }
        if let Some(v) =
            parse_env_override::<bool>(env, "BEACON_SECURITY_DISABLE_INTROSPECTION")
        {
            cfg.disable_introspection = v;
            changed = true;
        }
        if let Some(v) = parse_env_override::<usize>(env, "BEACON_SECURITY_MAX_BATCH_SIZE") {
            cfg.max_batch_size = v;
            changed = true;
        }
        if let Some(v) =
            parse_env_override::<usize>(env, "BEACON_SECURITY_MAX_BATCH_COMPLEXITY")
        {
            cfg.max_batch_complexity = Some(v);
            changed = true;
        }
        if let Some(v) = parse_env_override::<usize>(env, "BEACON_SECURITY_MAX_BODY_BYTES") {
            cfg.max_body_bytes = v;
            changed = true;
        }
        if let Some(v) =
            parse_env_override::<usize>(env, "BEACON_SECURITY_MAX_UPLOAD_FILE_BYTES")
        {
            cfg.max_upload_file_bytes = v;
            changed = true;
        }
        if let Some(v) = parse_env_override::<usize>(env, "BEACON_SECURITY_MAX_UPLOAD_FILES") {
            cfg.max_upload_files = v;
            changed = true;
        }
        if let Some(v) =
            parse_env_override::<usize>(env, "BEACON_SECURITY_MAX_UPLOAD_TOTAL_BYTES")
        {
            cfg.max_upload_total_bytes = v;
            changed = true;
        }

        changed.then_some(cfg)
    }
}

fn parse_env_override<T>(env: &Env, key: &str) -> Option<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let parsed = env.get::<T>(key);
    if parsed.is_none()
        && let Some(raw) = env.get::<String>(key)
        && !raw.trim().is_empty()
    {
        tracing::warn!(
            env = key,
            value = %raw,
            "Ignoring invalid environment override; keeping safe default"
        );
    }
    parsed
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
