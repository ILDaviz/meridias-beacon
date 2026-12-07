use proc_macro2::TokenStream;
use quote::quote;
use syn::{Fields, ItemStruct, LitStr, Result};

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let name = crate::parse_optional_name_attr(args)?;
    let item: ItemStruct = syn::parse2(input)?;

    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[meridias_beacon::scalar] does not support generic structs",
        ));
    }

    let ident = &item.ident;
    let scalar_name = name.unwrap_or_else(|| LitStr::new(&ident.to_string(), ident.span()));

    let ctor = match item.fields {
        Fields::Unit => quote!(#ident),
        Fields::Named(_) | Fields::Unnamed(_) => {
            quote!(<#ident as ::core::default::Default>::default())
        }
    };

    Ok(quote! {
        #item

        impl ::meridias_beacon::provider::RegisteredScalar for #ident {
            fn scalar_name() -> &'static str {
                #scalar_name
            }

            fn scalar_metadata(
            ) -> ::core::option::Option<
                ::std::sync::Arc<dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync>,
            > {
                ::core::option::Option::Some(::meridias_beacon::scalars::box_scalar(#ctor))
            }
        }

        ::meridias_beacon::__inventory::submit! {
            ::meridias_beacon::provider::ScalarRegistration {
                name: #scalar_name,
                metadata: <#ident as ::meridias_beacon::provider::RegisteredScalar>::scalar_metadata,
            }
        }
    })
}
