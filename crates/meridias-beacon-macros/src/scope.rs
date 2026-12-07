use proc_macro2::{Group, TokenStream, TokenTree};
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, FnArg, ImplItem, ItemFn, ItemImpl, Lit, LitStr, Meta, Result, Token, Type};

#[derive(Default)]
struct ScopeArgs {
    model: Option<Type>,
    name: Option<LitStr>,
    global: bool,
}

impl Parse for ScopeArgs {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let mut args = Self::default();
        if input.is_empty() {
            return Ok(args);
        }

        for meta in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            match meta {
                Meta::NameValue(nv) if nv.path.is_ident("model") => {
                    let ty: Type = match &nv.value {
                        Expr::Path(ep) => Type::Path(syn::TypePath {
                            qself: ep.qself.clone(),
                            path: ep.path.clone(),
                        }),
                        Expr::Lit(el) => {
                            if let Lit::Str(lit) = &el.lit {
                                syn::parse_str::<Type>(&lit.value())?
                            } else {
                                return Err(syn::Error::new_spanned(
                                    &nv.value,
                                    "`model` must be a model type path (e.g. `model = Post`)",
                                ));
                            }
                        }
                        other => {
                            return Err(syn::Error::new_spanned(
                                other,
                                "`model` must be a model type path (e.g. `model = Post`)",
                            ));
                        }
                    };
                    args.model = Some(ty);
                }
                Meta::NameValue(nv) if nv.path.is_ident("name") => {
                    args.name = Some(crate::extract_lit_str(&nv.value)?);
                }
                Meta::Path(path) if path.is_ident("global") => {
                    args.global = true;
                }
                Meta::NameValue(nv) if nv.path.is_ident("global") => {
                    if let Expr::Lit(el) = &nv.value
                        && let Lit::Bool(b) = &el.lit
                    {
                        args.global = b.value;
                    } else {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "`global` must be a boolean literal or flag",
                        ));
                    }
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "expected `model = ModelType`, `name = \"...\"`, or `global`",
                    ));
                }
            }
        }

        Ok(args)
    }
}

fn last_path_ident(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(tp) => tp.path.segments.last().map(|s| s.ident.to_string()),
        Type::Group(g) => last_path_ident(&g.elem),
        _ => None,
    }
}

fn replace_self_ident(tokens: TokenStream, replacement: &Type) -> TokenStream {
    tokens
        .into_iter()
        .map(|tt| match tt {
            TokenTree::Ident(id) if id == "Self" => quote!(#replacement),
            TokenTree::Group(g) => {
                let mut rebuilt =
                    Group::new(g.delimiter(), replace_self_ident(g.stream(), replacement));
                rebuilt.set_span(g.span());
                TokenTree::Group(rebuilt).into()
            }
            other => TokenStream::from(other),
        })
        .collect()
}

fn build_scope_submission(
    model_ty: &Type,
    fn_path: &TokenStream,
    scope_name: &LitStr,
    global: bool,
    inputs: &Punctuated<FnArg, Token![,]>,
) -> Result<TokenStream> {
    let mut param_types = Vec::with_capacity(inputs.len());
    for arg in inputs {
        match arg {
            FnArg::Receiver(recv) => {
                return Err(syn::Error::new_spanned(
                    recv,
                    "#[meridias_beacon::scope] functions must not take `self`",
                ));
            }
            FnArg::Typed(pat_ty) => param_types.push((*pat_ty.ty).clone()),
        }
    }

    match (global, param_types.as_slice()) {
        (true, [_query_ty]) => Ok(quote! {
            ::meridias_beacon::__inventory::submit! {
                ::meridias_beacon::orm::GlobalScopeRegistration {
                    model_name: <#model_ty as ::meridias_beacon::orm::GraphQLModel>::model_name,
                    name: #scope_name,
                    apply: |__builder| {
                        ::meridias_beacon::orm::apply_erased_global_scope::<#model_ty>(
                            __builder,
                            #fn_path,
                        )
                    },
                }
            }
        }),
        (true, _) => Err(syn::Error::new_spanned(
            inputs,
            "#[meridias_beacon::scope(global)] requires exactly 1 parameter `(query: Builder<Model>)`",
        )),
        (false, [_query_ty]) => Ok(quote! {
            ::meridias_beacon::__inventory::submit! {
                ::meridias_beacon::orm::ScopeRegistration {
                    model_name: <#model_ty as ::meridias_beacon::orm::GraphQLModel>::model_name,
                    name: #scope_name,
                    accepts_arg: false,
                    apply: |__builder, __arg| {
                        ::meridias_beacon::orm::apply_erased_scope::<#model_ty>(
                            __builder,
                            __arg,
                            #fn_path,
                        )
                    },
                }
            }
        }),
        (false, [query_ty, arg_ty]) => {
            if last_path_ident(arg_ty).as_deref() == Some("Value") {
                Ok(quote! {
                    ::meridias_beacon::__inventory::submit! {
                        ::meridias_beacon::orm::ScopeRegistration {
                            model_name: <#model_ty as ::meridias_beacon::orm::GraphQLModel>::model_name,
                            name: #scope_name,
                            accepts_arg: true,
                            apply: |__builder, __arg| {
                                ::meridias_beacon::orm::apply_erased_arg_scope::<#model_ty>(
                                    __builder,
                                    __arg,
                                    #fn_path,
                                )
                            },
                        }
                    }
                })
            } else {
                let resolved_query_ty = replace_self_ident(quote!(#query_ty), model_ty);
                let resolved_arg_ty = replace_self_ident(quote!(#arg_ty), model_ty);
                Ok(quote! {
                    ::meridias_beacon::__inventory::submit! {
                        ::meridias_beacon::orm::ScopeRegistration {
                            model_name: <#model_ty as ::meridias_beacon::orm::GraphQLModel>::model_name,
                            name: #scope_name,
                            accepts_arg: true,
                            apply: |__builder, __arg| {
                                let __typed_builder = __builder
                                    .downcast::<#resolved_query_ty>()
                                    .map_err(|_| {
                                        ::meridias_beacon::MeridiasBeaconError::Execution(::std::format!(
                                            "Argument scope builder type mismatch for model `{}`.",
                                            <#model_ty as ::meridias_beacon::orm::GraphQLModel>::model_name()
                                        ))
                                    })?;
                                let __typed_arg: #resolved_arg_ty = ::serde_json::from_value(
                                    __arg.unwrap_or(::serde_json::Value::Null),
                                )?;
                                ::core::result::Result::Ok(::std::boxed::Box::new(
                                    (#fn_path)(*__typed_builder, __typed_arg),
                                ))
                            },
                        }
                    }
                })
            }
        }
        (false, _) => Err(syn::Error::new_spanned(
            inputs,
            "#[meridias_beacon::scope] requires `(query: Builder<Model>)` or `(query: Builder<Model>, arg: serde_json::Value)`",
        )),
    }
}

pub(crate) fn expand_scope(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let args: ScopeArgs = syn::parse2(args)?;
    let item: ItemFn = syn::parse2(input)?;

    let Some(model_ty) = args.model else {
        return Err(syn::Error::new_spanned(
            &item.sig.ident,
            "standalone #[meridias_beacon::scope(model = ModelType)] requires `model = ModelType` (or wrap the `impl ModelType` block in `#[meridias_beacon::scopes]`)",
        ));
    };

    let fn_ident = &item.sig.ident;
    let scope_name = args
        .name
        .unwrap_or_else(|| LitStr::new(&fn_ident.to_string(), fn_ident.span()));
    let fn_path = quote!(#fn_ident);

    let submission = build_scope_submission(
        &model_ty,
        &fn_path,
        &scope_name,
        args.global,
        &item.sig.inputs,
    )?;

    Ok(quote! {
        #item
        #submission
    })
}

fn is_scope_attr(attr: &syn::Attribute) -> bool {
    let path = attr.path();
    if path.is_ident("scope") {
        return true;
    }
    let mut segs = path.segments.iter();
    matches!(
        (segs.next(), segs.next(), segs.next()),
        (Some(first), Some(second), None) if first.ident == "meridias_beacon" && second.ident == "scope"
    )
}

pub(crate) fn expand_scopes(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    if !args.is_empty() {
        return Err(syn::Error::new_spanned(
            args,
            "#[meridias_beacon::scopes] does not take any arguments",
        ));
    }

    let mut item: ItemImpl = syn::parse2(input)?;
    if item.trait_.is_some() {
        return Err(syn::Error::new_spanned(
            &item,
            "#[meridias_beacon::scopes] must be placed on an inherent `impl Model { ... }` block",
        ));
    }

    let self_ty = (*item.self_ty).clone();
    let mut submissions = Vec::new();

    for impl_item in &mut item.items {
        let ImplItem::Fn(method) = impl_item else {
            continue;
        };

        let mut scope_attr_args: Option<ScopeArgs> = None;
        let mut retained_attrs = Vec::with_capacity(method.attrs.len());

        for attr in method.attrs.drain(..) {
            if is_scope_attr(&attr) {
                if scope_attr_args.is_some() {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "duplicate #[scope] attribute on method",
                    ));
                }
                let parsed = match &attr.meta {
                    Meta::Path(_) => ScopeArgs::default(),
                    Meta::List(list) => syn::parse2::<ScopeArgs>(list.tokens.clone())?,
                    Meta::NameValue(_) => {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "expected `#[scope]` or `#[scope(name = \"...\", global)]`",
                        ));
                    }
                };
                scope_attr_args = Some(parsed);
            } else {
                retained_attrs.push(attr);
            }
        }
        method.attrs = retained_attrs;

        let Some(scope_args) = scope_attr_args else {
            continue;
        };

        let model_ty = scope_args.model.unwrap_or_else(|| self_ty.clone());
        let method_ident = &method.sig.ident;
        let scope_name = scope_args
            .name
            .unwrap_or_else(|| LitStr::new(&method_ident.to_string(), method_ident.span()));
        let fn_path = quote!(<#self_ty>::#method_ident);

        submissions.push(build_scope_submission(
            &model_ty,
            &fn_path,
            &scope_name,
            scope_args.global,
            &method.sig.inputs,
        )?);
    }

    Ok(quote! {
        #item
        #(#submissions)*
    })
}
