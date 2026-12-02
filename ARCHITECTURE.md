# Architettura di `lighthouse-rust`

> Blueprint architetturale per il porting completo (parità 100%) di [`nuwave/lighthouse`](https://github.com/nuwave/lighthouse) in Rust sopra [`laravel/rust-framework`](https://github.com/laravel/rust-framework) (`laravel.com/rust`).

## Decisioni Architetturali Congelate

| Decisione | Scelta adottata |
| :--- | :--- |
| **Motore GraphQL** | Motore **SDL-first nativo** basato su `apollo-compiler` (`1.33.1`, con `apollo-parser` sotto il cofano) + esecutore `async` Tokio custom |
| **Ponte SDL ↔ Rust** | **Ibrido**: proc-macro (`#[lighthouse::*]`) + auto-discovery via `inventory` + override esplicito su `LighthouseServiceProvider` |
| **Caricamento & Validazione Schema** | **Doppio supporto**: caricamento runtime (`#import` + `ASTCache`) + macro opzionale `lighthouse::include_schema!(...)` a compile-time |
| **Mapping Nomi SDL ↔ Rust** | **Match esatto rigoroso** stile PHP Lighthouse (per mappare `camelCase ↔ snake_case` si usa esplicitamente `@rename`) |
| **Dipendenza `laravel-rust`** | `laravel-rust = "0.1.4"` da **crates.io** (`default-features = false`), integrazione pura tramite `laravel::foundation::ServiceProvider` |
| **Modello Dati nell'Esecutore** | **`ResolvedValue` ibrido** (`Arc<dyn GraphQLObject>` tipizzato + `Value` dinamici) per zero overhead su relazioni, `@canRoot` e `@method` |
| **Ritmo di Implementazione** | **Vertical Slice iniziale (Milestone 0.5)** dopo Fase 0 per validare subito `laravel::model 0.1.4` su SQLite, poi Fasi 1 → 12 complete |
| **Matrice DB & Gap `0.1.4`** | **SQLite in-memory** di default in `cargo test` + Postgres/MySQL opt-in (`#[ignore]`) + adapter puliti e documentati per eventuali gap della `0.1.4` |

---

## 1. Principi di Design (stile Laravel Rust)

L'obiettivo di `lighthouse-rust` è offrire la stessa esperienza espressiva, dichiarativa e "batteries-included" di PHP Lighthouse, adottando al 100% le convenzioni e la leggibilità di **Laravel for Rust**:

1. **SDL-First nativo, Zero Cerimonia**: Lo schema GraphQL (`.graphql`) rimane la singola fonte di verità. Le direttive (`@all`, `@paginate`, `@can`, `@rules`, `@whereConditions`, ecc.) guidano l'AST, la generazione di tipi accessori e l'esecuzione.
2. **Leggibilità umana prima della complessità dei tipi**: Niente gerarchie di trait opache o type-gymnastics illeggibili. API fluide, tipi di errore espliciti con `thiserror`, macro mirate (`#[lighthouse::model]`, `#[lighthouse::resolver]`, `#[lighthouse::directive]`) e convenzioni coerenti con `laravel::model`, `laravel::auth::policy` e `laravel::validation`.
3. **Sicurezza e Zero Unsafe**:
   - `#![forbid(unsafe_code)]` su tutto il workspace.
   - Toolchain allineata a `laravel-rust`: `edition = "2024"`, `rust-version = "1.99"`.
   - Lints rigorosi: `missing_debug_implementations = "warn"`, `missing_docs = "warn"`, `clippy::all` con `-D warnings` in CI.
4. **Pacchetto modulare per Laravel Rust**:
   - Dipende da `laravel-rust = "0.1.4"` su **crates.io** con `default-features = false` (come raccomandato in `laravel/rust-framework/docs/packages.md`), integrandosi direttamente tramite `laravel::foundation::ServiceProvider` senza dipendenze esterne di package tooling, e abilitando solo le feature necessarie tramite Cargo features di `lighthouse`.
   - Le funzionalità opzionali pesanti o specialistiche vivono dietro **feature flags Cargo** così le applicazioni compilano solo ciò che usano:
     - `default = ["database"]`
     - `database` (ORM `laravel::model`, filtri, relazioni, paginazione, mutations, soft deletes)
     - `subscriptions` (WebSocket/Reverb, Pusher, Echo/SSE, queue broadcast)
     - `federation` (Apollo Federation v1/v2, `_service`, `_entities`, `BatchedEntityResolver`)
     - `defer` (Incremental delivery `@defer`, `ResponseStream`, `multipart/mixed`)
     - `async-mutations` (`@async` tramite `laravel::queue`)
     - `tracing` (Apollo Tracing, Federated Tracing `ftv1`, bridge OpenTelemetry)
     - `search` (`@search`, `@scoutBuilder` tramite `laravel::search`)
     - `feature-flags` (`@feature` tramite `laravel::feature`)
     - `global-id` (`@globalId`, `@node`, Relay Global Object Identification)
     - `full` (abilita tutte le feature precedenti)

---

## 2. Struttura del Cargo Workspace

Il repository segue una struttura semplice, pulita e ispezionabile:

```text
lighthouse-rust/
├── Cargo.toml                      # Workspace root (edition = "2024", rust-version = "1.99")
├── ARCHITECTURE.md                 # Questo documento
├── TODO.md                         # Roadmap esecutiva con parità 100%
├── docs/                           # Documentazione utente in stile laravel-rust
└── crates/
    ├── lighthouse/                 # Crate principale ([lib] name = "lighthouse")
    │   ├── Cargo.toml
    │   ├── resources/
    │   │   └── default-schema.graphql
    │   ├── src/
    │   │   ├── lib.rs              # Prelude, re-export puliti, init
    │   │   ├── config.rs           # LighthouseConfig (#[derive(Section)])
    │   │   ├── provider.rs         # LighthouseServiceProvider (config, register, boot)
    │   │   ├── error.rs            # Gerarchia LighthouseError & ClientSafe trait
    │   │   ├── events.rs           # 12 eventi lifecycle (StartRequest .. EndRequest)
    │   │   ├── schema/             # SchemaSourceProvider, SchemaStitcher (#import), TypeRegistry, DirectiveLocator, SchemaBuilder, SchemaValidator, SchemaPrinter
    │   │   ├── ast/                # DocumentAST mutabile, ASTBuilder, ASTHelper, ASTCache, TypeNodeConverter
    │   │   ├── execution/          # Executor, ResolveInfo, Resolved, Context, ArgumentSet, ErrorHandler, BatchLoader, ModelsLoader
    │   │   ├── directives/         # Contratti direttive + tutte le direttive core (query, mutation, field, arg, scalar, type)
    │   │   ├── http/               # GraphQLController, routes Axum/Laravel, middleware, ResponseStream
    │   │   ├── orm/                # Trait GraphQLModel, ModelRegistry, @bind, nested mutations, soft deletes
    │   │   ├── pagination/         # Paginator, SimplePaginator, Relay Connection, Cursor, PaginationManipulator
    │   │   ├── where_conditions/   # @whereConditions, @whereHasConditions, SQLOperator, Operator trait
    │   │   ├── order_by/           # @orderBy (colonne, enum, relazioni, aggregati)
    │   │   ├── validation/         # @rules, @rulesForArray, @validate, @validator, RulesGatherer, ValidationRulesProvider
    │   │   ├── auth/               # @guard, @auth, @whereAuth, @can*, bridge #[policy] & Access
    │   │   ├── cache/              # @cache, @cacheKey, @clearCache, QueryCache
    │   │   ├── cache_control/      # @cacheControl, calcolo header HTTP Cache-Control
    │   │   ├── subscriptions/      # @subscription, @broadcast, Registry, Storage, Broadcasters (Reverb/Pusher/Echo/Log)
    │   │   ├── async_mutations/    # @async, AsyncMutation, AsyncRoot (laravel::queue)
    │   │   ├── defer/              # @defer, Defer, streaming multipart/mixed
    │   │   ├── global_id/          # @globalId, @node, Base64GlobalId, NodeRegistry
    │   │   ├── federation/         # Direttive Federation v1/v2, _service, _entities, BatchedEntityResolver
    │   │   ├── search/             # @search, @scoutBuilder (laravel::search)
    │   │   ├── feature_flags/      # @feature (laravel::feature)
    │   │   ├── tracing/            # @tracing, ApolloTracing, FederatedTracing (ftv1), OpenTelemetry
    │   │   ├── console/            # Comandi laravel::console + stubs generatori
    │   │   └── testing/            # MakesGraphQLRequests, UsesTestSchema, MocksResolvers, @mock, TestsSubscriptions
    │   └── tests/                  # Test unitari e integrazione con #[laravel::test]
    └── lighthouse-macros/          # Proc-macro crate ([lib] proc-macro = true)
        ├── Cargo.toml
        └── src/
            ├── lib.rs              # #[lighthouse::model], #[lighthouse::resolver], #[lighthouse::directive], #[lighthouse::scalar], #[lighthouse::enum_type], #[lighthouse::validator], #[lighthouse::subscription], include_schema!
            └── ...
```

---

## 3. Motore GraphQL SDL-First Nativo

### Perché non `async-graphql`?
`async-graphql` è un ottimo framework **code-first**. Anche usando il suo modulo `dynamic`, non è progettato per i pilastri fondamentali di Lighthouse:

1. **Mutazione dell'AST prima dell'esecuzione (`ManipulateAST`)**: In Lighthouse, direttive come `@paginate`, `@whereConditions`, `@orderBy`, `@node` e `@federation` **riscrivono lo schema SDL** generando automaticamente tipi (`PostPaginator`, `PostConnection`, `PageInfo`, `_Entity`, input ricorsivi `WhereConditions`).
2. **Pipeline composable di Middleware su Field e Type**: Ogni campo può avere N direttive (`@guard`, `@can`, `@throttle`, `@cache`, `@cacheControl`, `@tracing`, `@field` o `@all`) che avvolgono il resolver in ordine deterministico.
3. **Traversal e trasformazione ricorsiva di `ArgumentSet`**: Le direttive sugli argomenti (`@trim`, `@sanitize`, `@rename`, `@spread`, `@nest`, `@inject`, `@rules`, `@eq`, `@whereHasConditions`) operano in fasi distinte (trasformazione → validazione → pre-save → builder/resolver).
4. **Streaming incrementale (`@defer`) & Federation v2 completa**: Richiedono pieno controllo sul grafo di esecuzione asincrono e sulla serializzazione incrementale `multipart/mixed`.

### Stack scelto per il motore
```text
File .graphql (#import ...) oppure include_schema!("...")
   │
   ▼  SchemaStitcher
Stringa SDL unificata + default-schema.graphql
   │
   ▼  apollo-compiler 1.33.1 (parser + AST semantico CoW + validazione spec)
DocumentAST (wrapper ergonomico su apollo_compiler::ast::Document / Schema con Node<T>::make_mut())
   │
   ▼  ManipulateAST (TypeManipulator, FieldManipulator, ArgManipulator, ...)
DocumentAST espanso (Paginators, Connections, WhereConditions, Federation, ...)
   │
   ▼  SchemaValidator (spec GraphQL via apollo-compiler + regole Lighthouse) + ASTCache (SDL espanso + metadati)
ExecutableSchema pronto in memoria
   │
   ▼  Executor async (Tokio) + apollo-compiler ExecutableDocument + ValidationRulesProvider + BatchLoaderRegistry
   │  (dati interni trasportati via ResolvedValue: Arc<dyn GraphQLObject> + Value)
SingleResponse | ExtensionsResponse | ResponseStream (@defer)
```

Perché `apollo-compiler` (`1.33.1`):
- **AST mutabile Copy-on-Write**: `Node<T>::make_mut()` consente a `ManipulateAST` di aggiungere tipi, campi e argomenti in modo pulito senza clonare l'intero albero.
- **Validazione spec completa + coordinate errore**: valida sia lo Schema SDL sia le Query (`ExecutableDocument`) fornendo automaticamente `line/column` per errori client-safe.
- **Printer SDL nativo**: elimina il boilerplate di scrittura manuale del serializer per `lighthouse:print-schema` e `FederationPrinter`.
- **`ASTCache` leggibile**: anziché serializzare strutture interne opache, `ASTCache` salva lo SDL già espanso/stitchato insieme ai metadati Lighthouse indicizzati, velocizzando il boot a freddo.

### Modello Dati nell'Esecutore: `ResolvedValue` Ibrido
Per evitare conversioni JSON intermedie e mantenere zero overhead tra parent e child resolver:
- **Oggetti Rust tipizzati (`Arc<dyn GraphQLObject>`)**: quando `@all`, `@find` o un resolver custom restituiscono un `#[model]` o una struct tipizzata, nell'albero di esecuzione viaggia l'istanza reale. In questo modo `@belongsTo`, `@hasMany`, `@canRoot`, `@method` e il `RelationBatchLoader` accedono direttamente ai campi tipizzati e alle relazioni già precaricate.
- **Valori dinamici (`Value`)**: scalari, liste, mappe dinamiche e payload JSON continuano a fluire come `Value` leggero, supportando pienamente schemi inline e resolver generici.

---

## 4. Il Ponte SDL ↔ Rust (Zero Reflection, Massima Leggibilità)

In PHP, Lighthouse risolve stringhe come `App\Models\User` tramite reflection a runtime. In Rust non esiste reflection dinamica, ma possiamo ottenere un'ergonomia persino migliore e più sicura con **proc-macro leggere + registrazione ibrida**.

### 4.1 Modelli (`#[lighthouse::model]`)
Sul modello standard di Laravel Rust (`#[model]`), l'attributo `#[lighthouse::model]` genera l'implementazione del trait `GraphQLModel` (metadati delle colonne tipizzate, chiave primaria, relazioni, fill/update, soft deletes, scopes):

```rust
use laravel::model::{BelongsTo, HasMany, model};
use laravel::time::Timestamp;
use lighthouse::prelude::*;

#[model]
#[lighthouse::model]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub body: Option<String>,
    #[default]
    pub votes: i64,
    pub published_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<User>,

    #[has_many]
    pub comments: HasMany<Comment>,
}

impl Post {
    /// Scope utilizzabile nello schema con `@scope(name: "published")`.
    #[lighthouse::scope]
    pub fn published(query: Query<Post>) -> Query<Post> {
        query.filter(!Post::published_at.is_null())
    }
}
```

### 4.2 Policy (`#[policy]` di Laravel Rust)
Nessun nuovo concetto da imparare: si riusano direttamente le policy di Laravel Rust, esponendole con `#[lighthouse::policy]`:

```rust
use laravel::auth::{Access, policy};
use crate::models::{Post, User};

pub struct PostPolicy;

#[policy]
#[lighthouse::policy]
impl PostPolicy {
    pub fn update(user: &User, post: &Post) -> Access {
        if user.id == post.user_id {
            Access::allow()
        } else {
            Access::deny("Non sei l'autore di questo post.")
        }
    }
}
```

### 4.3 Resolver, Direttive Custom, Scalari & Validator
```rust
#[lighthouse::resolver]
pub async fn recent_stats(
    _root: &Value,
    args: RecentStatsArgs,
    ctx: &GraphQLContext,
) -> lighthouse::Result<StatsPayload> {
    // Logica async pulita con accesso a ctx.user(), ctx.request(), ecc.
    Ok(StatsPayload { total: args.limit })
}

#[lighthouse::directive]
pub struct UpperCaseDirective;

#[async_trait]
impl FieldMiddleware for UpperCaseDirective {
    async fn handle_field(&self, field: FieldValue, next: NextField<'_>) -> lighthouse::Result<Value> {
        let value = next.run(field).await?;
        Ok(match value {
            Value::String(s) => Value::String(s.to_uppercase()),
            other => other,
        })
    }
}
```

### 4.4 Registrazione Ibrida: Auto-Discovery + Builder Esplicito
Per coniugare zero-boilerplate ed esplicitezza nei test:
- **Auto-discovery (`inventory`)**: le macro `#[lighthouse::model]`, `#[lighthouse::policy]`, `#[lighthouse::resolver]`, `#[lighthouse::directive]`, ecc. registrano automaticamente il componente nell'indice globale statico (`inventory::submit!`).
- **Registrazione esplicita su `LighthouseServiceProvider`**: l'utente (o un test con `UsesTestSchema`) può comunque registrare o sovrascrivere esplicitamente modelli, policy, resolver e direttive:

```rust
use laravel::Application;
use lighthouse::LighthouseServiceProvider;

pub fn register_app() -> Application {
    Application::configure()
        .with_providers(|providers| {
            providers.add(
                LighthouseServiceProvider::new()
                    .schema("graphql/schema.graphql")
                    // Auto-discovery attivo di default; override espliciti sempre possibili:
                    .register_model::<Post>()
                    .register_policy::<PostPolicy>()
            );
        })
        .build()
}
```

### 4.5 Caricamento & Validazione a Runtime e Compile-Time
Supporto completo per entrambi i flussi:
- **Runtime**: caricamento da filesystem (`schema_path`), stitching `#import` e caching `ASTCache` (usato anche per schemi inline in `UsesTestSchema`).
- **Compile-time (`lighthouse::include_schema!("graphql/schema.graphql")`)**: macro opzionale ideale per il binario singolo di Laravel Rust (deploy su Laravel Cloud): esegue lo stitching, verifica la sintassi SDL e le direttive built-in in compilazione e incorpora lo schema nel binario.

### 4.6 Regola di Mapping Nomi SDL ↔ Rust
Per garantire comportamento 100% prevedibile ed evitare magie implicite, `lighthouse-rust` applica **match esatto rigoroso** stile PHP Lighthouse:
- I nomi di campi e argomenti nello schema SDL devono coincidere esattamente con quelli del modello/struct Rust (es. `published_at` ↔ `published_at`).
- Per esporre nello schema un nome diverso (es. `publishedAt` su SDL mappato su `published_at` in Rust), si usa esplicitamente la direttiva `@rename(attribute: "published_at")`.

---

## 5. Mappatura Ecosistema PHP Lighthouse → Laravel Rust

| Componente PHP / Laravel | Equivalente in `laravel-rust` | Utilizzo in `lighthouse-rust` |
| :--- | :--- | :--- |
| `Illuminate\Support\ServiceProvider` | `laravel::foundation::ServiceProvider` | `LighthouseServiceProvider` (`config`, `register`, `boot`) |
| `config/lighthouse.php` | `#[derive(Section)]` (`laravel::config`) | `LighthouseConfig` tipizzato con override `.env` |
| `Eloquent\Model` & `Builder` | `laravel::model` (`#[model]`, `Query<M>`) | `GraphQLModel`, `@all`, `@find`, `@paginate`, nested writes |
| `Eloquent\Relations\*` | `BelongsTo`, `HasOne`, `HasMany`, `BelongsToMany`, `Morph*` | Direttive relazionali + `RelationBatchLoader` anti N+1 |
| `Gate` / `Policy` | `laravel::auth` (`#[policy]`, `Access`) | `@guard`, `@auth`, `@can*`, `@whereAuth` |
| `Illuminate\Validation\Validator` | `laravel::validation` | `@rules`, `@rulesForArray`, `@validate`, `@validator` |
| `Illuminate\Cache\Repository` | `laravel::cache` | `ASTCache`, `@cache`, `@clearCache`, `QueryCache` |
| `Illuminate\RateLimiting\RateLimiter` | `laravel::cache` / rate limiter HTTP | `@throttle` |
| `Illuminate\Contracts\Queue` | `laravel::queue` | `BroadcastSubscriptionJob`, `@async` mutations |
| `Illuminate\Events\Dispatcher` | `laravel::event` | Tutti i 12 lifecycle events + `@event` |
| `Laravel Reverb` / `Pusher` / `Echo` | `laravel::reverb` + broadcaster custom | `@subscription`, `@broadcast`, WebSocket & SSE |
| `Laravel Pennant` | `laravel::feature` | `@feature` |
| `Laravel Scout` | `laravel::search` | `@search`, `@scoutBuilder` |
| `Artisan` Console | `laravel::console` | Tutti i comandi `lighthouse:*` e generatori |
| `OpenTelemetry` / Tracing | `tracing` + `opentelemetry` (`laravel-rust`) | `@tracing`, Apollo Tracing, `ftv1` |
| `PHPUnit` / `Pest` + `MakesGraphQLRequests` | `#[laravel::test]` + `MakesHttpRequests` | `MakesGraphQLRequests`, `UsesTestSchema`, `MocksResolvers` |

---

## 6. Strategia di Testing, Matrice DB & Verifica Continua

1. **Test Unitari & Spec**: test dedicati in `crates/lighthouse/tests/` per parsing, validazione, manipolazione AST e comportamento di ogni singola direttiva.
2. **Test di Integrazione `#[laravel::test]` & Matrice DB**:
   - **SQLite in-memory di default**: tutta la suite `cargo test` gira velocemente senza servizi esterni tramite `MakesGraphQLRequests`, includendo conteggi query SQL per verificare l'assenza di regressioni N+1 nei `BatchLoader`.
   - **PostgreSQL & MySQL/MariaDB opt-in**: test dedicati marcati `#[ignore]` e attivabili tramite variabili d'ambiente (seguendo esattamente il pattern di `laravel-rust`), per verificare dialetti SQL specifici.
   - **Politica sui gap di `laravel-rust 0.1.4`**: qualora `laravel-rust 0.1.4` non esponga ancora una primitiva specifica necessaria per la parità 100% (es. operatori JSON specifici o hook avanzati), `lighthouse` implementa un adapter interno piccolo, isolato e chiaramente documentato per non bloccare la roadmap.
3. **Qualità del Codice**:
   - `cargo test --all-features` verde
   - `cargo test --no-default-features` verde
   - `cargo clippy --all-targets --all-features -- -D warnings` zero warning
   - Aggiornamento dello stato nella `TODO.md` e nella matrice di parità delle 119 direttive.
