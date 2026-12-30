//! Emit the V1 adapter and its manifest from the same declaration.
use mochi_cext_abi::v1;
use proc_macro::TokenStream;
use quote::quote;
use sha2::{Digest, Sha256};
use syn::{Expr, Fields, ItemStruct, LitBool, LitByteStr, LitInt, LitStr, parse_macro_input};

#[derive(Default)]
struct Declaration {
    id: Option<LitStr>,
    version: Option<LitInt>,
    slot: Option<LitInt>,
    required: Option<LitBool>,
    init: Option<Expr>,
}

#[proc_macro_attribute]
pub fn service(args: TokenStream, item: TokenStream) -> TokenStream {
    let mut decl = Declaration::default();
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("id") && decl.id.is_none() {
            decl.id = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("version") && decl.version.is_none() {
            decl.version = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("slot") && decl.slot.is_none() {
            decl.slot = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("required") && decl.required.is_none() {
            decl.required = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("init") && decl.init.is_none() {
            decl.init = Some(meta.value()?.parse()?);
        } else {
            return Err(meta.error("unknown or repeated service property"));
        }
        Ok(())
    });
    parse_macro_input!(args with parser);
    let service = parse_macro_input!(item as ItemStruct);
    decl.expand(service)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

impl Declaration {
    fn expand(self, service: ItemStruct) -> syn::Result<proc_macro2::TokenStream> {
        let ty = &service.ident;
        let error = |message| syn::Error::new(ty.span(), message);
        let id = self.id.ok_or_else(|| error("missing service id"))?.value();
        let version = self
            .version
            .ok_or_else(|| error("missing service version"))?
            .base10_parse::<u16>()?;
        let required = self.required.is_none_or(|v| v.value);
        if version == 0
            || id.split('.').any(|part| {
                part.is_empty()
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        {
            return Err(error(
                "expected a non-empty service id and a non-zero version",
            ));
        }
        let interface = if let Some(slot) = self.slot {
            let number = slot.base10_parse::<usize>()?;
            if number >= v1::DEVICE_TRANSPORTS.len() {
                return Err(syn::Error::new(slot.span(), "device slot out of range"));
            }
            format!("org.mochios.transport.device{number}.v1")
        } else {
            format!("{}{id}.v1", v1::NAMED_TRANSPORT_PREFIX)
        };
        if interface.len() > v1::MAX_NAME || id.len() > v1::MAX_NAME {
            return Err(error("service or interface name too long"));
        }
        let hash = Sha256::digest(interface.as_bytes());
        let number = u64::from_le_bytes(hash[..8].try_into().unwrap());
        let manifest = format!(
            r#"[cext]
name = "{id}"
version = {version}
abi = {abi}
entry = "entry.mcx"

[load]
stage = "boot"
required = {required}

[provides]
interfaces = ["{interface}"]

[requires]
interfaces = []
"#,
            abi = v1::ABI
        );
        let len = manifest.len();
        let bytes = LitByteStr::new(manifest.as_bytes(), ty.span());
        let init = match self.init {
            Some(expr) => quote!(#expr),
            None if matches!(service.fields, Fields::Unit) => quote!(#ty),
            None => return Err(error("a stateful service needs a const init expression")),
        };
        Ok(quote! {
            #service

            #[cfg(test)]
            impl ::cext::testing::Definition for #ty {
                type Transport = ::cext::ServiceAdapter<Self, #number>;

                fn create() -> Self::Transport {
                    ::cext::ServiceAdapter(const { #init })
                }
            }

            #[cfg(not(test))]
            const _: () = {
                #[used]
                #[unsafe(link_section = ".cext.manifest")]
                static MANIFEST: [u8; #len] = *#bytes;

                ::cext::export_transport!(
                    ::cext::ServiceAdapter<#ty, #number>,
                    ::cext::ServiceAdapter(#init)
                );
            };
        })
    }
}

/// Run a synchronous test with its own service instance and V1 host.
#[proc_macro_attribute]
pub fn test(args: TokenStream, item: TokenStream) -> TokenStream {
    parse_macro_input!(args as syn::parse::Nothing);
    let mut function = parse_macro_input!(item as syn::ItemFn);
    let sig = &function.sig;
    if sig.inputs.len() != 1
        || sig.asyncness.is_some()
        || sig.unsafety.is_some()
        || !sig.generics.params.is_empty()
    {
        return syn::Error::new_spanned(
            sig,
            "expected fn name(host: &mut cext::TestHost<Service>)",
        )
        .into_compile_error()
        .into();
    }
    let attrs = core::mem::take(&mut function.attrs);
    let name = function.sig.ident.clone();
    let output = &function.sig.output;
    let body = syn::Ident::new("__cext_test_body", proc_macro2::Span::mixed_site());
    function.sig.ident = body.clone();
    quote! {
        #[cfg(test)]
        #(#attrs)*
        #[::core::prelude::v1::test]
        fn #name() #output {
            #function
            #body(&mut ::cext::TestHost::new())
        }
    }
    .into()
}

mod protected;

#[proc_macro_attribute]
pub fn interface(args: TokenStream, item: TokenStream) -> TokenStream {
    protected::interface(args.into(), parse_macro_input!(item as syn::ItemTrait))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[proc_macro_attribute]
pub fn entry(args: TokenStream, item: TokenStream) -> TokenStream {
    protected::entry(
        parse_macro_input!(args as syn::Path),
        parse_macro_input!(item as syn::ItemFn),
    )
    .into()
}

#[proc_macro_derive(Wire, attributes(tag))]
pub fn wire(item: TokenStream) -> TokenStream {
    protected::wire(parse_macro_input!(item as syn::DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
