use proc_macro2::TokenStream;
use quote::quote;
use syn::{Fields, ItemStruct, LitStr, Result};

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let name = crate::parse_optional_name_attr(args)?;
    let item: ItemStruct = syn::parse2(input)?;

    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[meridias_beacon::validator] does not support generic structs",
        ));
    }

    let ident = &item.ident;
    let validator_name = name.unwrap_or_else(|| LitStr::new(&ident.to_string(), ident.span()));

    let ctor = match item.fields {
        Fields::Unit => quote!(#ident),
        Fields::Named(_) | Fields::Unnamed(_) => {
            quote!(<#ident as ::core::default::Default>::default())
        }
    };

    Ok(quote! {
        #item

        impl ::meridias_beacon::validation::RegisteredValidator for #ident {
            fn validator_name() -> &'static str {
                #validator_name
            }

            fn validator_metadata(
            ) -> ::core::option::Option<
                ::std::sync::Arc<dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync>,
            > {
                ::core::option::Option::Some(::meridias_beacon::validation::box_validator(#ctor))
            }
        }

        ::meridias_beacon::__inventory::submit! {
            ::meridias_beacon::provider::ValidatorRegistration {
                name: #validator_name,
                metadata: <#ident as ::meridias_beacon::validation::RegisteredValidator>::validator_metadata,
            }
        }
    })
}
