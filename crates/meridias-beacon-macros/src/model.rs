use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Expr, Field, Fields, GenericArgument, ItemStruct, Lit, LitBool, LitStr, Meta, PathArguments,
    Result, Token, Type,
};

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

fn extract_str_list(expr: &Expr, key: &str) -> Result<Vec<LitStr>> {
    let Expr::Array(arr) = expr else {
        return Err(syn::Error::new_spanned(
            expr,
            format!("`{key}` must be an array of string literals (e.g. `[\"role\", \"created_at\"]`)"),
        ));
    };
    let mut out = Vec::with_capacity(arr.elems.len());
    for elem in &arr.elems {
        out.push(extract_str(elem, key)?);
    }
    Ok(out)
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

#[derive(Default)]
struct RelationOverrides {
    target: Option<LitStr>,
    foreign_key: Option<LitStr>,
    owner_key: Option<LitStr>,
    local_key: Option<LitStr>,
    pivot_table: Option<LitStr>,
    foreign_pivot_key: Option<LitStr>,
    related_pivot_key: Option<LitStr>,
    pivot_columns: Vec<LitStr>,
    through_table: Option<LitStr>,
    first_key: Option<LitStr>,
    second_key: Option<LitStr>,
    second_local_key: Option<LitStr>,
    morph_name: Option<LitStr>,
    morph_type: Option<LitStr>,
    morph_id: Option<LitStr>,
}

struct ExtractedRelation {
    name: LitStr,
    kind_variant: &'static str,
    target: LitStr,
    overrides: RelationOverrides,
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

fn is_integer_type(ty: &Type) -> bool {
    let inner = unwrap_option(ty);
    let Some(seg) = last_segment(inner) else {
        return false;
    };
    matches!(
        seg.ident.to_string().as_str(),
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128" | "usize"
    )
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

fn parse_laravel_relation_attr(
    attr: &syn::Attribute,
    kind_variant: &str,
    overrides: &mut RelationOverrides,
) -> Result<()> {
    if !matches!(attr.meta, Meta::List(_)) {
        return Ok(());
    }

    let is_morph_path_kind = matches!(
        kind_variant,
        "MorphOne" | "MorphMany" | "MorphToMany" | "MorphedByMany"
    );

    attr.parse_nested_meta(|meta| {
        let key = meta
            .path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();

        // Leading path argument such as `#[morph_many(Comment::commentable)]` or
        // `#[has_many_through(Project::environments, Environment::deployments)]`.
        if !meta.input.peek(Token![=]) && !meta.input.peek(syn::token::Paren) {
            if is_morph_path_kind
                && overrides.morph_name.is_none()
                && let Some(last) = meta.path.segments.last()
            {
                let morph = last.ident.unraw().to_string();
                overrides.morph_name = Some(LitStr::new(&morph, last.ident.span()));
            }
            return Ok(());
        }

        if meta.path.is_ident("of_many") && meta.input.peek(syn::token::Paren) {
            let content;
            syn::parenthesized!(content in meta.input);
            let _: TokenStream = content.parse()?;
            return Ok(());
        }

        if matches!(key.as_str(), "latest_of_many" | "oldest_of_many" | "filter") {
            if meta.input.peek(Token![=]) {
                let _expr: Expr = meta.value()?.parse()?;
            }
            return Ok(());
        }

        if meta.input.peek(Token![=]) {
            let expr: Expr = meta.value()?.parse()?;
            if let Expr::Lit(el) = &expr
                && let Lit::Str(lit) = &el.lit
            {
                match key.as_str() {
                    "foreign_key" => overrides.foreign_key.get_or_insert_with(|| lit.clone()),
                    "owner_key" => overrides.owner_key.get_or_insert_with(|| lit.clone()),
                    "local_key" => overrides.local_key.get_or_insert_with(|| lit.clone()),
                    "table" => overrides.pivot_table.get_or_insert_with(|| lit.clone()),
                    "foreign_join_key" => {
                        overrides.foreign_pivot_key.get_or_insert_with(|| lit.clone())
                    }
                    "related_join_key" => {
                        overrides.related_pivot_key.get_or_insert_with(|| lit.clone())
                    }
                    _ => return Ok(()),
                };
            }
        }

        Ok(())
    })
}

fn parse_beacon_relation_meta(
    meta: Meta,
    overrides: &mut RelationOverrides,
) -> Result<()> {
    let Meta::NameValue(nv) = meta else {
        return Err(syn::Error::new_spanned(
            meta,
            "expected key = value inside `#[meridias_beacon(relation(...))]`",
        ));
    };
    let key = nv
        .path
        .get_ident()
        .map(ToString::to_string)
        .unwrap_or_default();

    match key.as_str() {
        "target" => overrides.target = Some(extract_str(&nv.value, "target")?),
        "foreign_key" => overrides.foreign_key = Some(extract_str(&nv.value, "foreign_key")?),
        "owner_key" => overrides.owner_key = Some(extract_str(&nv.value, "owner_key")?),
        "local_key" => overrides.local_key = Some(extract_str(&nv.value, "local_key")?),
        "pivot_table" | "table" => {
            overrides.pivot_table = Some(extract_str(&nv.value, &key)?)
        }
        "foreign_pivot_key" => {
            overrides.foreign_pivot_key = Some(extract_str(&nv.value, "foreign_pivot_key")?)
        }
        "related_pivot_key" => {
            overrides.related_pivot_key = Some(extract_str(&nv.value, "related_pivot_key")?)
        }
        "pivot_columns" => {
            overrides.pivot_columns = extract_str_list(&nv.value, "pivot_columns")?;
        }
        "through" | "through_table" => {
            overrides.through_table = Some(extract_str(&nv.value, &key)?);
        }
        "first_key" => overrides.first_key = Some(extract_str(&nv.value, "first_key")?),
        "second_key" => overrides.second_key = Some(extract_str(&nv.value, "second_key")?),
        "second_local_key" => {
            overrides.second_local_key = Some(extract_str(&nv.value, "second_local_key")?)
        }
        "morph_name" => overrides.morph_name = Some(extract_str(&nv.value, "morph_name")?),
        "morph_type" => overrides.morph_type = Some(extract_str(&nv.value, "morph_type")?),
        "morph_id" => overrides.morph_id = Some(extract_str(&nv.value, "morph_id")?),
        _ => {
            return Err(syn::Error::new_spanned(
                &nv.path,
                format!("unknown `#[meridias_beacon(relation(...))]` option `{key}`"),
            ));
        }
    }
    Ok(())
}

fn take_beacon_relation_attrs(
    field: &mut Field,
    overrides: &mut RelationOverrides,
) -> Result<bool> {
    let mut saw_beacon_relation = false;
    let mut retained = Vec::with_capacity(field.attrs.len());

    for attr in field.attrs.drain(..) {
        if attr.path().is_ident("meridias_beacon") {
            let nested = attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
            for item in nested {
                match item {
                    Meta::List(list) if list.path.is_ident("relation") => {
                        saw_beacon_relation = true;
                        let rel_metas = list
                            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
                        for rel_meta in rel_metas {
                            parse_beacon_relation_meta(rel_meta, overrides)?;
                        }
                    }
                    other => {
                        return Err(syn::Error::new_spanned(
                            other,
                            "expected `#[meridias_beacon(relation(...))]`",
                        ));
                    }
                }
            }
        } else {
            retained.push(attr);
        }
    }

    field.attrs = retained;
    Ok(saw_beacon_relation)
}

fn detect_relation(field: &mut Field) -> Result<Option<ExtractedRelation>> {
    let Some(field_ident) = field.ident.clone() else {
        return Ok(None);
    };
    let field_name = field_ident.unraw().to_string();

    let mut overrides = RelationOverrides::default();

    // Check relation attributes first (present when `#[meridias_beacon::model]` is placed above `#[model]`),
    // keeping them intact so `#[model]` still sees them on expansion.
    let mut attr_kind: Option<&'static str> = None;
    for attr in &field.attrs {
        if let Some((_, variant)) = RELATION_ATTR_KINDS
            .iter()
            .find(|(attr_name, _)| attr.path().is_ident(attr_name))
        {
            attr_kind = Some(*variant);
            parse_laravel_relation_attr(attr, variant, &mut overrides)?;
            break;
        }
    }

    // Parse and strip any `#[meridias_beacon(relation(...))]` helper attribute.
    let saw_lh_rel = take_beacon_relation_attrs(field, &mut overrides)?;

    // Also inspect field type (`BelongsTo<T>`, `HasMany<T>`, etc.), which remains intact
    // whether `#[meridias_beacon::model]` is placed above OR below `#[model]`.
    let unwrapped_ty = unwrap_option(&field.ty);
    let ty_seg = last_segment(unwrapped_ty);
    let type_kind = ty_seg.and_then(|seg| {
        let ident_str = seg.ident.to_string();
        RELATION_TYPE_KINDS
            .iter()
            .find(|(ty_name, _)| *ty_name == ident_str)
            .map(|(_, variant)| *variant)
    });

    let Some(kind_variant) = attr_kind.or(type_kind) else {
        if saw_lh_rel {
            return Err(syn::Error::new_spanned(
                &field.ty,
                "`#[meridias_beacon(relation(...))]` requires a Laravel relation field (e.g. `BelongsTo<T>`, `HasMany<T>`, `MorphMany<T>`)",
            ));
        }
        return Ok(None);
    };

    let target = if let Some(explicit) = overrides.target.clone() {
        explicit
    } else if kind_variant == "MorphTo" {
        LitStr::new("", field.ty.span())
    } else {
        let inferred = first_generic_target(unwrapped_ty).unwrap_or_else(|| "Unknown".to_owned());
        LitStr::new(&inferred, field.ty.span())
    };

    Ok(Some(ExtractedRelation {
        name: LitStr::new(&field_name, field_ident.span()),
        kind_variant,
        target,
        overrides,
    }))
}

fn build_relation_spec_expr(rel: &ExtractedRelation) -> TokenStream {
    let rel_name = &rel.name;
    let rel_kind = format_ident!("{}", rel.kind_variant);
    let rel_target = &rel.target;
    let ov = &rel.overrides;

    let mut expr = quote! {
        ::meridias_beacon::orm::RelationSpec::new(
            #rel_name,
            ::meridias_beacon::orm::RelationKind::#rel_kind,
            #rel_target,
        )
    };

    if let Some(v) = &ov.foreign_key {
        expr = quote!(#expr.with_foreign_key(#v));
    }
    if let Some(v) = &ov.owner_key {
        expr = quote!(#expr.with_owner_key(#v));
    }
    if let Some(v) = &ov.local_key {
        expr = quote!(#expr.with_local_key(#v));
    }
    if let Some(v) = &ov.pivot_table {
        expr = quote!(#expr.with_pivot_table(#v));
    }
    if let Some(v) = &ov.foreign_pivot_key {
        expr = quote!(#expr.with_foreign_pivot_key(#v));
    }
    if let Some(v) = &ov.related_pivot_key {
        expr = quote!(#expr.with_related_pivot_key(#v));
    }
    if !ov.pivot_columns.is_empty() {
        let cols = &ov.pivot_columns;
        expr = quote!(#expr.with_pivot_columns([#(#cols),*]));
    }
    if let Some(v) = &ov.through_table {
        expr = quote!(#expr.with_through_table(#v));
    }
    if let Some(v) = &ov.first_key {
        expr = quote!(#expr.with_first_key(#v));
    }
    if let Some(v) = &ov.second_key {
        expr = quote!(#expr.with_second_key(#v));
    }
    if let Some(v) = &ov.second_local_key {
        expr = quote!(#expr.with_second_local_key(#v));
    }
    if let Some(v) = &ov.morph_name {
        expr = quote!(#expr.with_morph_name(#v));
    }
    if let Some(v) = &ov.morph_type {
        expr = quote!(#expr.with_morph_type(#v));
    }
    if let Some(v) = &ov.morph_id {
        expr = quote!(#expr.with_morph_id(#v));
    }

    expr
}

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let args: ModelArgs = syn::parse2(args)?;
    let mut item: ItemStruct = syn::parse2(input)?;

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

    let mut extracted_relations = Vec::new();
    let mut integer_field_names = Vec::new();
    if let Fields::Named(named) = &mut item.fields {
        for field in &mut named.named {
            if let Some(field_ident) = &field.ident
                && is_integer_type(&field.ty)
            {
                integer_field_names.push(field_ident.unraw().to_string());
            }
            if let Some(rel) = detect_relation(field)? {
                extracted_relations.push(rel);
            }
        }
    }

    let has_integer_key_method = if integer_field_names.is_empty() {
        quote! {
            fn has_integer_key() -> bool {
                false
            }
        }
    } else {
        quote! {
            fn has_integer_key() -> bool {
                let pk = Self::primary_key();
                let field_name = <Self as ::laravel::model::Model>::META
                    .columns
                    .iter()
                    .find(|c| c.name == pk)
                    .map_or(pk, |c| c.field);
                matches!(field_name, #(#integer_field_names)|*)
            }
        }
    };

    let (relations_method, relation_specs_method) = if extracted_relations.is_empty() {
        (None, None)
    } else {
        let descriptor_entries: Vec<TokenStream> = extracted_relations
            .iter()
            .map(|rel| {
                let rel_name = &rel.name;
                let rel_kind = format_ident!("{}", rel.kind_variant);
                let rel_target = &rel.target;
                quote! {
                    ::meridias_beacon::orm::RelationDescriptor {
                        name: #rel_name,
                        kind: ::meridias_beacon::orm::RelationKind::#rel_kind,
                        target: #rel_target,
                    }
                }
            })
            .collect();

        let spec_entries: Vec<TokenStream> = extracted_relations
            .iter()
            .map(build_relation_spec_expr)
            .collect();

        (
            Some(quote! {
                fn relations() -> ::std::vec::Vec<::meridias_beacon::orm::RelationDescriptor> {
                    ::std::vec![#(#descriptor_entries),*]
                }
            }),
            Some(quote! {
                fn relation_specs() -> ::std::vec::Vec<::meridias_beacon::orm::RelationSpec> {
                    ::std::vec![#(#spec_entries),*]
                }
            }),
        )
    };

    Ok(quote! {
        #item

        impl ::meridias_beacon::execution::GraphQLObject for #ident {
            fn type_name(&self) -> &str {
                #model_name
            }

            fn resolve_field(
                &self,
                field_name: &str,
            ) -> ::meridias_beacon::Result<::core::option::Option<::meridias_beacon::execution::ResolvedValue>> {
                ::meridias_beacon::orm::resolve_model_column(self, field_name)
            }

            fn as_any(&self) -> &dyn ::core::any::Any {
                self
            }
        }

        impl ::meridias_beacon::orm::GraphQLModel for #ident {
            fn model_name() -> &'static str {
                #model_name
            }

            #has_integer_key_method

            #connection_method

            #relations_method

            #relation_specs_method

            #timestamps_method

            fn soft_delete_column() -> ::core::option::Option<&'static str> {
                #soft_delete_expr
            }
        }

        impl ::meridias_beacon::provider::RegisteredModel for #ident {
            fn model_name() -> &'static str {
                #model_name
            }

            fn model_metadata(
            ) -> ::core::option::Option<
                ::std::sync::Arc<dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync>,
            > {
                ::core::option::Option::Some(::std::sync::Arc::new(
                    ::meridias_beacon::orm::ErasedModelHandle::of::<Self>(),
                ))
            }
        }

        ::meridias_beacon::__inventory::submit! {
            ::meridias_beacon::provider::ModelRegistration {
                name: #model_name,
                metadata: <#ident as ::meridias_beacon::provider::RegisteredModel>::model_metadata,
            }
        }
    })
}
