#![forbid(unsafe_code)]
//! Procedural macros for `lighthouse`.

mod include_schema;

use proc_macro::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{ItemStruct, LitStr, Meta, Token, parse_macro_input};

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
