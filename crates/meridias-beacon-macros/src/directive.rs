use proc_macro2::TokenStream;
use quote::quote;
use syn::{Fields, ItemStruct, LitStr, Result};

fn default_directive_name(struct_name: &str) -> String {
    let trimmed = if struct_name.len() > "Directive".len() && struct_name.ends_with("Directive") {
        &struct_name[..struct_name.len() - "Directive".len()]
    } else {
        struct_name
    };

    if trimmed.contains('_') {
        let mut out = String::with_capacity(trimmed.len());
        let mut first_word = true;
        for part in trimmed.split('_').filter(|s| !s.is_empty()) {
            if first_word {
                out.push_str(&part.to_lowercase());
                first_word = false;
            } else {
                let mut chars = part.chars();
                if let Some(first) = chars.next() {
                    out.extend(first.to_uppercase());
                    out.push_str(&chars.as_str().to_lowercase());
                }
            }
        }
        return out;
    }

    let chars: Vec<char> = trimmed.chars().collect();
    if chars.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(trimmed.len());
    for (idx, &ch) in chars.iter().enumerate() {
        let should_lower = idx == 0
            || (ch.is_uppercase()
                && chars[idx - 1].is_uppercase()
                && chars
                    .get(idx + 1)
                    .is_none_or(|next| next.is_uppercase() || !next.is_alphabetic()));
        if should_lower {
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let name = crate::parse_optional_name_attr(args)?;
    let item: ItemStruct = syn::parse2(input)?;

    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[meridias_beacon::directive] does not support generic structs",
        ));
    }

    let ident = &item.ident;
    let directive_name = name.unwrap_or_else(|| {
        let derived = default_directive_name(&ident.to_string());
        LitStr::new(&derived, ident.span())
    });

    let ctor = match item.fields {
        Fields::Unit => quote!(#ident),
        Fields::Named(_) | Fields::Unnamed(_) => {
            quote!(<#ident as ::core::default::Default>::default())
        }
    };

    Ok(quote! {
        #item

        impl ::meridias_beacon::provider::RegisteredDirective for #ident {
            fn directive_name() -> &'static str {
                #directive_name
            }

            fn directive_metadata(
            ) -> ::core::option::Option<
                ::std::sync::Arc<dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync>,
            > {
                #[allow(dead_code)]
                trait __FallbackDirectiveMetadata {
                    fn __box_directive_meta(
                        &mut self,
                    ) -> ::core::option::Option<
                        ::std::sync::Arc<
                            dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync,
                        >,
                    > {
                        ::core::option::Option::None
                    }
                }

                struct __DirectiveWrapper<T>(::core::option::Option<T>);

                impl<T> __FallbackDirectiveMetadata for __DirectiveWrapper<T> {}

                impl<T: ::meridias_beacon::directives::FieldMiddleware + 'static>
                    __DirectiveWrapper<T>
                {
                    #[allow(dead_code)]
                    fn __box_directive_meta(
                        &mut self,
                    ) -> ::core::option::Option<
                        ::std::sync::Arc<
                            dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync,
                        >,
                    > {
                        let instance = self.0.take()?;
                        let mw: ::std::sync::Arc<dyn ::meridias_beacon::directives::FieldMiddleware> =
                            ::std::sync::Arc::new(instance);
                        ::core::option::Option::Some(::std::sync::Arc::new(mw))
                    }
                }

                let mut __wrapper = __DirectiveWrapper(::core::option::Option::Some(#ctor));
                __wrapper.__box_directive_meta()
            }
        }

        ::meridias_beacon::__inventory::submit! {
            ::meridias_beacon::provider::DirectiveRegistration {
                name: #directive_name,
                metadata: <#ident as ::meridias_beacon::provider::RegisteredDirective>::directive_metadata,
            }
        }
    })
}
