use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Expr, Field, Fields, GenericArgument, ItemStruct, Lit, LitBool, LitStr, Meta, PathArguments, Result, Token, Type};

#[derive(Default)]
struct ModelArgs {
    name: Option<LitStr>,
    soft_deletes: Option<LitStr>,
    timestamps: Option<LitBool>,
    connection: Option<LitStr>,
}

impl Parse for ModelArgs {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let mut args = Self::default();
        if input.is_empty() {
            return Ok(args);
        }

        for meta in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            match meta {
                Meta::NameValue(nv) if nv.path.is_ident("name") => {
                    args.name = Some(extract_str(&nv.value, "name")?);
                }
                Meta::NameValue(nv) if nv.path.is_ident("soft_deletes") => {
                    args.soft_deletes = Some(extract_str(&nv.value, "soft_deletes")?);
                }
                Meta::Path(path) if path.is_ident("soft_deletes") => {
                    args.soft_deletes = Some(LitStr::new("deleted_at", path.span()));
                }
                Meta::NameValue(nv) if nv.path.is_ident("connection") => {
                    args.connection = Some(extract_str(&nv.value, "connection")?);
                }
                Meta::NameValue(nv) if nv.path.is_ident("timestamps") => {
                    args.timestamps = Some(extract_bool(&nv.value, "timestamps")?);
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "expected `name = \"...\"`, `soft_deletes`, `soft_deletes = \"...\"`, `timestamps = true|false`, or `connection = \"...\"`",
                    ));
                }
            }
        }
        Ok(args)
    }
}

fn extract_str(expr: &Expr, key: &str) -> Result<LitStr> {
    if let Expr::Lit(expr_lit) = expr
        && let Lit::Str(lit) = &expr_lit.lit
    {
        return Ok(lit.clone());
    }
    Err(syn::Error::new_spanned(
        expr,
        format!("`{key}` must be a string literal"),
    ))
}

fn extract_bool(expr: &Expr, key: &str) -> Result<LitBool> {
    if let Expr::Lit(expr_lit) = expr
        && let Lit::Bool(lit) = &expr_lit.lit
    {
        return Ok(lit.clone());
    }
    Err(syn::Error::new_spanned(
        expr,
        format!("`{key}` must be a boolean literal"),
    ))
}

struct ExtractedRelation {
    name: LitStr,
    kind_variant: &'static str,
    target: LitStr,
}

const RELATION_ATTR_KINDS: &[(&str, &str)] = &[
    ("belongs_to", "BelongsTo"),
    ("has_one", "HasOne"),
    ("has_many", "HasMany"),
    ("belongs_to_many", "BelongsToMany"),
    ("has_one_through", "HasOneThrough"),
    ("has_many_through", "HasManyThrough"),
    ("morph_to", "MorphTo"),
    ("morph_one", "MorphOne"),
    ("morph_many", "MorphMany"),
    ("morph_to_many", "MorphToMany"),
    ("morphed_by_many", "MorphedByMany"),
];

const RELATION_TYPE_KINDS: &[(&str, &str)] = &[
    ("BelongsTo", "BelongsTo"),
    ("HasOne", "HasOne"),
    ("HasMany", "HasMany"),
    ("BelongsToMany", "BelongsToMany"),
    ("HasOneThrough", "HasOneThrough"),
    ("HasManyThrough", "HasManyThrough"),
    ("MorphTo", "MorphTo"),
    ("MorphOne", "MorphOne"),
    ("MorphMany", "MorphMany"),
    ("MorphToMany", "MorphToMany"),
    ("MorphedByMany", "MorphedByMany"),
];

fn last_segment(ty: &Type) -> Option<&syn::PathSegment> {
    match ty {
        Type::Path(tp) => tp.path.segments.last(),
        Type::Group(g) => last_segment(&g.elem),
        _ => None,
    }
}

fn unwrap_option(ty: &Type) -> &Type {
    if let Some(seg) = last_segment(ty)
        && seg.ident == "Option"
        && let PathArguments::AngleBracketed(args) = &seg.arguments
        && let Some(GenericArgument::Type(inner)) = args.args.first()
    {
        return inner;
    }
    ty
}

fn first_generic_target(ty: &Type) -> Option<String> {
    let seg = last_segment(ty)?;
    let PathArguments::AngleBracketed(args) = &seg.arguments else {
        return None;
    };
    let GenericArgument::Type(first_arg) = args.args.first()? else {
        return None;
    };
    let unwrapped = unwrap_option(first_arg);
    last_segment(unwrapped).map(|s| s.ident.unraw().to_string())
}

fn detect_relation(field: &Field) -> Option<ExtractedRelation> {
    let field_ident = field.ident.as_ref()?;
    let field_name = field_ident.unraw().to_string();

    // Check relation attributes first (present when `#[lighthouse::model]` is placed above `#[model]`).
    let attr_kind = field.attrs.iter().find_map(|attr| {
        RELATION_ATTR_KINDS
            .iter()
            .find(|(attr_name, _)| attr.path().is_ident(attr_name))
            .map(|(_, variant)| *variant)
    });

    // Also inspect field type (`BelongsTo<T>`, `HasMany<T>`, etc.), which remains intact
    // whether `#[lighthouse::model]` is placed above OR below `#[model]`.
    let unwrapped_ty = unwrap_option(&field.ty);
    let ty_seg = last_segment(unwrapped_ty);
    let type_kind = ty_seg.and_then(|seg| {
        let ident_str = seg.ident.to_string();
        RELATION_TYPE_KINDS
            .iter()
            .find(|(ty_name, _)| *ty_name == ident_str)
            .map(|(_, variant)| *variant)
    });

    let kind_variant = attr_kind.or(type_kind)?;
    let target_name = first_generic_target(unwrapped_ty).unwrap_or_else(|| "Unknown".to_owned());

    Some(ExtractedRelation {
        name: LitStr::new(&field_name, field_ident.span()),
        kind_variant,
        target: LitStr::new(&target_name, field.ty.span()),
    })
}

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let args: ModelArgs = syn::parse2(args)?;
    let item: ItemStruct = syn::parse2(input)?;

    let ident = &item.ident;
    let model_name = args
        .name
        .unwrap_or_else(|| LitStr::new(&ident.to_string(), ident.span()));

    let soft_delete_expr = match args.soft_deletes {
        Some(col) => quote!(::core::option::Option::Some(#col)),
        None => quote!(::core::option::Option::None),
    };

    let connection_method = args.connection.map(|conn| {
        quote! {
            fn connection_name() -> ::core::option::Option<&'static str> {
                ::core::option::Option::Some(#conn)
            }
        }
    });

    let timestamps_method = args.timestamps.map(|ts| {
        quote! {
            fn has_timestamps() -> bool {
                #ts
            }
        }
    });

    let mut relation_entries = Vec::new();
    if let Fields::Named(named) = &item.fields {
        for field in &named.named {
            if let Some(rel) = detect_relation(field) {
                let rel_name = rel.name;
                let rel_kind = format_ident!("{}", rel.kind_variant);
                let rel_target = rel.target;
                relation_entries.push(quote! {
                    ::lighthouse::orm::RelationDescriptor {
                        name: #rel_name,
                        kind: ::lighthouse::orm::RelationKind::#rel_kind,
                        target: #rel_target,
                    }
                });
            }
        }
    }

    let relations_method = if relation_entries.is_empty() {
        None
    } else {
        Some(quote! {
            fn relations() -> ::std::vec::Vec<::lighthouse::orm::RelationDescriptor> {
                ::std::vec![#(#relation_entries),*]
            }
        })
    };

    Ok(quote! {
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

            #connection_method

            #relations_method

            #timestamps_method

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
    })
}
