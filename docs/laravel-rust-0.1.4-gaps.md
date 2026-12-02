# Audit API `laravel-rust = "0.1.4"` & Adapter `lighthouse::orm`

> Risultato della verifica sul codice reale di `laravel-rust 0.1.4` e `laravel-rust-database 0.1.4` condotta nella **Milestone 0.5 (Vertical Slice / Spike ORM)** rispetto ai requisiti di `TODO.md` (Milestone 0.5 e Fasi 5–7).

---

## 1. Riepilogo Capacità Verificate in `laravel-rust 0.1.4`

### 1.1 Cargo Features (`default-features = false`)
- `laravel-rust` ha `default = ["inertia", "minijinja"]`.
- **Moduli sempre attivi senza feature flag**: `http`, `routing`, `cache`, `auth`, `validation`, `queue`, `feature`, `console`, `testing`, `event`, `rate_limit`, `broadcast`.
- **Vincolo critico su `database`**: in `laravel-rust-0.1.4/src/lib.rs:75-83`, abilitare la feature `database` senza almeno un driver (`database-sqlite`, `database-postgres`, `database-mysql`) provoca un `compile_error!` esplicito (e in `laravel-rust-database-0.1.4`, `AnyConnection` / `AnyTransaction` restano enum vuote). Per questo `lighthouse` espone le feature `database-sqlite`, `database-postgres`, `database-mysql` oltre a `database`, e abilita `database-sqlite` nei `dev-dependencies`.

### 1.2 Modelli & Metadati (`laravel::model`)
- `#[laravel::model::model]` (`laravel-rust-model-macros-0.1.4/src/model.rs`):
  - Genera `impl laravel::model::Model for M` con `const META: Meta<M>`.
  - Auto-deriva `Clone`, `Debug`, `serde::Serialize` e inietta il campo `#[serde(skip)] pub __connection: laravel::model::__Connection`.
  - `Meta<M>` espone `name`, `table`, `morph`, `connection`, `key: Column<M, M::Key>`, `route_key`, `columns: &'static [Field<M>]`.
  - Ogni `Field<M>` espone `name` (nome colonna SQL), `field` (nome campo Rust), `value: for<'a> fn(&'a M) -> laravel::db::Value<'a>`, `required`, `relations`.
  - **Vantaggio chiave**: `M::META.columns` permette a `#[lighthouse::model]` e `lighthouse::orm::resolve_model_column` di leggere qualunque colonna tipizzata a runtime come `laravel::db::Value<'_>` senza reflection dinamica.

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

## 2. Gap Riscontrati in `0.1.4` e Adapter Interni in `lighthouse::orm`

| Area / Esigenza Lighthouse | Stato reale in `laravel-rust 0.1.4` | Adapter interno in `lighthouse::orm` |
| :--- | :--- | :--- |
| **Tipo `Query<M>` negli scope** | Non esiste un tipo `Query<M>`: `M::query()` restituisce `laravel::db::Builder<M>`. | Alias / firma su `laravel::db::Builder<M>` (`ScopeFn<M> = fn(Builder<M>) -> Builder<M>`) e macro `#[lighthouse::scope]` (Fase 5). |
| **Soft Deletes (`@softDeletes`, `@trashed`, `@restore`, `@forceDelete`)** | **Assenti** in `#[model]` e `Builder<M>` (solo `Blueprint::soft_deletes()` nelle migrazioni). | **Già prototipato in Milestone 0.5**: `GraphQLModel::soft_delete_column()` + `#[lighthouse::model(soft_deletes)]`; `ModelAdapter::fetch_all` applica di default `col(deleted_col).is_null()`. In Fase 7: supporto `Trashed::{ONLY, WITH, WITHOUT}`, `@restore` (`update_values` con `NULL`) e `@forceDelete` (`delete()` diretto). |
| **Dynamic `create` / `update` / `upsert` (`@create`, `@update`, `@upsert`)** | `create!` / `update!` sono macro statiche e i campi di `Assignments<M>` sono `pub(crate)`. | In Fase 7: conversione `ArgumentSet` → `laravel::db::Values` dinamici + `db::table(M::META.table).insert_get_id(...)` / `M::query().update_values(...)` + reload del modello `M` (e dispatch eventi lifecycle se configurato). |
| **Eager loading dinamico per nome stringa (`Builder::with("rel")`)** | `Builder::with` richiede la funzione tipizzata generata da `#[model]` (es. `User::posts`), non accetta `&str`. | In Fase 6: `#[lighthouse::model]` genera una mappa statica `nome_relazione -> RelationLoader<M>` che invoca `Builder::with(M::rel)` / `RelationBatchLoader` per ogni campo relazionale SDL richiesto. |
| **Scope runtime per nome (`@scope`)** | Nessun registry runtime degli scope su `Model` / `Meta`. | `ModelAdapter<M>` registra `BTreeMap<String, ScopeFn<M>>` con `.with_scope(name, fn)` e `#[lighthouse::scope]` popola il registro via `inventory` (Fase 5). |
| **JSON containment su SQLite (`@whereJsonContains`)** | `col(...).json_contains(val)` su SQLite fallisce se `val` è un oggetto JSON o array/oggetto annidato. | In Fase 5: `lighthouse::orm` documenta il limite dialettale SQLite e, nei test cross-DB, copre oggetti JSON annidati nei test Postgres/MySQL (`#[ignore]`) mantenendo valori scalari/array piatti su SQLite. |
| **Ordine composizione proc-macro** | `#[model]` rimuove attributi interni (`#[belongs_to]`, `#[default]`) e aggiunge `__connection`. | `#[lighthouse::model]` non altera la struct di input e legge `M::META.columns`, risultando compatibile sia sopra sia sotto `#[model]`. |

---

## 3. Stato dell'Implementazione Vertical Slice (Milestone 0.5)

- **Parser SDL & Query (`execution/schema.rs`, `execution/executor.rs`)**: `apollo-compiler 1.33.1` (`Schema::builder()` + `Schema::validate()`, `ExecutableDocument::parse_and_validate`, `coerce_variable_values`, `Node<T>::make_mut()` tramite `transform_schema`).
- **Valori Ibridi & Strict Match (`execution/value.rs`)**: `ResolvedValue` (`Null | Scalar | List | Map | Object(Arc<dyn GraphQLObject>)`) con match esatto rigoroso e supporto `@rename(attribute: "...")`.
- **Endpoint HTTP (`http/mod.rs`)**: `POST /graphql` montato via `app.routing().routes(...)` con `Inject<GraphQLService>` e `laravel::axum::Json<GraphQLRequest>`.
- **Bridge ORM & Proc-Macro (`orm/mod.rs`, `lighthouse-macros/src/lib.rs`)**: `#[lighthouse::model]` sopra `#[model]` + `ModelRegistry` + `inventory` auto-discovery + `@all` + `@eq` + `soft_deletes` su SQLite in-memory in `crates/lighthouse/tests/vertical_slice.rs`.
