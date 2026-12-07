use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{
    FnArg, GenericArgument, ImplItem, ImplItemFn, ItemImpl, LitStr, Meta, PathArguments,
    ReturnType, Token, Type,
};

use crate::extract_lit_str;

#[derive(Default)]
struct PolicyArgs {
    name: Option<LitStr>,
    model: Option<LitStr>,
}

impl Parse for PolicyArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut args = Self::default();
        if input.is_empty() {
            return Ok(args);
        }
        for meta in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            match meta {
                Meta::NameValue(nv) if nv.path.is_ident("name") => {
                    args.name = Some(extract_lit_str(&nv.value)?);
                }
                Meta::NameValue(nv) if nv.path.is_ident("model") => {
                    args.model = Some(extract_lit_str(&nv.value)?);
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "expected `name = \"...\"` or `model = \"...\"`",
                    ));
                }
            }
        }
        Ok(args)
    }
}

enum ExtraParam {
    None,
    JsonRef,
    JsonOwned,
    ModelRef(Type),
    ModelAndJsonRef(Type),
    ModelAndJsonOwned(Type),
}

enum ReturnKind {
    Decision,
    QueryAuth,
    QueryAuthResult,
}

struct ParsedAbility {
    name: String,
    ident: syn::Ident,
    user_ty: Type,
    guest: bool,
    is_async: bool,
    extra: ExtraParam,
    return_kind: ReturnKind,
}

pub(crate) fn expand(args_tokens: TokenStream, input_tokens: TokenStream) -> syn::Result<TokenStream> {
    let args = syn::parse2::<PolicyArgs>(args_tokens)?;
    let item_impl = syn::parse2::<ItemImpl>(input_tokens)?;

    if let Some((_, path, _)) = &item_impl.trait_ {
        return Err(syn::Error::new_spanned(
            path,
            "`#[meridias_beacon::policy]` must be placed on an inherent `impl Policy { ... }` block",
        ));
    }

    let self_ty = &item_impl.self_ty;
    let struct_ident = extract_type_ident(self_ty).ok_or_else(|| {
        syn::Error::new_spanned(
            self_ty,
            "`#[meridias_beacon::policy]` requires a concrete struct type in `impl <Policy>`",
        )
    })?;
    let struct_name = struct_ident.unraw().to_string();

    let policy_name = args
        .name
        .as_ref()
        .map_or_else(|| struct_name.clone(), LitStr::value);
    let model_name: Option<String> = if let Some(m) = &args.model {
        Some(m.value())
    } else if let Some(stripped) = policy_name.strip_suffix("Policy")
        && !stripped.is_empty()
    {
        Some(stripped.to_owned())
    } else {
        Some(policy_name.clone())
    };

    let mut abilities = Vec::new();
    for item in &item_impl.items {
        let ImplItem::Fn(method) = item else {
            continue;
        };
        let fn_name = method.sig.ident.unraw().to_string();
        if fn_name == "before" || fn_name.starts_with("__laravel_") {
            continue;
        }
        if let Some(parsed) = parse_ability(method)? {
            abilities.push(parsed);
        }
    }

    let mut model_arms = Vec::new();
    let mut instance_arms = Vec::new();
    let mut query_arms = Vec::new();

    for ability in &abilities {
        let ability_lit = &ability.name;
        let method_ident = &ability.ident;
        let user_ty = &ability.user_ty;
        let await_tok = ability.is_async.then(|| quote!(.await));

        let extract_user = if ability.guest {
            quote! {
                let __lh_user: ::core::option::Option<&#user_ty> = match ctx.user {
                    ::core::option::Option::Some(__u) => match __u.downcast_ref::<#user_ty>() {
                        ::core::option::Option::Some(__typed) => ::core::option::Option::Some(__typed),
                        ::core::option::Option::None => {
                            return ::core::result::Result::Ok(::laravel::auth::Access::deny(
                                "This action is unauthorized."
                            ));
                        }
                    },
                    ::core::option::Option::None => ::core::option::Option::None,
                };
            }
        } else {
            quote! {
                let ::core::option::Option::Some(__lh_user) = ctx.user.and_then(|__u| __u.downcast_ref::<#user_ty>()) else {
                    return ::core::result::Result::Ok(::laravel::auth::Access::deny(
                        "This action is unauthorized."
                    ));
                };
            }
        };

        let extract_user_query = if ability.guest {
            quote! {
                let __lh_user: ::core::option::Option<&#user_ty> = match ctx.user {
                    ::core::option::Option::Some(__u) => __u.downcast_ref::<#user_ty>(),
                    ::core::option::Option::None => ::core::option::Option::None,
                };
            }
        } else {
            quote! {
                let ::core::option::Option::Some(__lh_user) = ctx.user.and_then(|__u| __u.downcast_ref::<#user_ty>()) else {
                    return ::core::result::Result::Ok(::meridias_beacon::auth::QueryAuthorization::deny(
                        "This action is unauthorized."
                    ));
                };
            }
        };

        match &ability.return_kind {
            ReturnKind::QueryAuth => {
                let call = match &ability.extra {
                    ExtraParam::None => quote!(<#self_ty>::#method_ident(__lh_user)#await_tok),
                    ExtraParam::JsonRef => {
                        quote!(<#self_ty>::#method_ident(__lh_user, ctx.args)#await_tok)
                    }
                    ExtraParam::JsonOwned => {
                        quote!(<#self_ty>::#method_ident(__lh_user, ctx.args.clone())#await_tok)
                    }
                    _ => continue,
                };
                query_arms.push(quote! {
                    #ability_lit => {
                        #extract_user_query
                        ::core::result::Result::Ok(#call)
                    }
                });
            }
            ReturnKind::QueryAuthResult => {
                let call = match &ability.extra {
                    ExtraParam::None => quote!(<#self_ty>::#method_ident(__lh_user)#await_tok),
                    ExtraParam::JsonRef => {
                        quote!(<#self_ty>::#method_ident(__lh_user, ctx.args)#await_tok)
                    }
                    ExtraParam::JsonOwned => {
                        quote!(<#self_ty>::#method_ident(__lh_user, ctx.args.clone())#await_tok)
                    }
                    _ => continue,
                };
                query_arms.push(quote! {
                    #ability_lit => {
                        #extract_user_query
                        #call
                    }
                });
            }
            ReturnKind::Decision => match &ability.extra {
                ExtraParam::None => {
                    let body = quote! {
                        #extract_user
                        let __lh_decision = <#self_ty>::#method_ident(__lh_user)#await_tok;
                        ::laravel::auth::Decision::into_access(__lh_decision)
                            .map_err(|__e| ::meridias_beacon::error::MeridiasBeaconError::Execution(__e.to_string()))
                    };
                    model_arms.push(quote! { #ability_lit => { #body } });
                    instance_arms.push(quote! { #ability_lit => { #body } });
                }
                ExtraParam::JsonRef => {
                    let body = quote! {
                        #extract_user
                        let __lh_decision = <#self_ty>::#method_ident(__lh_user, ctx.args)#await_tok;
                        ::laravel::auth::Decision::into_access(__lh_decision)
                            .map_err(|__e| ::meridias_beacon::error::MeridiasBeaconError::Execution(__e.to_string()))
                    };
                    model_arms.push(quote! { #ability_lit => { #body } });
                    instance_arms.push(quote! { #ability_lit => { #body } });
                }
                ExtraParam::JsonOwned => {
                    let body = quote! {
                        #extract_user
                        let __lh_decision = <#self_ty>::#method_ident(__lh_user, ctx.args.clone())#await_tok;
                        ::laravel::auth::Decision::into_access(__lh_decision)
                            .map_err(|__e| ::meridias_beacon::error::MeridiasBeaconError::Execution(__e.to_string()))
                    };
                    model_arms.push(quote! { #ability_lit => { #body } });
                    instance_arms.push(quote! { #ability_lit => { #body } });
                }
                ExtraParam::ModelRef(model_ty) => {
                    instance_arms.push(quote! {
                        #ability_lit => {
                            #extract_user
                            let __lh_model: &#model_ty = if let ::core::option::Option::Some(__m) = model.downcast_ref::<#model_ty>() {
                                __m
                            } else if let ::core::option::Option::Some(__arc) = model.downcast_ref::<::std::sync::Arc<#model_ty>>() {
                                __arc.as_ref()
                            } else {
                                return ::core::result::Result::Ok(::laravel::auth::Access::deny(
                                    ::std::format!("Policy `{}` ability `{}` expected model type `{}`.", #policy_name, #ability_lit, ::core::any::type_name::<#model_ty>())
                                ));
                            };
                            let __lh_decision = <#self_ty>::#method_ident(__lh_user, __lh_model)#await_tok;
                            ::laravel::auth::Decision::into_access(__lh_decision)
                                .map_err(|__e| ::meridias_beacon::error::MeridiasBeaconError::Execution(__e.to_string()))
                        }
                    });
                }
                ExtraParam::ModelAndJsonRef(model_ty) => {
                    instance_arms.push(quote! {
                        #ability_lit => {
                            #extract_user
                            let __lh_model: &#model_ty = if let ::core::option::Option::Some(__m) = model.downcast_ref::<#model_ty>() {
                                __m
                            } else if let ::core::option::Option::Some(__arc) = model.downcast_ref::<::std::sync::Arc<#model_ty>>() {
                                __arc.as_ref()
                            } else {
                                return ::core::result::Result::Ok(::laravel::auth::Access::deny(
                                    ::std::format!("Policy `{}` ability `{}` expected model type `{}`.", #policy_name, #ability_lit, ::core::any::type_name::<#model_ty>())
                                ));
                            };
                            let __lh_decision = <#self_ty>::#method_ident(__lh_user, __lh_model, ctx.args)#await_tok;
                            ::laravel::auth::Decision::into_access(__lh_decision)
                                .map_err(|__e| ::meridias_beacon::error::MeridiasBeaconError::Execution(__e.to_string()))
                        }
                    });
                }
                ExtraParam::ModelAndJsonOwned(model_ty) => {
                    instance_arms.push(quote! {
                        #ability_lit => {
                            #extract_user
                            let __lh_model: &#model_ty = if let ::core::option::Option::Some(__m) = model.downcast_ref::<#model_ty>() {
                                __m
                            } else if let ::core::option::Option::Some(__arc) = model.downcast_ref::<::std::sync::Arc<#model_ty>>() {
                                __arc.as_ref()
                            } else {
                                return ::core::result::Result::Ok(::laravel::auth::Access::deny(
                                    ::std::format!("Policy `{}` ability `{}` expected model type `{}`.", #policy_name, #ability_lit, ::core::any::type_name::<#model_ty>())
                                ));
                            };
                            let __lh_decision = <#self_ty>::#method_ident(__lh_user, __lh_model, ctx.args.clone())#await_tok;
                            ::laravel::auth::Decision::into_access(__lh_decision)
                                .map_err(|__e| ::meridias_beacon::error::MeridiasBeaconError::Execution(__e.to_string()))
                        }
                    });
                }
            },
        }
    }

    let adapter_ident = format_ident!("MeridiasBeaconPolicyAdapter");
    let model_name_expr = match &model_name {
        Some(m) => quote!(::core::option::Option::Some(#m)),
        None => quote!(::core::option::Option::None),
    };

    let extra_model_registration = match &model_name {
        Some(m) if m != &policy_name => quote! {
            ::meridias_beacon::__inventory::submit! {
                ::meridias_beacon::provider::PolicyRegistration {
                    name: #m,
                    metadata: || ::core::option::Option::Some(::meridias_beacon::auth::box_policy(#adapter_ident)),
                }
            }
        },
        _ => quote!(),
    };

    Ok(quote! {
        #item_impl

        const _: () = {
            #[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy, ::core::default::Default)]
            struct #adapter_ident;

            #[::meridias_beacon::__async_trait::async_trait]
            impl ::meridias_beacon::auth::GraphQLPolicy for #adapter_ident {
                fn policy_name(&self) -> &str {
                    #policy_name
                }

                fn model_name(&self) -> ::core::option::Option<&str> {
                    #model_name_expr
                }

                async fn authorize_model(
                    &self,
                    ability: &str,
                    ctx: &::meridias_beacon::auth::PolicyContext<'_>,
                ) -> ::meridias_beacon::error::Result<::laravel::auth::Access> {
                    let _ = ctx;
                    match ability {
                        #(#model_arms)*
                        _ => ::core::result::Result::Ok(::laravel::auth::Access::deny(
                            ::std::format!("Ability `{ability}` is not defined on policy `{}`.", #policy_name)
                        )),
                    }
                }

                async fn authorize_instance(
                    &self,
                    ability: &str,
                    model: &(dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync),
                    ctx: &::meridias_beacon::auth::PolicyContext<'_>,
                ) -> ::meridias_beacon::error::Result<::laravel::auth::Access> {
                    let _ = (model, ctx);
                    match ability {
                        #(#instance_arms)*
                        _ => ::core::result::Result::Ok(::laravel::auth::Access::deny(
                            ::std::format!("Ability `{ability}` is not defined on policy `{}`.", #policy_name)
                        )),
                    }
                }

                async fn authorize_query(
                    &self,
                    ability: &str,
                    ctx: &::meridias_beacon::auth::PolicyContext<'_>,
                ) -> ::meridias_beacon::error::Result<::meridias_beacon::auth::QueryAuthorization> {
                    match ability {
                        #(#query_arms)*
                        _ => {
                            let __access = self.authorize_model(ability, ctx).await?;
                            ::core::result::Result::Ok(
                                ::meridias_beacon::auth::QueryAuthorization::from_access(__access, ability)
                            )
                        }
                    }
                }
            }

            impl ::meridias_beacon::provider::RegisteredPolicy for #self_ty {
                fn policy_name() -> &'static str {
                    #policy_name
                }

                fn policy_metadata() -> ::core::option::Option<::std::sync::Arc<dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync>> {
                    ::core::option::Option::Some(::meridias_beacon::auth::box_policy(#adapter_ident))
                }
            }

            ::meridias_beacon::__inventory::submit! {
                ::meridias_beacon::provider::PolicyRegistration {
                    name: #policy_name,
                    metadata: || ::core::option::Option::Some(::meridias_beacon::auth::box_policy(#adapter_ident)),
                }
            }

            #extra_model_registration
        };
    })
}

fn parse_ability(method: &ImplItemFn) -> syn::Result<Option<ParsedAbility>> {
    let mut inputs = method.sig.inputs.iter();
    let Some(first) = inputs.next() else {
        return Ok(None);
    };
    let FnArg::Typed(user_arg) = first else {
        return Ok(None);
    };

    let (user_ty, guest) = if let Some(inner) = option_inner(&user_arg.ty) {
        let Some(ref_elem) = shared_ref_elem(inner) else {
            return Ok(None);
        };
        (ref_elem.clone(), true)
    } else if let Some(ref_elem) = shared_ref_elem(&user_arg.ty) {
        (ref_elem.clone(), false)
    } else {
        return Ok(None);
    };

    let remaining: Vec<&Type> = inputs
        .filter_map(|arg| match arg {
            FnArg::Typed(pt) => Some(pt.ty.as_ref()),
            FnArg::Receiver(_) => None,
        })
        .collect();

    let extra = match remaining.as_slice() {
        [] => ExtraParam::None,
        [arg1] => {
            if is_json_ref(arg1) {
                ExtraParam::JsonRef
            } else if is_json_owned(arg1) {
                ExtraParam::JsonOwned
            } else if let Some(model_ty) = shared_ref_elem(arg1) {
                ExtraParam::ModelRef(model_ty.clone())
            } else {
                return Ok(None);
            }
        }
        [arg1, arg2] => {
            let Some(model_ty) = shared_ref_elem(arg1) else {
                return Ok(None);
            };
            if is_json_ref(arg2) {
                ExtraParam::ModelAndJsonRef(model_ty.clone())
            } else if is_json_owned(arg2) {
                ExtraParam::ModelAndJsonOwned(model_ty.clone())
            } else {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    };

    let return_kind = classify_return(&method.sig.output);

    Ok(Some(ParsedAbility {
        name: method.sig.ident.unraw().to_string(),
        ident: method.sig.ident.clone(),
        user_ty,
        guest,
        is_async: method.sig.asyncness.is_some(),
        extra,
        return_kind,
    }))
}

fn classify_return(output: &ReturnType) -> ReturnKind {
    let ReturnType::Type(_, ty) = output else {
        return ReturnKind::Decision;
    };
    if is_query_authorization_type(ty) {
        return ReturnKind::QueryAuth;
    }
    if let Type::Path(tp) = ty.as_ref()
        && let Some(seg) = tp.path.segments.last()
        && seg.ident == "Result"
        && let PathArguments::AngleBracketed(ab) = &seg.arguments
        && let Some(GenericArgument::Type(inner)) = ab.args.first()
        && is_query_authorization_type(inner)
    {
        return ReturnKind::QueryAuthResult;
    }
    ReturnKind::Decision
}

fn is_query_authorization_type(ty: &Type) -> bool {
    if let Type::Path(tp) = ty
        && let Some(seg) = tp.path.segments.last()
    {
        return seg.ident == "QueryAuthorization";
    }
    false
}

fn shared_ref_elem(ty: &Type) -> Option<&Type> {
    if let Type::Reference(r) = ty
        && r.mutability.is_none()
    {
        return Some(r.elem.as_ref());
    }
    None
}

fn option_inner(ty: &Type) -> Option<&Type> {
    if let Type::Path(tp) = ty
        && let Some(seg) = tp.path.segments.last()
        && seg.ident == "Option"
        && let PathArguments::AngleBracketed(ab) = &seg.arguments
        && let Some(GenericArgument::Type(inner)) = ab.args.first()
    {
        return Some(inner);
    }
    None
}

fn is_json_owned(ty: &Type) -> bool {
    if let Type::Path(tp) = ty
        && let Some(seg) = tp.path.segments.last()
    {
        let name = seg.ident.to_string();
        return name == "Value" || name == "JsonValue";
    }
    false
}

fn is_json_ref(ty: &Type) -> bool {
    shared_ref_elem(ty).is_some_and(is_json_owned)
}

fn extract_type_ident(ty: &Type) -> Option<&syn::Ident> {
    if let Type::Path(tp) = ty {
        return tp.path.segments.last().map(|s| &s.ident);
    }
    None
}
