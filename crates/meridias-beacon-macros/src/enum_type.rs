use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, Fields, ItemEnum, Lit, LitStr, Meta, Result, Token, UnOp};

#[derive(Default)]
struct VariantGraphqlArgs {
    name: Option<LitStr>,
    value: Option<Expr>,
}

impl Parse for VariantGraphqlArgs {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let mut args = Self::default();
        if input.is_empty() {
            return Ok(args);
        }

        for meta in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            match meta {
                Meta::NameValue(nv) if nv.path.is_ident("name") => {
                    args.name = Some(crate::extract_lit_str(&nv.value)?);
                }
                Meta::NameValue(nv) if nv.path.is_ident("value") => {
                    args.value = Some(nv.value.clone());
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "expected `name = \"...\"` or `value = ...`",
                    ));
                }
            }
        }

        Ok(args)
    }
}

fn value_expr_to_json_tokens(expr: &Expr) -> Result<TokenStream> {
    match expr {
        Expr::Lit(expr_lit) => match &expr_lit.lit {
            Lit::Str(s) => Ok(quote!(::serde_json::Value::from(#s))),
            Lit::Int(i) => Ok(quote!(::serde_json::json!(#i))),
            Lit::Float(f) => Ok(quote!(::serde_json::json!(#f))),
            Lit::Bool(b) => Ok(quote!(::serde_json::Value::Bool(#b))),
            other => Err(syn::Error::new_spanned(
                other,
                "`value` must be a string, integer, float, or boolean literal",
            )),
        },
        Expr::Unary(unary) if matches!(unary.op, UnOp::Neg(_)) => match &*unary.expr {
            Expr::Lit(expr_lit) if matches!(expr_lit.lit, Lit::Int(_) | Lit::Float(_)) => {
                Ok(quote!(::serde_json::json!(#expr)))
            }
            _ => Err(syn::Error::new_spanned(
                expr,
                "`value` must be a string, integer, float, or boolean literal",
            )),
        },
        _ => Err(syn::Error::new_spanned(
            expr,
            "`value` must be a string, integer, float, or boolean literal",
        )),
    }
}

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let name = crate::parse_optional_name_attr(args)?;
    let mut item: ItemEnum = syn::parse2(input)?;

    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[meridias_beacon::enum_type] does not support generic enums",
        ));
    }

    let ident = &item.ident;
    let enum_name = name.unwrap_or_else(|| LitStr::new(&ident.to_string(), ident.span()));

    let mut gql_names = Vec::with_capacity(item.variants.len());
    let mut value_exprs = Vec::with_capacity(item.variants.len());
    let mut first_unit_variant: Option<syn::Ident> = None;

    for variant in &mut item.variants {
        if first_unit_variant.is_none() && matches!(variant.fields, Fields::Unit) {
            first_unit_variant = Some(variant.ident.clone());
        }

        let mut variant_args = VariantGraphqlArgs::default();
        let mut retained_attrs = Vec::with_capacity(variant.attrs.len());

        for attr in variant.attrs.drain(..) {
            if attr.path().is_ident("graphql") {
                let parsed: VariantGraphqlArgs = attr.parse_args()?;
                if let Some(vname) = parsed.name {
                    variant_args.name = Some(vname);
                }
                if let Some(vval) = parsed.value {
                    variant_args.value = Some(vval);
                }
            } else {
                retained_attrs.push(attr);
            }
        }
        variant.attrs = retained_attrs;

        let gql_name = variant_args
            .name
            .unwrap_or_else(|| LitStr::new(&variant.ident.to_string(), variant.ident.span()));
        let value_tokens = match &variant_args.value {
            Some(expr) => value_expr_to_json_tokens(expr)?,
            None => quote!(::serde_json::Value::from(#gql_name)),
        };

        gql_names.push(gql_name);
        value_exprs.push(value_tokens);
    }

    let factory_body = match first_unit_variant {
        Some(unit_ident) => quote!(::std::sync::Arc::new(#ident::#unit_ident)),
        None => quote! {
            let mut enum_type = ::meridias_beacon::scalars::LaravelEnumType::new(#enum_name);
            #(
                enum_type = enum_type.variant(#gql_names, #value_exprs);
            )*
            ::std::sync::Arc::new(enum_type)
        },
    };

    Ok(quote! {
        #item

        impl ::meridias_beacon::scalars::GraphQLEnum for #ident {
            fn name(&self) -> &str {
                #enum_name
            }

            fn variants(&self) -> &[::meridias_beacon::scalars::EnumVariantMeta] {
                static VARIANTS: ::std::sync::OnceLock<
                    ::std::vec::Vec<::meridias_beacon::scalars::EnumVariantMeta>,
                > = ::std::sync::OnceLock::new();
                VARIANTS
                    .get_or_init(|| {
                        ::std::vec![
                            #(
                                ::meridias_beacon::scalars::EnumVariantMeta {
                                    graphql_name: ::std::string::ToString::to_string(#gql_names),
                                    value: #value_exprs,
                                },
                            )*
                        ]
                    })
                    .as_slice()
            }
        }

        ::meridias_beacon::__inventory::submit! {
            ::meridias_beacon::scalars::EnumRegistration {
                name: #enum_name,
                factory: || {
                    #factory_body
                },
            }
        }
    })
}
