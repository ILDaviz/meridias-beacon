use proc_macro2::TokenStream;
use quote::quote;
use syn::ItemStruct;

use crate::parse_optional_name_attr;

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> syn::Result<TokenStream> {
    let name_override = parse_optional_name_attr(args)?;
    let item = syn::parse2::<ItemStruct>(input)?;
    let struct_ident = &item.ident;
    let reg_name = name_override
        .map(|lit| lit.value())
        .unwrap_or_else(|| struct_ident.to_string());

    Ok(quote! {
        #item

        impl ::meridias_beacon::subscriptions::RegisteredSubscription for #struct_ident {
            fn subscription_name() -> &'static str {
                #reg_name
            }

            fn subscription_metadata() -> ::core::option::Option<
                ::std::sync::Arc<dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync>
            > {
                ::core::option::Option::Some(::meridias_beacon::subscriptions::box_subscription(
                    <#struct_ident as ::core::default::Default>::default(),
                ))
            }
        }

        ::meridias_beacon::__inventory::submit! {
            ::meridias_beacon::provider::SubscriptionRegistration {
                name: #reg_name,
                metadata: || ::core::option::Option::Some(
                    ::meridias_beacon::subscriptions::box_subscription(
                        <#struct_ident as ::core::default::Default>::default(),
                    )
                ),
            }
        }
    })
}
