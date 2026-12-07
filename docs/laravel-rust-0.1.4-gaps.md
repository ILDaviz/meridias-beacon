# Audit API `laravel-rust = "0.1.4"` → `"0.2.0"` & Adapter `meridias_beacon::orm`

> Risultato della verifica sul codice reale di `laravel-rust 0.1.4` (Milestone 0.5) e aggiornamento alla verifica condotta su `laravel-rust 0.2.0` (hardening & upgrade).

---

## 0. Aggiornamento `laravel-rust = "0.2.0"` (Stato Gap & Cambiamenti)

L'upgrade da `0.1.4` a `0.2.0` introduce miglioramenti architetturali, sicurezza sulle connessioni/input e nuove garanzie ORM, ma **mantiene invariati i gap strutturali di `#[model]`** su cui poggiano gli adapter di `meridias_beacon::orm`:

| Area / Gap `0.1.4` | Stato in `laravel-rust 0.2.0` | Impatto su `meridias-beacon` |
| :--- | :--- | :--- |
| **`laravel::db::migrations!`** *(breaking)* | Spostata da expression macro (`migrations!("dir")`) a macro a livello di modulo (`migrations!(fn migrations = "dir");`). | Nessun impatto diretto in `meridias-beacon` / `blog-api` (non invocata internamente); documentato per le app utente. |
| **Sticky connections & `first_or_create` / `update_or_create`** | `ConnectionConfig::sticky` ora ha default **`true`**; `first_or_create` e `update_or_create` fissano la lookup iniziale sulla connessione di scrittura. | Riduce il lag replica nelle mutazioni GraphQL seguite da riletture nello stesso request scope. |
| **Relazioni `of_many` & `ModelKey::AGGREGATES`** | `of_many` usa subquery raggruppate non correlate; `ModelKey::AGGREGATES: bool` (`false` per `Uuid`). | Compatibile senza modifiche; migliora le prestazioni di `@hasOne` / `latest_of_many`. |
| **Guard su `truncate()`** | `Builder::truncate()` ora rifiuta query con `filter`, `join`, `having`, `order`, `limit` o `offset`. | Nessun impatto su `meridias_beacon::orm`. |
| **Validazione & Limiti HTTP (`InputNumber`)** | Aggiunto `InputNumber` (`InputValue::as_number()`, `RuleValue`); budget cumulativo sulle chiavi JSON (`10x LimitBody`); limite `256 KB` sui payload `ValidationError`; rimosso `laravel_http::view::json_value`. | `meridias_beacon::validation` e `http` non usano `json_value` né `InputNumber` direttamente (operano su `serde_json::Value`). |
| **Zero `Decimal` con scala positiva** | `Decimal` zero preserva la scala (es. `"0.00"` invece di `"0"`). | Nessuna rottura nei test esistenti; serializzazione coerente con i tipi SQL. |
| **Meilisearch `Null` filters (`laravel_search`)** | `Operator::Eq` / `Operator::Ne` con `Json::Null` generano `IS NULL` / `IS NOT NULL`. | Migliora la fedeltà di `@search` su driver Meilisearch. |
| **Soft Deletes (`#[model]`, `@trashed`, `@restore`, `@forceDelete`)** | **Ancora assenti** in `#[model]` / `Builder<M>` (presente solo `Blueprint::soft_deletes()`). | `meridias_beacon::orm` mantiene `GraphQLModel::soft_delete_column()`, `Trashed`, `@restore` e `@forceDelete`. |
| **Scritture dinamiche (`@create`, `@update`, `@upsert`)** | `create!` / `update!` restano macro statiche su struct literal; `Assignments<M>` resta `pub(crate)`. | `meridias_beacon::orm` mantiene gli adapter `Values` dinamici + reload modello. |
| **Eager loading dinamico & Scope runtime (`Builder::with("rel")`, `@scope`)** | `Builder::with` accetta solo la funzione tipizzata; nessun registry runtime degli scope su `Meta<M>`. | `meridias_beacon::orm` mantiene `RelationLoader` e `ScopeRegistry` via `inventory`. |

Inoltre, durante l'hardening su `0.2.0`, `meridias-beacon` ha sostituito le implementazioni manuali con i crate standard Rust:
- `base64 = "0.22"` (per `orm/mutations.rs`, `pagination/cursor.rs`, `global_id/mod.rs`, `tracing/federated.rs`)
- `sha2 = "0.10"` e `hmac = "0.12"` (feature `subscriptions`, per `ReverbBroadcaster`)
- `prost = "0.14"` (feature `tracing`, per encoding `ftv1` protobuf `apollo.reporting.Trace`)

---

## 1. Riepilogo Capacità Verificate in `laravel-rust 0.1.4`

### 1.1 Cargo Features (`default-features = false`)
- `laravel-rust` ha `default = ["inertia", "minijinja"]`.
- **Moduli sempre attivi senza feature flag**: `http`, `routing`, `cache`, `auth`, `validation`, `queue`, `feature`, `console`, `testing`, `event`, `rate_limit`, `broadcast`.
- **Vincolo critico su `database`**: in `laravel-rust-0.1.4/src/lib.rs:75-83`, abilitare la feature `database` senza almeno un driver (`database-sqlite`, `database-postgres`, `database-mysql`) provoca un `compile_error!` esplicito (e in `laravel-rust-database-0.1.4`, `AnyConnection` / `AnyTransaction` restano enum vuote). Per questo `meridias-beacon` espone le feature `database-sqlite`, `database-postgres`, `database-mysql` oltre a `database`, e abilita `database-sqlite` nei `dev-dependencies`.

### 1.2 Modelli & Metadati (`laravel::model`)
- `#[laravel::model::model]` (`laravel-rust-model-macros-0.1.4/src/model.rs`):
  - Genera `impl laravel::model::Model for M` con `const META: Meta<M>`.
  - Auto-deriva `Clone`, `Debug`, `serde::Serialize` e inietta il campo `#[serde(skip)] pub __connection: laravel::model::__Connection`.
  - `Meta<M>` espone `name`, `table`, `morph`, `connection`, `key: Column<M, M::Key>`, `route_key`, `columns: &'static [Field<M>]`.
  - Ogni `Field<M>` espone `name` (nome colonna SQL), `field` (nome campo Rust), `value: for<'a> fn(&'a M) -> laravel::db::Value<'a>`, `required`, `relations`.
  - **Vantaggio chiave**: `M::META.columns` permette a `#[meridias_beacon::model]` e `meridias_beacon::orm::resolve_model_column` di leggere qualunque colonna tipizzata a runtime come `laravel::db::Value<'_>` senza reflection dinamica.

### 1.3 Query Builder Dinamico (`laravel::db::Builder<M>`)
- `M::query()` restituisce `laravel::db::Builder<M>` (definito in `laravel-rust-database-0.1.4/src/db/builder.rs` con metodi di esecuzione in `src/model/query.rs`).
- Supporto **dinamico completo tramite `laravel::db::col("column_name")`**:
  - Confronti e operatori booleani: `.eq(...)`, `.ne(...)`, `.lt(...)`, `.le(...)`, `.gt(...)`, `.ge(...)`, `.like(...)`, `.is_in(...)`, `.is_not_in(...)`, `.between(...)`, `.is_null()`, `.json_contains(...)`, oltre a `&`, `|`, `!`.
  - Ordinamento e slicing: `.order_by(Order)`, `.limit(u64)`, `.offset(u64)`.
  - Aggregati ed esecuzione: `.get()`, `.first()`, `.find_many(...)`, `.count()`, `.min(...)`, `.max(...)`, `.sum(...)`, `.avg(...)`.
  - Paginazione nativa: `.paginate(u64)`, `.simple_paginate(u64)`, `.cursor_paginate(u64)`.

### 1.4 Relazioni, Scritture & Transazioni
- **Relazioni**: `laravel-rust 0.1.4` implementa tutte le 11 tipologie richieste da Fase 6 (`BelongsTo`, `HasOne`, `HasMany`, `BelongsToMany`, `HasOneThrough`, `HasManyThrough`, `MorphTo`, `MorphOne`, `MorphMany`, `MorphToMany`, `MorphedByMany`) tramite metodi generati da `#[model]` (`User::posts`, `Post::user`, ecc.).
- **Transazioni**: `laravel::db::transaction(async |tx| { ... })` e `laravel::db::begin().await` gestiscono automaticamente le query sulla connessione di default con savepoint annidati (`laravel-rust-database-0.1.4/src/db/transaction.rs`).
- **Scritture**: `create!` e `update!` sono macro compile-time basate su struct literal; per scritture dinamiche esistono `db::table(M::META.table).insert(Values)` / `.insert_get_id(Values, key)` / `.upsert(...)`, `M::query().update_values(Values)`, `laravel::model::__update_values(&m, Values)`, `M::query().filter(...).delete()`, `m.delete()`.

### 1.5 HTTP / Routing (`ServiceProvider` & Axum)
- In `ServiceProvider::register(&self, app: &mut Registrar)`:
  - `app.routing().routes(|route| { route.post(&uri, handler); })` registra la route Axum esattamente sull'URI configurato (es. `/graphql`) senza prefisso `/api` e senza middleware CSRF `PreventRequestForgery` (`routing.web` invece aggiunge sessioni + CSRF).
  - Gli handler estraggono servizi dal container tramite `laravel::container::Inject<T>` (implementa `FromRequestParts<()>`) e leggono il JSON GraphQL tramite `laravel::axum::Json<GraphQLRequest>` (evita il vincolo `FromInput` di `laravel::http::Json` e preserva intatte le stringhe GraphQL rispetto ai middleware globali di trim).

---

## 2. Gap Riscontrati in `0.1.4` e Adapter Interni in `meridias_beacon::orm`

| Area / Esigenza Lighthouse | Stato reale in `laravel-rust 0.1.4` | Adapter interno in `meridias_beacon::orm` |
| :--- | :--- | :--- |
| **Tipo `Query<M>` negli scope** | Non esiste un tipo `Query<M>`: `M::query()` restituisce `laravel::db::Builder<M>`. | Alias / firma su `laravel::db::Builder<M>` (`ScopeFn<M> = fn(Builder<M>) -> Builder<M>`) e macro `#[meridias_beacon::scope]` (Fase 5). |
| **Soft Deletes (`@softDeletes`, `@trashed`, `@restore`, `@forceDelete`)** | **Assenti** in `#[model]` e `Builder<M>` (solo `Blueprint::soft_deletes()` nelle migrazioni). | **Già prototipato in Milestone 0.5**: `GraphQLModel::soft_delete_column()` + `#[meridias_beacon::model(soft_deletes)]`; `ModelAdapter::fetch_all` applica di default `col(deleted_col).is_null()`. In Fase 7: supporto `Trashed::{ONLY, WITH, WITHOUT}`, `@restore` (`update_values` con `NULL`) e `@forceDelete` (`delete()` diretto). |
| **Dynamic `create` / `update` / `upsert` (`@create`, `@update`, `@upsert`)** | `create!` / `update!` sono macro statiche e i campi di `Assignments<M>` sono `pub(crate)`. | In Fase 7: conversione `ArgumentSet` → `laravel::db::Values` dinamici + `db::table(M::META.table).insert_get_id(...)` / `M::query().update_values(...)` + reload del modello `M` (e dispatch eventi lifecycle se configurato). |
| **Eager loading dinamico per nome stringa (`Builder::with("rel")`)** | `Builder::with` richiede la funzione tipizzata generata da `#[model]` (es. `User::posts`), non accetta `&str`. | In Fase 6: `#[meridias_beacon::model]` genera una mappa statica `nome_relazione -> RelationLoader<M>` che invoca `Builder::with(M::rel)` / `RelationBatchLoader` per ogni campo relazionale SDL richiesto. |
| **Scope runtime per nome (`@scope`)** | Nessun registry runtime degli scope su `Model` / `Meta`. | `ModelAdapter<M>` registra `BTreeMap<String, ScopeFn<M>>` con `.with_scope(name, fn)` e `#[meridias_beacon::scope]` popola il registro via `inventory` (Fase 5). |
| **JSON containment su SQLite (`@whereJsonContains`)** | `col(...).json_contains(val)` su SQLite fallisce se `val` è un oggetto JSON o array/oggetto annidato. | In Fase 5: `meridias_beacon::orm` documenta il limite dialettale SQLite e, nei test cross-DB, copre oggetti JSON annidati nei test Postgres/MySQL (`#[ignore]`) mantenendo valori scalari/array piatti su SQLite. |
| **Ordine composizione proc-macro** | `#[model]` rimuove attributi interni (`#[belongs_to]`, `#[default]`) e aggiunge `__connection`. | `#[meridias_beacon::model]` non altera la struct di input e legge `M::META.columns`, risultando compatibile sia sopra sia sotto `#[model]`. |

---

## 3. Stato dell'Implementazione Vertical Slice (Milestone 0.5)

- **Parser SDL & Query (`execution/schema.rs`, `execution/executor.rs`)**: `apollo-compiler 1.33.1` (`Schema::builder()` + `Schema::validate()`, `ExecutableDocument::parse_and_validate`, `coerce_variable_values`, `Node<T>::make_mut()` tramite `transform_schema`).
- **Valori Ibridi & Strict Match (`execution/value.rs`)**: `ResolvedValue` (`Null | Scalar | List | Map | Object(Arc<dyn GraphQLObject>)`) con match esatto rigoroso e supporto `@rename(attribute: "...")`.
- **Endpoint HTTP (`http/mod.rs`)**: `POST /graphql` montato via `app.routing().routes(...)` con `Inject<GraphQLService>` e `laravel::axum::Json<GraphQLRequest>`.
- **Bridge ORM & Proc-Macro (`orm/mod.rs`, `meridias-beacon-macros/src/lib.rs`)**: `#[meridias_beacon::model]` sopra `#[model]` + `ModelRegistry` + `inventory` auto-discovery + `@all` + `@eq` + `soft_deletes` su SQLite in-memory in `crates/meridias-beacon/tests/orm/orm_vertical_slice.rs`.
