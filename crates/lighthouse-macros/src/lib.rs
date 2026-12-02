#![forbid(unsafe_code)]
//! Procedural macros for `lighthouse`.

mod directive;
mod enum_type;
mod include_schema;
mod resolver;
mod scalar;

use proc_macro::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Expr, ItemStruct, Lit, LitStr, Meta, Token, parse_macro_input};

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

#[derive(Default)]
struct ModelArgs {
    name: Option<LitStr>,
    soft_deletes: Option<LitStr>,
}

impl Parse for ModelArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut args = Self::default();
        if input.is_empty() {
            return Ok(args);
        }

        for meta in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            match meta {
                Meta::NameValue(nv) if nv.path.is_ident("name") => {
                    let syn::Expr::Lit(expr_lit) = &nv.value else {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "`name` must be a string literal",
                        ));
                    };
                    let syn::Lit::Str(lit) = &expr_lit.lit else {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "`name` must be a string literal",
                        ));
                    };
                    args.name = Some(lit.clone());
                }
                Meta::NameValue(nv) if nv.path.is_ident("soft_deletes") => {
                    let syn::Expr::Lit(expr_lit) = &nv.value else {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "`soft_deletes` must be a string literal",
                        ));
                    };
                    let syn::Lit::Str(lit) = &expr_lit.lit else {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "`soft_deletes` must be a string literal",
                        ));
                    };
                    args.soft_deletes = Some(lit.clone());
                }
                Meta::Path(path) if path.is_ident("soft_deletes") => {
                    args.soft_deletes = Some(LitStr::new("deleted_at", path.span()));
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "expected `name = \"...\"`, `soft_deletes`, or `soft_deletes = \"...\"`",
                    ));
                }
            }
        }
        Ok(args)
    }
}

/// Exposes a `#[laravel::model::model]` struct to `lighthouse` as a [`GraphQLObject`],
/// [`GraphQLModel`], and `inventory`-discovered [`RegisteredModel`].
///
/// Can be placed either above or below `#[model]`:
/// ```rust,ignore
/// #[model]
/// #[lighthouse::model]
/// pub struct Post {
///     pub id: i64,
///     pub title: String,
/// }
/// ```
///
/// Optional arguments:
/// - `name = "CustomGraphQLName"`: override the exact GraphQL type/model name (defaults to struct name).
/// - `soft_deletes` or `soft_deletes = "deleted_at"`: configure the soft-delete column adapter.
#[proc_macro_attribute]
pub fn model(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as ModelArgs);
    let item = parse_macro_input!(input as ItemStruct);

    let ident = &item.ident;
    let model_name = args
        .name
        .unwrap_or_else(|| LitStr::new(&ident.to_string(), ident.span()));
    let soft_delete_expr = match args.soft_deletes {
        Some(col) => quote!(::core::option::Option::Some(#col)),
        None => quote!(::core::option::Option::None),
    };

    quote! {
        #item

        impl ::lighthouse::execution::GraphQLObject for #ident {
            fn type_name(&self) -> &str {
                #model_name
            }

            fn resolve_field(
                &self,
                field_name: &str,
            ) -> ::lighthouse::Result<::core::option::Option<::lighthouse::execution::ResolvedValue>> {
                ::lighthouse::orm::resolve_model_column(self, field_name)
            }

            fn as_any(&self) -> &dyn ::core::any::Any {
                self
            }
        }

        impl ::lighthouse::orm::GraphQLModel for #ident {
            fn model_name() -> &'static str {
                #model_name
            }

            fn soft_delete_column() -> ::core::option::Option<&'static str> {
                #soft_delete_expr
            }
        }

        impl ::lighthouse::provider::RegisteredModel for #ident {
            fn model_name() -> &'static str {
                #model_name
            }

            fn model_metadata(
            ) -> ::core::option::Option<
                ::std::sync::Arc<dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync>,
            > {
                ::core::option::Option::Some(::std::sync::Arc::new(
                    ::lighthouse::orm::ErasedModelHandle::of::<Self>(),
                ))
            }
        }

        ::lighthouse::__inventory::submit! {
            ::lighthouse::provider::ModelRegistration {
                name: #model_name,
                metadata: <#ident as ::lighthouse::provider::RegisteredModel>::model_metadata,
            }
        }
    }
    .into()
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

/// Registers a custom [`GraphQLScalar`](::lighthouse::scalars::GraphQLScalar) struct
/// as a [`RegisteredScalar`](::lighthouse::provider::RegisteredScalar) and submits it to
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

/// Implements [`GraphQLEnum`](::lighthouse::scalars::GraphQLEnum) on a Rust `enum`
/// and submits an [`EnumRegistration`](::lighthouse::scalars::EnumRegistration) to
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
/// and submits a [`ResolverRegistration`](::lighthouse::provider::ResolverRegistration)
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
/// [`RegisteredDirective`](::lighthouse::provider::RegisteredDirective) and submits a
/// [`DirectiveRegistration`](::lighthouse::provider::DirectiveRegistration) to
/// `inventory` auto-discovery.
///
/// If the struct implements [`FieldMiddleware`](::lighthouse::directives::FieldMiddleware),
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
