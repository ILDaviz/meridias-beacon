# TODO — Porting completo di `nuwave/lighthouse` su `laravel-rust`

> Roadmap operativa per raggiungere la **parità 100%** con [`nuwave/lighthouse`](https://github.com/nuwave/lighthouse) in Rust sopra [`laravel/rust-framework`](https://github.com/laravel/rust-framework), seguendo l'architettura definita in [`ARCHITECTURE.md`](./ARCHITECTURE.md).

## Riepilogo Obiettivi di Parità

| Area | Totale in `nuwave/lighthouse` | Stato |
| :--- | :--- | :--- |
| Fasi di sviluppo | 13 fasi (Fase 0 → Fase 12) + Milestone 0.5 (Vertical Slice ORM) | 14 / 14 |
| Direttive SDL built-in | **119 direttive** | 119 / 119 |
| Eventi lifecycle | 12 eventi (`StartRequest` → `EndRequest`) | 12 / 12 |
| Scalari built-in | 6 scalari (`Date`, `DateTime`, `DateTimeTz`, `DateTimeUtc`, `Upload`, `DateScalar` base) | 6 / 6 |
| Comandi CLI (`lighthouse:*`) | 16 comandi eseguibili + generatori base & stubs | 16 / 16 |
| Broadcaster Subscriptions | 4 driver (`reverb`, `pusher`, `echo`, `log`) | 4 / 4 |
| Moduli di Testing | 7 componenti principali | 7 / 7 |

**Legenda:** `[ ]` Da fare · `[x]` Completato e verificato con test

---

## Fase 0 — Fondamenta, Workspace & Integrazione Core Laravel Rust

- [x] **Setup Cargo Workspace** (`Cargo.toml` root + `crates/lighthouse` + `crates/lighthouse-macros`)
  - [x] Impostare `edition = "2024"`, `rust-version = "1.99"` e `#![forbid(unsafe_code)]`
  - [x] Configurare i lint di workspace allineati a `laravel-rust` (`missing_debug_implementations`, `missing_docs`, `clippy::all`)
  - [x] Configurare dipendenza `laravel-rust = "0.1.4"` da **crates.io** con `default-features = false` (integrazione pura tramite `laravel::foundation::ServiceProvider`, nessuna dipendenza esterna di package tooling)
  - [x] Definire feature flags modulari: `default = ["database"]`, `database`, `subscriptions`, `federation`, `defer`, `async-mutations`, `tracing`, `search`, `feature-flags`, `global-id`, `opentelemetry`, `full`
  - [x] Adottare la convenzione di **match esatto rigoroso** SDL ↔ Rust (nessuna conversione implicita `camelCase ↔ snake_case`; mapping esplicito tramite `@rename`)
- [x] **Configurazione tipizzata (`LighthouseConfig`)**
  - [x] Implementare `#[derive(Section)]` con parità completa su `config/lighthouse.php`: `route`, `schema_path`, `schema_cache`, `query_cache`, `namespaces`, `error_handlers`, `guards`, `pagination`, `order_by`, `where_conditions`, `batchload_relations`, `transactional_mutations`, `subscriptions`, `federation`, `tracing`, `security` (`max_query_complexity`, `max_query_depth`, `disable_introspection`), `debug`
  - [x] Supporto override da `.env` e da callback `with_config` dell'app
- [x] **Service Provider (`LighthouseServiceProvider`)**
  - [x] Implementare `laravel::foundation::ServiceProvider` (`config`, `register`, `boot`)
  - [x] Builder fluente per configurazione esplicita (`.schema(...)`, `.register_model::<M>()`, `.register_policy::<P>()`, `.register_directive::<D>()`, `.register_scalar::<S>()`, `.register_resolver(...)`)
  - [x] Auto-discovery opzionale tramite `inventory` per modelli, policy, resolver, scalari, validator, subscription e direttive
- [x] **Gerarchia Errori (`error.rs`)**
  - [x] Trait `ClientSafe` (`is_client_safe(&self) -> bool`, `get_category(&self) -> &str`, `extensions(&self)`)
  - [x] `LighthouseError` enum con `thiserror` e mapping verso tutti i tipi PHP: `DefinitionException`, `DirectiveException`, `SchemaSyntaxError`, `AuthenticationException`, `AuthorizationException`, `ValidationException`, `RateLimitException`, `ClientSafeModelNotFoundException`, `InvalidDriverException`
- [x] **Test Harness iniziale**
  - [x] Configurare suite di test con `#[laravel::test]` e SQLite in-memory
- [x] **Criterio di completamento Fase 0**: `cargo check --all-features` e `cargo test --no-default-features` passano con un `LighthouseServiceProvider` vuoto registrato su una `laravel::Application` di test.

---

## Milestone 0.5 — Vertical Slice / Spike ORM (`laravel::model 0.1.4`)

> Obiettivo: validare subito le API reali di `laravel-rust = "0.1.4"` (in particolare `#[model]`, `Query<M>`, relazioni e transazioni) con un percorso end-to-end minimo prima di costruire sopra tutte le 119 direttive.

- [x] **Mini-Core SDL & Esecuzione Pass-Through**
  - [x] Parsing SDL e query minimo con `apollo-compiler` (`1.33.1`, tipi oggetto + `Query` + argomenti base)
  - [x] Prototipo `ResolvedValue` ibrido (`Arc<dyn GraphQLObject>` + `Value`) e risoluzione campi con **match esatto rigoroso**
  - [x] Handler HTTP Axum minimo `POST /graphql` montato tramite `LighthouseServiceProvider`
- [x] **Spike Bridge `#[lighthouse::model]` + `@all` su SQLite**
  - [x] Prototipo `#[lighthouse::model]` sopra un `#[model]` reale di `laravel-rust 0.1.4`
  - [x] Prototipo esecuzione `@all` su query SQLite in-memory tramite `#[laravel::test]`
- [x] **Audit API reali `laravel::model 0.1.4` & Registro Adapter**
  - [x] Verificare capacità effettive di query builder dinamico, caricamento relazioni, `create!`/`update!`, transazioni e soft deletes in `0.1.4`
  - [x] Documentare eventuali gap della `0.1.4` e progettare i relativi adapter interni puliti in `lighthouse::orm`
- [x] **Criterio di completamento Milestone 0.5**: Una query GraphQL `POST /graphql` reale legge modelli `#[model]` da SQLite in-memory tramite `@all` in un `#[laravel::test]` e il report dei gap `0.1.4` è verificato.

---

## Fase 1 — Parser SDL, DocumentAST, Stitching & Schema Builder

- [x] **Sorgente Schema & Stitching**
  - [x] `SchemaSourceProvider` trait + implementazione file-system e in-memory
  - [x] `SchemaStitcher` con risoluzione ricorsiva `#import path/to/file.graphql` e glob `#import *.graphql`, con rilevamento cicli
  - [x] Macro opzionale `lighthouse::include_schema!("...")` (stitching, validazione sintattica a compile-time ed embedding dello schema nel binario unico)
  - [x] `resources/default-schema.graphql` embedded (scalari, direttive core, tipi base)
- [x] **AST Mutabile (`DocumentAST`)**
  - [x] Wrapper `apollo-compiler` (`1.33.1`) → `DocumentAST` mutabile CoW (`Node<T>::make_mut()`) su `ast::Document` / `Schema` (tipi, interfacce, union, enum, input, scalar, direttive, estensioni `extend type ...`)
  - [x] `ASTBuilder` (costruzione `DocumentAST` + esecuzione manipolatori AST)
  - [x] `ASTHelper` (ricerca direttive su nodi, estrazione argomenti direttiva, merge estensioni, ispezione tipi nullable/list)
  - [x] `TypeNodeConverter`, `ExecutableTypeNodeConverter`, `FallbackTypeNodeConverter`
  - [x] `ASTCache` (caching dello SDL espanso + metadati Lighthouse serializzati su `laravel::cache` o file locale, con invalidazione)
- [x] **Registry, Locator & Builder**
  - [x] `RootType` (`Query`, `Mutation`, `Subscription`)
  - [x] `TypeRegistry` (risoluzione tipi built-in, tipi SDL e tipi generati dinamicamente)
  - [x] `DirectiveLocator` (lookup direttive per nome SDL, supporto multi-istanza e priorità registrazione esplicita vs `inventory`)
  - [x] `SchemaBuilder` (assemblaggio `ExecutableSchema` da `DocumentAST` + `TypeRegistry` + `DirectiveLocator`)
  - [x] `SchemaValidator` (validazione spec GraphQL tramite `apollo-compiler` + regole Lighthouse su direttive, tipi mancanti, firme incompatibili)
  - [x] `SchemaPrinter` (esportazione SDL pulita tramite printer `apollo-compiler` + filtraggio estensioni Lighthouse)
- [x] **Contratti Manipolazione AST**
  - [x] `TypeManipulator`
  - [x] `TypeExtensionManipulator`
  - [x] `FieldManipulator`
  - [x] `ArgManipulator`
  - [x] `InputFieldManipulator`
- [x] **Criterio di completamento Fase 1**: Parsing di schemi multi-file con `#import`, manipolazione AST di test, caching `ASTCache`, `SchemaValidator` e `SchemaPrinter` coperti da unit test.

---

## Fase 2 — Execution Engine, Contratti Direttive, HTTP/Axum & Testing Base

- [x] **Motore di Esecuzione GraphQL Spec-Compliant**
  - [x] Esecuzione operazioni `query` e `mutation`
  - [x] Selezione operazione per `operationName`, variabili e default values, coercion input
  - [x] Aliases, Named Fragments, Inline Fragments (`... on Type`), `@include(if:)`, `@skip(if:)`
  - [x] Introspection completa (`__schema`, `__type`, `__typename`, rispetto di tipi nascosti/deprecati)
  - [x] Batched Queries (array JSON di operazioni `[{ query: ... }, { query: ... }]`)
- [x] **Contratti Direttive & Execution**
  - [x] `Directive` (base + definizione SDL)
  - [x] `FieldResolver` & `ProvidesResolver`
  - [x] `FieldMiddleware` (catena `NextField`)
  - [x] `TypeResolver` & `TypeMiddleware`
  - [x] `ArgDirective`, `ArgDirectiveForArray`
  - [x] `ArgTransformerDirective`, `ArgSanitizerDirective`, `ArgTraversalDirective`, `TransformArgsDirective`
  - [x] `ArgBuilderDirective`, `ArgResolver`, `SaveAwareArgResolver`, `PreSaveArgumentsAware`
  - [x] `FieldBuilderDirective`, `ComplexityResolverDirective`
- [x] **Modello Argomenti & Contesto**
  - [x] `ArgumentSet`, `Argument`, `NamedType`, `ListType`, `ArgumentSetFactory`, `ArgPartitioner`
  - [x] `ResolveInfo` (field name, selection set, path, variable values, `ArgumentSet`)
  - [x] `Resolved` & `ResolvedValue` ibrido (`Arc<dyn GraphQLObject>` tipizzato + `Value` dinamici, risoluzione sync/async uniforme con match esatto rigoroso dei nomi e supporto `@rename` in Fase 3)
  - [x] `GraphQLContext` trait, `HttpGraphQLContext`, `UserGraphQLContext`, `CreatesContext`, `ContextFactory`
  - [x] `SerializesContext` & `ContextSerializer`
  - [x] `ResolverProvider`
- [x] **Risposte & Error Handling**
  - [x] `SingleResponse` & `ExtensionsResponse` (`CreatesResponse`)
  - [x] Pipeline `ErrorHandler`, `ReportingErrorHandler`, `AlwaysReportingErrorHandler`, `ErrorPool`
  - [x] Formattazione errori GraphQL (`message`, `locations`, `path`, `extensions.category`, debug stack/trace controllato da config)
- [x] **Tutti i 12 Eventi Lifecycle (`laravel::event`)**
  - [x] `StartRequest`
  - [x] `StartOperationOrOperations`
  - [x] `StartExecution`
  - [x] `BuildSchemaString`
  - [x] `ManipulateAST`
  - [x] `RegisterDirectiveNamespaces`
  - [x] `ValidateSchema`
  - [x] `BuildExtensionsResponse`
  - [x] `ManipulateResult`
  - [x] `EndExecution`
  - [x] `EndOperationOrOperations`
  - [x] `EndRequest`
- [x] **HTTP Layer (`laravel::http` / Axum)**
  - [x] `GraphQLController` (POST JSON, POST multipart, GET query string)
  - [x] Registrazione automatica route configurabile (`POST/GET /graphql`)
  - [x] Middleware: `AcceptJson`, `AttemptAuthentication`, `EnsureXHR`, `LogGraphQLQueries`
- [x] **Suite di Testing Base**
  - [x] `MakesGraphQLRequests` su `laravel::Application` (`app.graphql(...)`, `app.multipart_graphql(...)`)
  - [x] Assertion su `TestResponse` (`assert_graphql_data`, `assert_graphql_error`, `assert_graphql_validation_error`, ecc.)
  - [x] `UsesTestSchema` & `TestSchemaProvider`
  - [x] `MocksResolvers`, `MockResolverService`, `MockableResolver` & direttiva `@mock`
  - [x] `RefreshesSchemaCache` & `RethrowingErrorHandler`
- [x] **Criterio di completamento Fase 2**: Query e mutation GraphQL complete eseguite via HTTP in `#[laravel::test]` con `@mock`, context, introspection e batched queries.

---

## Fase 3 — Scalari, Tipi Avanzati, Direttive Generali & Argomenti

- [x] **Scalari Built-in & Proc-Macro**
  - [x] Base `DateScalar` + scalari `Date`, `DateTime`, `DateTimeTz`, `DateTimeUtc` (interop con `laravel::time` / `jiff` / `chrono`)
  - [x] Scalare `Upload` + supporto spec **GraphQL Multipart Request** (`operations`, `map`, file parts)
  - [x] Direttiva `@upload` (salvataggio su `laravel::storage` / filesystem disk, path, visibility, public)
  - [x] Proc-macro `#[lighthouse::scalar]`, `#[lighthouse::enum_type]`, `#[lighthouse::resolver]`, `#[lighthouse::directive]`
- [x] **Direttive su Tipi, Campi & Namespace**
  - [x] `@scalar` (binding scalare custom)
  - [x] `@enum` + `LaravelEnumType` (mapping enum Rust su enum GraphQL con valori custom)
  - [x] `@interface` (type resolver per GraphQL `interface`)
  - [x] `@union` (type resolver per GraphQL `union`)
  - [x] `@field` (binding esplicito a funzione/resolver Rust)
  - [x] `@method` (invocazione metodo su tipo/modello parent)
  - [x] `@event` (dispatch automatico di un evento `laravel::event` dopo la risoluzione)
  - [x] `@namespace` & `@namespaced` (risoluzione prefissi/moduli configurabili)
  - [x] `@hide` & `@show` (visibilità condizionale campi/argomenti per environment o condizione)
- [x] **Deprecation & Client Directives**
  - [x] `@deprecated` (su campi, enum values, argomenti, input fields)
  - [x] `DetectDeprecatedUsage` & `DeprecatedUsage`
  - [x] `ClientDirective` (gestione e ispezione direttive client-side)
- [x] **Direttive di Trasformazione & Sanitizzazione Argomenti**
  - [x] `@trim` (rimozione whitespace su stringhe/array)
  - [x] `@sanitize` (sanitizzazione configurabile su stringhe)
  - [x] `@hash` (hashing tramite `laravel::hash`, es. bcrypt/argon2 su password)
  - [x] `@convertEmptyStringsToNull` (su argomento, input field o globale)
  - [x] `@rename` (rinomina campo di risposta o argomento)
  - [x] `@renameArgs` (rinomina argomenti secondo convenzione/mappa)
  - [x] `@drop` & `@dropArgs` (rimozione argomenti prima della persistenza/risoluzione)
  - [x] `@spread` (appiattimento argomenti di input object nell'oggetto padre)
  - [x] `@nest` (annidamento di un sottoinsieme di argomenti)
  - [x] `@inject` (iniezione valori da `GraphQLContext`, es. `user.id`, nell'input)
- [x] **Criterio di completamento Fase 3**: Tutti gli scalari e le direttive di trasformazione/risoluzione testati end-to-end, incluso upload multipart su storage temporaneo.

---

## Fase 4 — Sicurezza Query, Rate Limiting & Validazione

- [x] **Sicurezza Query**
  - [x] `ProvidesValidationRules`, `ProvidesCacheableValidationRules`
  - [x] `ValidationRulesProvider` & `CacheableValidationRulesProvider`
  - [x] Regola `max_query_depth`
  - [x] Regola `max_query_complexity` + direttiva `@complexity` (statica e custom resolver `ComplexityResolverDirective`)
  - [x] Regola `disable_introspection`
- [x] **Rate Limiting**
  - [x] Direttiva `@throttle` (named rate limiter o inline `maxAttempts`/`decayMinutes`, integrazione con `laravel::cache` / rate limiter)
  - [x] `RateLimitException` mappata in errore client-safe GraphQL
- [x] **Motore di Validazione (`laravel::validation`)**
  - [x] Trait `Validator` + proc-macro `#[lighthouse::validator]`
  - [x] `RulesGatherer`, `ArgumentValidation`, `ArgumentSetValidation`, `WithReferenceRule`
  - [x] Direttiva `@rules` (regole su argomento e input field, messaggi custom, attributi custom)
  - [x] Direttiva `@rulesForArray` (regole a livello di lista stessa, es. `min`, `max`, `distinct`)
  - [x] Direttiva `@validate` (abilita validazione ricorsiva su input/argomenti)
  - [x] Direttiva `@validator` (collega classe/struct `Validator` su campo o input type)
  - [x] `ValidationErrorHandler` (output strutturato in `extensions.validation` compatibile con Lighthouse)
  - [x] Supporto regole DB (`unique`, `exists`) e regole asincrone di `laravel::validation`
- [x] **Criterio di completamento Fase 4**: Test su profondità/complessità query, `@throttle` con mock clock di `laravel::testing`, e suite completa di validazione (`@rules`, `@rulesForArray`, `@validator`, `@validate`).

---

## Fase 5 — Bridge ORM (`laravel::model`), Query Directives & Filtri Base

- [x] **Bridge `#[lighthouse::model]` verso `laravel::model`**
  - [x] Trait `GraphQLModel` (nome tabella, chiave primaria, connection, colonne leggibili/scrivibili, colonne tipizzate, scopes, relazioni, timestamps, soft deletes)
  - [x] Proc-macro `#[lighthouse::model]` per generare automaticamente il bridge dai campi `#[model]` di `laravel-rust`
  - [x] `ModelRegistry` (mappatura nome modello ↔ `GraphQLModel`)
- [x] **Direttive Query Base**
  - [x] `@model` (binding esplicito tra type GraphQL e modello Rust)
  - [x] `@all` (lista completa, compatibile con builder/filter/order/scopes)
  - [x] `@find` (ricerca singolo record per argomenti univoci/ID, errore o null se non trovato)
  - [x] `@first` (primo record che soddisfa i filtri)
  - [x] `@count` (conteggio scalare con supporto filtri)
  - [x] `@aggregate` (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX` su colonna e funzione)
  - [x] `@limit` (argomento limite su query/relazioni)
  - [x] `@scope` (invocazione scope registrati sul modello, es. `#[lighthouse::scope]`)
  - [x] `@builder` (invocazione funzione Rust custom per estendere `Query<M>`)
  - [x] `@withoutGlobalScopes` (esclusione global scopes dal query builder)
- [x] **Model Binding (`@bind`)**
  - [x] `@bind` (`BindDirective`, `BindDefinition`, `ModelBinding`, `PendingBinding`)
  - [x] Validazione binding (`Bind/Validation/*`) e iniezione automatica dei modelli risolti
- [x] **Tutte le Direttive Filtro Base (`ArgBuilderDirective`)**
  - [x] `@eq`
  - [x] `@neq`
  - [x] `@in`
  - [x] `@notIn`
  - [x] `@like` (con template opzionale `%value%`)
  - [x] `@where` (operatore custom `=`, `!=`, `>`, `>=`, `<`, `<=`, `like`, clausola `clause`)
  - [x] `@whereKey` (filtro su chiave primaria del modello)
  - [x] `@whereBetween`
  - [x] `@whereNotBetween`
  - [x] `@whereNull`
  - [x] `@whereNotNull`
  - [x] `@whereJsonContains`
- [x] **Criterio di completamento Fase 5**: Test di integrazione SQLite per tutte le query base, `@bind` e tutte le 12 direttive filtro.

---

## Fase 6 — Relazioni, Prevenzione N+1 (BatchLoader) & Paginazione

- [x] **Infrastruttura Batching anti-N+1**
  - [x] `BatchLoaderRegistry` (per richiesta GraphQL, key deterministica per campo/argomenti/selezione)
  - [x] `RelationBatchLoader`
  - [x] `ModelsLoader` trait + implementazioni:
    - [x] `SimpleModelsLoader`
    - [x] `CountModelsLoader`
    - [x] `AggregateModelsLoader`
    - [x] `PaginatedModelsLoader`
- [x] **Tutte le Direttive Relazionali & Eager Loading**
  - [x] `@belongsTo`
  - [x] `@hasOne`
  - [x] `@hasMany` (con supporto `type: PAGINATOR | SIMPLE | CONNECTION`, `@where`, `@orderBy`, `@limit`)
  - [x] `@belongsToMany` (incl. accesso dati `pivot` e `edge`)
  - [x] `@hasOneThrough`
  - [x] `@hasManyThrough`
  - [x] `@morphTo`
  - [x] `@morphOne`
  - [x] `@morphMany`
  - [x] `@morphToMany`
  - [x] `@morphedByMany`
  - [x] `@with` (eager loading esplicito di relazioni prima della risoluzione)
  - [x] `@withCount` (eager loading conteggio relazioni)
  - [x] `@withRelation` (base/custom eager loading relazione)
  - [x] `@lazyLoad` (lazy eager loading dopo la risoluzione del modello)
- [x] **Paginazione Completa (`@paginate`)**
  - [x] `PaginationType`: `PAGINATOR`, `SIMPLE`, `CONNECTION`
  - [x] `PaginationManipulator` (generazione automatica in AST di `*Paginator`, `PaginatorInfo`, `*SimplePaginator`, `SimplePaginatorInfo`, `*Connection`, `*Edge`, `PageInfo`)
  - [x] `PaginatorField` & `SimplePaginatorField`
  - [x] `ConnectionField` & `Cursor` (encode/decode cursore Relay base64, `first`/`after`, `last`/`before`)
  - [x] `PaginationArgs` (`defaultCount`, `maxCount`)
  - [x] `ZeroPerPagePaginator` & `ZeroPerPageLengthAwarePaginator` (`first: 0` restituisce metadata `total` senza righe)
  - [x] Paginazione su root query, relazioni `@hasMany`/`@belongsToMany`/`@morphMany` e custom builder
- [x] **Criterio di completamento Fase 6**: Test di conteggio query SQL reali (verifica 2 query invece di N+1 su alberi annidati), test su tutte le 11 relazioni incluse polimorfiche e pivot, e test su tutti e 3 i tipi di paginazione.

---

## Fase 7 — Mutations ORM, Nested Mutations & Soft Deletes

- [x] **Direttive Mutation ORM**
  - [x] `@create` (`SaveModel`)
  - [x] `@createMany` (`ManyModelMutationDirective`)
  - [x] `@update` (`UpdateModel`)
  - [x] `@updateMany`
  - [x] `@upsert` (`UpsertModel`)
  - [x] `@upsertMany`
  - [x] `@delete` (`ModifyModelExistenceDirective`, supporto singolo ID o array di ID, `globalId`)
  - [x] `TransactionalMutations` (esecuzione atomica su transazione `laravel::db`, rollback automatico su errore in qualsiasi nested step)
- [x] **Nested Mutations (`Execution/Arguments`)**
  - [x] `ResolveNested` & `DelegatesPreSaveArguments`
  - [x] `NestedBelongsTo` (`create`, `update`, `upsert`, `connect`, `disconnect`, `delete`)
  - [x] `NestedOneToOne` (`create`, `update`, `upsert`, `delete`)
  - [x] `NestedOneToMany` (`create`, `update`, `upsert`, `delete`, `connect`, `disconnect`, `sync`)
  - [x] `NestedManyToMany` (`create`, `update`, `upsert`, `delete`, `connect`, `disconnect`, `sync`, `syncWithoutDetaching`, colonne pivot)
  - [x] `NestedMorphTo` (`connect`, `disconnect`)
- [x] **Soft Deletes**
  - [x] `@softDeletes` (aggiunge automaticamente argomento `trashed: Trashed` al campo)
  - [x] `@trashed` (filtro esplicito `WITH`, `WITHOUT`, `ONLY`)
  - [x] `@restore` (ripristino record soft-deleted)
  - [x] `@forceDelete` (eliminazione definitiva anche se soft-deleted)
- [x] **Criterio di completamento Fase 7**: Test transazionali (incluso rollback su fallimento nested), test per tutte le operazioni nested (`connect`/`sync`/`upsert`/pivot) e test ciclo completo soft-delete → restore → forceDelete.

---

## Fase 8 — Query Dinamiche: `@whereConditions` & `@orderBy`

- [x] **WhereConditions**
  - [x] `@whereConditions` (generazione dinamica input type `WhereConditions` nell'AST con `column`, `operator`, `value`, `AND`, `OR`, `HAS`)
  - [x] `@whereHasConditions` (filtraggio ricorsivo su relazioni `EXISTS` / `HAS` con `condition`, `operator`, `amount`)
  - [x] `WhereConditionsHandler`
  - [x] `Operator` trait + `SQLOperator` default (`EQ`, `NEQ`, `GT`, `GTE`, `LT`, `LTE`, `LIKE`, `NOT_LIKE`, `IN`, `NOT_IN`, `BETWEEN`, `NOT_BETWEEN`, `IS_NULL`, `IS_NOT_NULL`)
  - [x] Supporto `columns` allowlist e `columnsEnum` tipizzato nello schema
- [x] **OrderBy**
  - [x] `@orderBy` (generazione `OrderByClause` / `SortOrder` `ASC`/`DESC`)
  - [x] Supporto `columns`, `columnsEnum`, ordinamento per colonne di relazioni (`relations`), e ordinamento per aggregati (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`)
- [x] **Criterio di completamento Fase 8**: Test su alberi booleani complessi (`AND`/`OR`/`HAS` annidati), enum ristrette per sicurezza e ordinamento per relazioni/aggregati.

---

## Fase 9 — Autenticazione, Autorizzazione (`#[policy]`), Caching & CacheControl

- [x] **Autenticazione & Autorizzazione**
  - [x] `@guard` (selezione guard di autenticazione `laravel::auth`, enforcement utente autenticato)
  - [x] `@auth` (risoluzione diretta utente autenticato dal context)
  - [x] `@whereAuth` (filtraggio automatico query per utente corrente su colonna/relazione)
  - [x] Bridge verso `#[policy]` e `laravel::auth::Access`
  - [x] `@can` (policy su argomenti/modello caricato)
  - [x] `@canFind` (carica record tramite findArgs e verifica policy)
  - [x] `@canModel` (verifica policy a livello di classe/tipo modello senza istanza, es. `create`, `viewAny`)
  - [x] `@canQuery` (verifica policy filtrando la query stessa, es. `query`)
  - [x] `@canResolved` (verifica policy *dopo* la risoluzione del campo sul valore ottenuto)
  - [x] `@canRoot` (verifica policy sul `$root` parent)
  - [x] `AuthenticationErrorHandler` & `AuthorizationErrorHandler`
- [x] **Query & Field Caching (`laravel::cache`)**
  - [x] `CacheKeyAndTags` trait & `CacheKeyAndTagsGenerator`
  - [x] `QueryCache`
  - [x] `@cache` (`maxAge`, `private`, custom tags)
  - [x] `@cacheKey` (designazione campo chiave per il caching del tipo parent)
  - [x] `@clearCache` (invalidazione puntuale/tag dopo una mutation)
- [x] **HTTP Cache-Control**
  - [x] `CacheControl` collector per richiesta
  - [x] `@cacheControl` (`maxAge`, `scope: PUBLIC | PRIVATE`, `inheritMaxAge`)
  - [x] Calcolo del `maxAge` minimo e dello scope più restrittivo lungo l'albero di esecuzione + emissione header HTTP `Cache-Control`
- [x] **Criterio di completamento Fase 9**: Test per ogni direttiva `@can*` con policy Rust `#[policy]`, invalidazione `@clearCache`, isolamento cache `private` per utente e verifica header HTTP `Cache-Control`.

---

## Fase 10 — Subscriptions Real-Time, Async Mutations & `@defer`

- [x] **GraphQL Subscriptions (`subscriptions` feature)**
  - [x] Trait `GraphQLSubscription` (`authorize`, `filter`, `resolve`, `encode_topic`, `decode_topic`) + `#[lighthouse::subscription]`
  - [x] `NotFoundSubscription`
  - [x] Direttiva `@subscription` (collegamento campo `Subscription` a `GraphQLSubscription`)
  - [x] Direttiva `@broadcast` (trigger broadcast automatico dopo una mutation)
  - [x] `SubscriptionRegistry`, `SubscriptionResolverProvider`, `SubscriptionBroadcaster`
  - [x] `SubscriptionAuthorizer`, `SubscriptionGuard`, `SubscriptionController`, `SubscriptionRouter`
  - [x] `SubscriptionStorage` (Cache / Redis)
  - [x] `BroadcastDriverManager` & `BroadcastSubscriptionJob` (esecuzione su `laravel::queue`)
  - [x] `SubscriptionExceptionHandler` & iteratori batching
  - [x] Driver Broadcasters:
    - [x] **Laravel Reverb** (integrazione nativa `laravel::reverb` / WebSocket)
    - [x] **Pusher** (HTTP API compatibile)
    - [x] **Echo / SSE** (Server-Sent Events)
    - [x] **Log** (sviluppo locale)
  - [x] Testing helper `TestsSubscriptions`
- [x] **Async Mutations (`async-mutations` feature)**
  - [x] Direttiva `@async`
  - [x] `AsyncMutation` job su `laravel::queue` & `AsyncRoot`
- [x] **Incremental Delivery (`defer` feature)**
  - [x] Direttiva `@defer` (`DeferrableDirective`) & motore `Defer`
  - [x] `CanStreamResponse`, `ResponseStream`, `MemoryStream`
  - [x] Risposta HTTP streaming `multipart/mixed` secondo la spec GraphQL Incremental Delivery
- [x] **Criterio di completamento Fase 10**: Test end-to-end subscription con `TestsSubscriptions` e `laravel::reverb`, test `@async` con coda in-memory e test HTTP streaming `multipart/mixed` per `@defer`.

---

## Fase 11 — GlobalId (Relay), Apollo Federation v1/v2 & Integrazioni Ecosistema

- [x] **Relay Global Object Identification (`global-id` feature)**
  - [x] `GlobalId` trait & `Base64GlobalId` (`encode(type, id)` / `decode(global_id)`)
  - [x] `NodeRegistry`
  - [x] Direttiva `@globalId` (encoding output / decoding input su argomenti e campi)
  - [x] Direttiva `@node` (implementazione interfaccia `Node` e generazione/risoluzione query `node(id: ID!)`)
- [x] **Apollo Federation v1 & v2 (`federation` feature)**
  - [x] `ASTManipulator`, `FederationHelper`, `FederationPrinter`, `FederationSchemaValidator`
  - [x] Tipi di servizio: `_Service`, `_service { sdl }`, `_Any`, `_Entity`, query `_entities(representations: [_Any!]!)`
  - [x] `EntityResolverProvider` & `BatchedEntityResolver` (risoluzione batch di entità per chiave `@key`)
  - [x] Tutte le 12 direttive Federation:
    - [x] `@key`
    - [x] `@external`
    - [x] `@requires`
    - [x] `@provides`
    - [x] `@extends`
    - [x] `@shareable`
    - [x] `@inaccessible`
    - [x] `@override`
    - [x] `@tag`
    - [x] `@link`
    - [x] `@composeDirective`
    - [x] `@interfaceObject`
- [x] **Ricerca Full-Text (`search` feature → `laravel::search`)**
  - [x] Direttiva `@search` (ricerca su indice modello, compatibile con `@paginate`)
  - [x] Direttiva `@scoutBuilder` & `ScoutEnhancer`
- [x] **Feature Flags (`feature-flags` feature → `laravel::feature`)**
  - [x] Direttiva `@feature` (esposizione/gating condizionale di campi e tipi tramite `laravel::feature`)
- [x] **Tracing & Observability (`tracing` feature)**
  - [x] Direttiva `@tracing` & `TracingUtilities`
  - [x] Driver `ApolloTracing` (`extensions.tracing`)
  - [x] Driver `FederatedTracing` (`extensions.ftv1` protobuf base64 per Apollo Router)
  - [x] Integrazione nativa con `tracing` / OpenTelemetry di `laravel-rust`
- [x] **Criterio di completamento Fase 11**: Test compatibilità subgraph Apollo Federation (`_service`, `_entities` batched, tutte le 12 direttive), test Relay `node(id:)`, `@search`, `@feature` e verifica payload `tracing`/`ftv1`.

---

## Fase 12 — CLI (`laravel::console`), Documentazione & Audit Parità 100%

- [x] **Comandi Console (`laravel::console`)**
  - [x] Astrazione base generatori (`LighthouseGeneratorCommand`, `FieldGeneratorCommand`) + template `stubs/`
  - [x] `lighthouse:validate-schema`
  - [x] `lighthouse:print-schema` (con flag `--federation`, `--write`)
  - [x] `lighthouse:cache`
  - [x] `lighthouse:clear-cache`
  - [x] `lighthouse:clear-schema-cache`
  - [x] `lighthouse:clear-query-cache`
  - [x] `lighthouse:ide-helper` (generazione `schema-directives.graphql` e `_ide_helper`)
  - [x] `lighthouse:query`
  - [x] `lighthouse:mutation`
  - [x] `lighthouse:subscription`
  - [x] `lighthouse:field`
  - [x] `lighthouse:directive`
  - [x] `lighthouse:scalar`
  - [x] `lighthouse:interface`
  - [x] `lighthouse:union`
  - [x] `lighthouse:validator`
- [x] **Documentazione & Esempi**
  - [x] Documentazione in `docs/` (getting-started, schema, models, mutations, validation, auth, subscriptions, federation, testing) coerente con `laravel/rust-framework/docs/`
  - [x] Progetto esempio completo (`examples/blog-api`) con auth, paginazione, nested mutations, `@whereConditions` e subscriptions Reverb
- [x] **Benchmark & Audit Finale**
  - [x] Benchmark Criterion su parsing, AST cache hit, query N+1 batched e serializzazione
  - [x] Verifica 119/119 direttive nella Matrice di Parità qui sotto
  - [x] `cargo test --all-features` verde (SQLite in-memory di default) e verifica test Postgres/MySQL opt-in (`#[ignore]` con variabili d'ambiente dedicate, stile `laravel-rust`)
  - [x] `cargo test --no-default-features` verde
  - [x] `cargo clippy --all-targets --all-features -- -D warnings` zero warning
- [x] **Criterio di completamento Fase 12**: Release `v0.1.0` pronta, parità 100% verificata.

---

## Appendice — Matrice Completa di Parità Direttive (119 / 119)

> Elenco esaustivo di **tutte le 119 direttive concrete** presenti in `nuwave/lighthouse` (`src/Schema/Directives` e sottomoduli).

### 1. Query, Aggregati & Modelli (11)
- [x] `@model` (Fase 5)
- [x] `@all` (Fase 5)
- [x] `@find` (Fase 5)
- [x] `@first` (Fase 5)
- [x] `@count` (Fase 5)
- [x] `@aggregate` (Fase 5)
- [x] `@limit` (Fase 5)
- [x] `@scope` (Fase 5)
- [x] `@builder` (Fase 5)
- [x] `@withoutGlobalScopes` (Fase 5)
- [x] `@bind` (Fase 5)

### 2. Filtri Base & Condizioni Dinamiche (14)
- [x] `@eq` (Fase 5)
- [x] `@neq` (Fase 5)
- [x] `@in` (Fase 5)
- [x] `@notIn` (Fase 5)
- [x] `@like` (Fase 5)
- [x] `@where` (Fase 5)
- [x] `@whereKey` (Fase 5)
- [x] `@whereBetween` (Fase 5)
- [x] `@whereNotBetween` (Fase 5)
- [x] `@whereNull` (Fase 5)
- [x] `@whereNotNull` (Fase 5)
- [x] `@whereJsonContains` (Fase 5)
- [x] `@whereConditions` (Fase 8)
- [x] `@whereHasConditions` (Fase 8)

### 3. Ordinamento & Paginazione (2)
- [x] `@orderBy` (Fase 8)
- [x] `@paginate` (Fase 6)

### 4. Relazioni & Eager Loading (15)
- [x] `@belongsTo` (Fase 6)
- [x] `@hasOne` (Fase 6)
- [x] `@hasMany` (Fase 6)
- [x] `@belongsToMany` (Fase 6)
- [x] `@hasOneThrough` (Fase 6)
- [x] `@hasManyThrough` (Fase 6)
- [x] `@morphTo` (Fase 6)
- [x] `@morphOne` (Fase 6)
- [x] `@morphMany` (Fase 6)
- [x] `@morphToMany` (Fase 6)
- [x] `@morphedByMany` (Fase 6)
- [x] `@with` (Fase 6)
- [x] `@withCount` (Fase 6)
- [x] `@withRelation` (Fase 6)
- [x] `@lazyLoad` (Fase 6)

### 5. Mutations & Soft Deletes (11)
- [x] `@create` (Fase 7)
- [x] `@createMany` (Fase 7)
- [x] `@update` (Fase 7)
- [x] `@updateMany` (Fase 7)
- [x] `@upsert` (Fase 7)
- [x] `@upsertMany` (Fase 7)
- [x] `@delete` (Fase 7)
- [x] `@softDeletes` (Fase 7)
- [x] `@trashed` (Fase 7)
- [x] `@restore` (Fase 7)
- [x] `@forceDelete` (Fase 7)

### 6. Tipi, Risoluzione, Visibilità & File (12)
- [x] `@scalar` (Fase 3)
- [x] `@enum` (Fase 3)
- [x] `@interface` (Fase 3)
- [x] `@union` (Fase 3)
- [x] `@field` (Fase 3)
- [x] `@method` (Fase 3)
- [x] `@event` (Fase 3)
- [x] `@namespace` (Fase 3)
- [x] `@namespaced` (Fase 3)
- [x] `@hide` (Fase 3)
- [x] `@show` (Fase 3)
- [x] `@deprecated` (Fase 3)

### 7. Trasformazione & Manipolazione Argomenti (11)
- [x] `@trim` (Fase 3)
- [x] `@sanitize` (Fase 3)
- [x] `@hash` (Fase 3)
- [x] `@convertEmptyStringsToNull` (Fase 3)
- [x] `@rename` (Fase 3)
- [x] `@renameArgs` (Fase 3)
- [x] `@drop` (Fase 3)
- [x] `@dropArgs` (Fase 3)
- [x] `@spread` (Fase 3)
- [x] `@nest` (Fase 3)
- [x] `@inject` (Fase 3)

### 8. Upload, Validazione, Sicurezza & Rate Limiting (7)
- [x] `@upload` (Fase 3)
- [x] `@complexity` (Fase 4)
- [x] `@throttle` (Fase 4)
- [x] `@rules` (Fase 4)
- [x] `@rulesForArray` (Fase 4)
- [x] `@validate` (Fase 4)
- [x] `@validator` (Fase 4)

### 9. Autenticazione & Autorizzazione (9)
- [x] `@guard` (Fase 9)
- [x] `@auth` (Fase 9)
- [x] `@whereAuth` (Fase 9)
- [x] `@can` (Fase 9)
- [x] `@canFind` (Fase 9)
- [x] `@canModel` (Fase 9)
- [x] `@canQuery` (Fase 9)
- [x] `@canResolved` (Fase 9)
- [x] `@canRoot` (Fase 9)

### 10. Caching, Subscriptions, Async & Defer (8)
- [x] `@cache` (Fase 9)
- [x] `@cacheKey` (Fase 9)
- [x] `@clearCache` (Fase 9)
- [x] `@cacheControl` (Fase 9)
- [x] `@subscription` (Fase 10)
- [x] `@broadcast` (Fase 10)
- [x] `@async` (Fase 10)
- [x] `@defer` (Fase 10)

### 11. GlobalId, Federation, Search, Feature Flags, Tracing & Testing (19)
- [x] `@globalId` (Fase 11)
- [x] `@node` (Fase 11)
- [x] `@key` (Fase 11)
- [x] `@external` (Fase 11)
- [x] `@requires` (Fase 11)
- [x] `@provides` (Fase 11)
- [x] `@extends` (Fase 11)
- [x] `@shareable` (Fase 11)
- [x] `@inaccessible` (Fase 11)
- [x] `@override` (Fase 11)
- [x] `@tag` (Fase 11)
- [x] `@link` (Fase 11)
- [x] `@composeDirective` (Fase 11)
- [x] `@interfaceObject` (Fase 11)
- [x] `@search` (Fase 11)
- [x] `@scoutBuilder` (Fase 11)
- [x] `@feature` (Fase 11)
- [x] `@tracing` (Fase 11)
- [x] `@mock` (Fase 2)
