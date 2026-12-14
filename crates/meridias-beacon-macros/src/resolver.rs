use proc_macro2::TokenStream;
use quote::quote;
use syn::{FnArg, ItemFn, LitStr, ReturnType, Result, Type};

fn last_path_ident(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(tp) => tp.path.segments.last().map(|s| s.ident.to_string()),
        Type::Group(g) => last_path_ident(&g.elem),
        _ => None,
    }
}

fn build_root_arg(ty: &Type) -> TokenStream {
    let inner = match ty {
        Type::Reference(tr) => &*tr.elem,
        other => other,
    };
    if last_path_ident(inner).as_deref() == Some("ResolvedValue") {
        quote! {
            let __root = ::meridias_beacon::execution::ResolvedValue::Null;
        }
    } else {
        quote! {
            let __root = ::serde_json::Value::Null;
        }
    }
}

fn pass_expr(ty: &Type, ident: TokenStream) -> TokenStream {
    if matches!(ty, Type::Reference(_)) {
        quote!(&#ident)
    } else {
        ident
    }
}

fn build_args_binding(ty: &Type) -> TokenStream {
    match ty {
        Type::Reference(tr) => {
            let inner = &tr.elem;
            quote! {
                let __args: #inner = ::serde_json::from_value(__raw_args)?;
            }
        }
        _ => quote! {
            let __args: #ty = ::serde_json::from_value(__raw_args)?;
        },
    }
}

fn build_field_root_arg(ty: &Type) -> TokenStream {
    let inner = match ty {
        Type::Reference(tr) => &*tr.elem,
        other => other,
    };
    match last_path_ident(inner).as_deref() {
        Some("ResolvedValue") => quote! {
            let __root = __raw_root;
        },
        Some("Value" | "JsonValue") => quote! {
            let __root = __raw_root.into_scalar_json();
        },
        _ => quote! {
            let __root: #inner = ::serde_json::from_value(__raw_root.into_scalar_json())?;
        },
    }
}

fn build_field_ctx_arg(ty: &Type) -> (TokenStream, TokenStream) {
    match ty {
        Type::Reference(tr) if matches!(&*tr.elem, Type::TraitObject(_)) => {
            (quote!(), quote!(__info.context.as_ref()))
        }
        Type::Reference(tr) if last_path_ident(&tr.elem).as_deref() == Some("Arc") => {
            (quote!(), quote!(&__info.context))
        }
        other if last_path_ident(other).as_deref() == Some("Arc") => {
            (quote!(), quote!(__info.context))
        }
        _ => (build_ctx_binding(ty), quote!(__ctx)),
    }
}

fn is_result_return(output: &ReturnType) -> bool {
    match output {
        ReturnType::Default => false,
        ReturnType::Type(_, ty) => last_path_ident(ty).as_deref() == Some("Result"),
    }
}

fn build_ctx_binding(ty: &Type) -> TokenStream {
    let is_arc = match ty {
        Type::Reference(tr) => last_path_ident(&tr.elem).as_deref() == Some("Arc"),
        other => last_path_ident(other).as_deref() == Some("Arc"),
    };

    if is_arc {
        quote! {
            let __ctx: ::std::sync::Arc<dyn ::meridias_beacon::execution::GraphQLContext> =
                ::std::sync::Arc::new(::meridias_beacon::execution::UserGraphQLContext::new());
        }
    } else {
        quote! {
            let __ctx = ::meridias_beacon::execution::UserGraphQLContext::new();
        }
    }
}

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let name = crate::parse_optional_name_attr(args)?;
    let item: ItemFn = syn::parse2(input)?;

    if item.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            item.sig.fn_token,
            "#[meridias_beacon::resolver] requires an `async fn`",
        ));
    }

    if item.sig.generics.type_params().next().is_some()
        || item.sig.generics.const_params().next().is_some()
    {
        return Err(syn::Error::new_spanned(
            &item.sig.generics,
            "#[meridias_beacon::resolver] does not support generic type or const parameters",
        ));
    }

    let fn_ident = &item.sig.ident;
    let resolver_name = name.unwrap_or_else(|| LitStr::new(&fn_ident.to_string(), fn_ident.span()));

    let mut param_types = Vec::with_capacity(item.sig.inputs.len());
    for arg in &item.sig.inputs {
        match arg {
            FnArg::Receiver(recv) => {
                return Err(syn::Error::new_spanned(
                    recv,
                    "#[meridias_beacon::resolver] must be placed on a free `async fn`, not a method",
                ));
            }
            FnArg::Typed(pat_ty) => param_types.push((*pat_ty.ty).clone()),
        }
    }

    let (bindings, call_expr) = match param_types.as_slice() {
        [] => (quote!(), quote!(#fn_ident().await)),
        [args_ty] => {
            let bind_args = build_args_binding(args_ty);
            let pass_args = pass_expr(args_ty, quote!(__args));
            (bind_args, quote!(#fn_ident(#pass_args).await))
        }
        [root_ty, args_ty, ctx_ty] => {
            let bind_root = build_root_arg(root_ty);
            let bind_args = build_args_binding(args_ty);
            let bind_ctx = build_ctx_binding(ctx_ty);
            let pass_root = pass_expr(root_ty, quote!(__root));
            let pass_args = pass_expr(args_ty, quote!(__args));
            let pass_ctx = pass_expr(ctx_ty, quote!(__ctx));
            (
                quote! {
                    #bind_root
                    #bind_args
                    #bind_ctx
                },
                quote!(#fn_ident(#pass_root, #pass_args, #pass_ctx).await),
            )
        }
        _ => {
            return Err(syn::Error::new_spanned(
                &item.sig.inputs,
                "#[meridias_beacon::resolver] supports `()`, `(args)`, or `(root, args, ctx)` parameters",
            ));
        }
    };

    let body = match &item.sig.output {
        ReturnType::Default => quote! {
            #bindings
            #call_expr;
            ::meridias_beacon::Result::Ok(::serde_json::Value::Null)
        },
        ReturnType::Type(_, _) if is_result_return(&item.sig.output) => quote! {
            #bindings
            let __out = #call_expr?;
            ::meridias_beacon::Result::Ok(::serde_json::to_value(__out)?)
        },
        ReturnType::Type(_, _) => quote! {
            #bindings
            let __out = #call_expr;
            ::meridias_beacon::Result::Ok(::serde_json::to_value(__out)?)
        },
    };

    let extra_field_resolver = if let [root_ty, args_ty, ctx_ty] = param_types.as_slice() {
        let bind_root = build_field_root_arg(root_ty);
        let bind_args = build_args_binding(args_ty);
        let (bind_ctx, pass_ctx) = build_field_ctx_arg(ctx_ty);
        let pass_root = pass_expr(root_ty, quote!(__root));
        let pass_args = pass_expr(args_ty, quote!(__args));
        let field_call = quote!(#fn_ident(#pass_root, #pass_args, #pass_ctx).await);
        let field_body = match &item.sig.output {
            ReturnType::Default => quote! {
                #bind_root
                #bind_args
                #bind_ctx
                #field_call;
                ::meridias_beacon::Result::Ok(::meridias_beacon::execution::ResolvedValue::Null)
            },
            ReturnType::Type(_, _) if is_result_return(&item.sig.output) => quote! {
                #bind_root
                #bind_args
                #bind_ctx
                let __out = #field_call?;
                ::meridias_beacon::Result::Ok(
                    ::meridias_beacon::execution::ResolvedValue::from_json(::serde_json::to_value(__out)?)
                )
            },
            ReturnType::Type(_, _) => quote! {
                #bind_root
                #bind_args
                #bind_ctx
                let __out = #field_call;
                ::meridias_beacon::Result::Ok(
                    ::meridias_beacon::execution::ResolvedValue::from_json(::serde_json::to_value(__out)?)
                )
            },
        };
        quote! {
            ::meridias_beacon::__inventory::submit! {
                ::meridias_beacon::provider::FieldResolverRegistration {
                    name: #resolver_name,
                    factory: || ::std::sync::Arc::new(
                        |__raw_root: ::meridias_beacon::execution::ResolvedValue,
                         __info: ::meridias_beacon::execution::ResolveInfo| {
                            ::std::boxed::Box::pin(async move {
                                let __raw_args = ::serde_json::Value::Object(
                                    __info.args.into_iter().collect()
                                );
                                #field_body
                            })
                        },
                    ),
                }
            }
        }
    } else {
        quote!()
    };

    Ok(quote! {
        #item

        ::meridias_beacon::__inventory::submit! {
            ::meridias_beacon::provider::ResolverRegistration {
                name: #resolver_name,
                factory: || ::std::sync::Arc::new(|__raw_args: ::serde_json::Value| {
                    ::std::boxed::Box::pin(async move {
                        #body
                    })
                }),
            }
        }

        #extra_field_resolver
    })
}
