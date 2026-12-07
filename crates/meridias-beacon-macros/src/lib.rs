#![forbid(unsafe_code)]
//! Procedural macros for `meridias-beacon`.

mod directive;
mod enum_type;
mod include_schema;
mod model;
mod policy;
mod resolver;
mod scalar;
mod scope;
mod subscription;
mod validator;

use proc_macro::TokenStream;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, Lit, LitStr, Meta, Token, parse_macro_input};

pub(crate) fn extract_lit_str(expr: &Expr) -> syn::Result<LitStr> {
    if let Expr::Lit(expr_lit) = expr
        && let Lit::Str(lit) = &expr_lit.lit
    {
        return Ok(lit.clone());
    }
    Err(syn::Error::new_spanned(expr, "`name` must be a string literal"))
}

pub(crate) fn parse_optional_name_attr(input: proc_macro2::TokenStream) -> syn::Result<Option<LitStr>> {
    struct OptionalName(Option<LitStr>);
    impl Parse for OptionalName {
        fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
            let mut name = None;
            if input.is_empty() {
                return Ok(Self(name));
            }
            for meta in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
                match meta {
                    Meta::NameValue(nv) if nv.path.is_ident("name") => {
                        name = Some(extract_lit_str(&nv.value)?);
                    }
                    other => {
                        return Err(syn::Error::new_spanned(other, "expected `name = \"...\"`"));
                    }
                }
            }
            Ok(Self(name))
        }
    }
    syn::parse2::<OptionalName>(input).map(|v| v.0)
}

/// Exposes a `#[laravel::model::model]` struct to `meridias_beacon` as a `GraphQLObject`,
/// `GraphQLModel`, and `inventory`-discovered `RegisteredModel`.
///
/// Can be placed either above or below `#[model]`:
/// ```rust,ignore
/// #[model]
/// #[meridias_beacon::model]
/// pub struct Post {
///     pub id: i64,
///     pub title: String,
/// }
/// ```
///
/// Optional arguments:
/// - `name = "CustomGraphQLName"`: override the exact GraphQL type/model name (defaults to struct name).
/// - `soft_deletes` or `soft_deletes = "deleted_at"`: configure the soft-delete column adapter.
/// - `timestamps = true|false`: override `GraphQLModel::has_timestamps`.
/// - `connection = "analytics"`: override `GraphQLModel::connection_name`.
#[proc_macro_attribute]
pub fn model(args: TokenStream, input: TokenStream) -> TokenStream {
    match model::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Registers a standalone ORM query scope function (`fn(Builder<M>) -> Builder<M>` or
/// `fn(Builder<M>, serde_json::Value) -> Builder<M>`) for `inventory` auto-discovery.
///
/// Arguments:
/// - `model = ModelType` (required on standalone functions)
/// - `name = "customScope"` (optional; defaults to the exact function name)
/// - `global` (optional flag to register as a `GlobalScopeRegistration`)
#[proc_macro_attribute]
pub fn scope(args: TokenStream, input: TokenStream) -> TokenStream {
    match scope::expand_scope(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Processes `#[scope]` / `#[scope(name = "...", global)]` methods inside an inherent
/// `impl Model { ... }` block and submits `ScopeRegistration` / `GlobalScopeRegistration`
/// entries to `inventory` auto-discovery.
#[proc_macro_attribute]
pub fn scopes(args: TokenStream, input: TokenStream) -> TokenStream {
    match scope::expand_scopes(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Stitches and validates a GraphQL schema at compile time, resolving `#import`
/// directives relative to `CARGO_MANIFEST_DIR` and embedding the final SDL as `&'static str`.
///
/// Supports recursive `#import path/to/file.graphql` and glob `#import *.graphql`
/// directives with deterministic sorted ordering, diamond import deduplication, and
/// cycle detection. Also emits `include_bytes!` tracking constants for every resolved
/// schema file so Cargo recompiles when any imported `.graphql` file changes.
#[proc_macro]
pub fn include_schema(input: TokenStream) -> TokenStream {
    let path_lit = parse_macro_input!(input as LitStr);
    match include_schema::expand(path_lit) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Registers a custom `meridias_beacon::scalars::GraphQLScalar` struct
/// as a `meridias_beacon::provider::RegisteredScalar` and submits it to
/// `inventory` auto-discovery.
///
/// Optional arguments:
/// - `name = "CustomScalar"`: override the GraphQL scalar name (defaults to the struct name).
#[proc_macro_attribute]
pub fn scalar(args: TokenStream, input: TokenStream) -> TokenStream {
    match scalar::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Implements `meridias_beacon::scalars::GraphQLEnum` on a Rust `enum`
/// and submits an `meridias_beacon::scalars::EnumRegistration` to
/// `inventory` auto-discovery.
///
/// Optional arguments:
/// - `name = "CustomEnum"`: override the GraphQL enum type name (defaults to the enum name).
/// - Per-variant `#[graphql(name = "GQL_NAME", value = "...")]`: customize the GraphQL member
///   name and/or underlying internal value.
#[proc_macro_attribute]
pub fn enum_type(args: TokenStream, input: TokenStream) -> TokenStream {
    match enum_type::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Wraps an `async fn` field resolver (accepting `()`, `(args)`, or `(root, args, ctx)`)
/// and submits a `meridias_beacon::provider::ResolverRegistration`
/// to `inventory` auto-discovery.
///
/// Optional arguments:
/// - `name = "Query.fieldName"`: override the resolver key (defaults to the exact function name).
#[proc_macro_attribute]
pub fn resolver(args: TokenStream, input: TokenStream) -> TokenStream {
    match resolver::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Registers a custom SDL directive struct as a
/// `meridias_beacon::provider::RegisteredDirective` and submits a
/// `meridias_beacon::provider::DirectiveRegistration` to
/// `inventory` auto-discovery.
///
/// If the struct implements `meridias_beacon::directives::FieldMiddleware`,
/// its instance is automatically attached as directive metadata for runtime field execution.
///
/// Optional arguments:
/// - `name = "customName"`: override the directive name without leading `@` (defaults to the
///   lowerCamelCase struct name with any trailing `Directive` suffix stripped).
#[proc_macro_attribute]
pub fn directive(args: TokenStream, input: TokenStream) -> TokenStream {
    match directive::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Registers a `meridias_beacon::validation::Validator` struct as a
/// `meridias_beacon::validation::RegisteredValidator` and submits a
/// `meridias_beacon::provider::ValidatorRegistration` to
/// `inventory` auto-discovery.
///
/// Optional arguments:
/// - `name = "CustomValidator"`: override the validator name referenced by `@validator(class: "...")`
///   (defaults to the exact struct name).
#[proc_macro_attribute]
pub fn validator(args: TokenStream, input: TokenStream) -> TokenStream {
    match validator::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Bridges an inherent `#[laravel::auth::policy]` `impl` block to `meridias_beacon`'s
/// `GraphQLPolicy`, `RegisteredPolicy`, and `inventory` auto-discovery.
///
/// Compatible above or below `#[laravel::auth::policy]`.
///
/// Optional arguments:
/// - `name = "CustomPolicy"`: override the registered policy name (defaults to the struct name).
/// - `model = "Post"`: override the associated GraphQL/ORM model name (defaults to stripping a trailing `"Policy"` suffix).
#[proc_macro_attribute]
pub fn policy(args: TokenStream, input: TokenStream) -> TokenStream {
    match policy::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Registers a `meridias_beacon::subscriptions::GraphQLSubscription`
/// struct as a `meridias_beacon::subscriptions::RegisteredSubscription`
/// and submits a `meridias_beacon::provider::SubscriptionRegistration`
/// to `inventory` auto-discovery.
///
/// Optional arguments:
/// - `name = "postUpdated"`: override the registered subscription name (defaults to the exact struct name).
#[proc_macro_attribute]
pub fn subscription(args: TokenStream, input: TokenStream) -> TokenStream {
    match subscription::expand(args.into(), input.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}
