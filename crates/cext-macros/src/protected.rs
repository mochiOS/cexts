use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use std::collections::BTreeMap;
use syn::{
    Error, FnArg, ItemFn, ItemTrait, LitInt, LitStr, Path, Result, ReturnType, TraitItem,
    parse_quote,
};

pub fn interface(args: TokenStream, mut item: ItemTrait) -> Result<TokenStream> {
    use syn::parse::Parser;
    let mut id = None;
    let mut version = None;
    syn::meta::parser(|meta| {
        if meta.path.is_ident("id") && id.is_none() {
            id = Some(meta.value()?.parse::<LitStr>()?);
        } else if meta.path.is_ident("version") && version.is_none() {
            version = Some(meta.value()?.parse::<LitInt>()?.base10_parse::<u16>()?);
        } else {
            return Err(meta.error("expected id and version"));
        }
        Ok(())
    })
    .parse2(args)?;
    let name = &item.ident;
    let (Some(id), Some(version)) = (
        id.filter(|id| !id.value().is_empty()),
        version.filter(|v| *v > 0),
    ) else {
        return Err(Error::new_spanned(
            name,
            "expected a non-empty id and a positive u16 version",
        ));
    };
    if !item.generics.params.is_empty()
        || item.generics.where_clause.is_some()
        || item.unsafety.is_some()
        || !item.supertraits.is_empty()
        || item.items.is_empty()
    {
        return Err(Error::new_spanned(
            name,
            "expected a plain trait with public calls",
        ));
    }
    let mut methods = BTreeMap::new();
    for member in &mut item.items {
        let TraitItem::Fn(method) = member else {
            return Err(Error::new_spanned(member, "only methods are allowed"));
        };
        let sig = &method.sig;
        let Some(receiver) = sig.receiver() else {
            return Err(Error::new_spanned(sig, "expected &self or &mut self"));
        };
        if receiver.reference.is_none()
            || receiver.colon_token.is_some()
            || method.default.is_some()
            || sig.asyncness.is_some()
            || sig.unsafety.is_some()
            || sig.abi.is_some()
            || sig.variadic.is_some()
            || !sig.generics.params.is_empty()
            || sig.generics.where_clause.is_some()
            || matches!(
                sig.ident.to_string().as_str(),
                "open" | "close" | "connect" | "contract"
            )
        {
            return Err(Error::new_spanned(
                sig,
                "unsupported or reserved protected method",
            ));
        }
        let mut number = None;
        for attr in &method.attrs {
            if attr.path().is_ident("call") && number.is_none() {
                number = Some(attr.parse_args::<LitInt>()?.base10_parse::<u32>()?);
            } else if !attr.path().is_ident("doc") {
                return Err(Error::new_spanned(attr, "expected one #[call(n)]"));
            }
        }
        method.attrs.retain(|a| a.path().is_ident("doc"));
        let Some(number) = number.filter(|v| *v > 0) else {
            return Err(Error::new_spanned(sig, "expected #[call(positive_u32)]"));
        };
        if methods.insert(number, sig).is_some() {
            return Err(Error::new_spanned(sig, "duplicate call number"));
        }
    }

    let mut schema = Vec::new();
    let mut layout = Vec::new();
    let mut widths = Vec::new();
    let mut calls = Vec::new();
    let mut checks = Vec::new();
    let mut invoke = Vec::new();
    let count = methods.len() as u32;
    for (number, sig) in methods {
        let method = &sig.ident;
        let mutable = sig.receiver().unwrap().mutability.is_some();
        let mut types = Vec::new();
        let mut vars = Vec::new();
        for arg in sig.inputs.iter().skip(1) {
            let FnArg::Typed(arg) = arg else {
                return Err(Error::new_spanned(arg, "expected value"));
            };
            let syn::Pat::Ident(pat) = &*arg.pat else {
                return Err(Error::new_spanned(arg, "expected name"));
            };
            types.push(&arg.ty);
            vars.push(&pat.ident);
        }
        let args = types.len() as u32;
        let ret = match &sig.output {
            ReturnType::Default => parse_quote!(()),
            ReturnType::Type(_, ty) => *ty.clone(),
        };
        let input = quote!(0usize #( + <#types as ::protected::Wire>::SIZE )*);
        let output = quote!(<#ret as ::protected::Wire>::SIZE);
        layout.push(quote!((#number, (#input) as u16, (#output) as u16)));
        widths.push(quote! {
            let size = #input;
            if size > width { width = size; }
            if #output > width { width = #output; }
        });
        schema.push(quote! {
            schema.method(#number, #mutable, #args);
            #(<#types as ::protected::Wire>::describe(&mut schema);)*
            <#ret as ::protected::Wire>::describe(&mut schema);
        });
        let inputs = &sig.inputs;
        let cursor = syn::Ident::new("__output", proc_macro2::Span::mixed_site());
        calls.push(quote! {
            pub fn #method(#inputs) -> ::protected::Result<#ret> {
                self.0.call(#number, #input, |mut #cursor| {
                    #(<#types as ::protected::Wire>::write(&#vars, &mut #cursor)?;)*
                    Ok(())
                })
            }
        });
        checks.push(quote! {
            #number => {
                if data.len() != #input { return Err(::protected::Error::InvalidArgument); }
                #(let _ = <#types as ::protected::Wire>::read(&mut data)?;)*
                if !data.is_empty() { return Err(::protected::Error::InvalidArgument); }
                Ok(#output)
            }
        });
        invoke.push(quote! {
            #number => {
                let result = state.#method(#(<#types as ::protected::Wire>::read(&mut data)?),*);
                <#ret as ::protected::Wire>::write(&result, &mut out)
            }
        });
    }
    let client = format_ident!("{}Client", name);
    let vis = &item.vis;
    Ok(quote! {
        #item
        #vis struct #client(::protected::Client);
        impl #client {
            pub fn open() -> ::protected::Result<Self> {
                ::protected::Client::open(<dyn #name>::contract()).map(Self)
            }
            pub fn close(self) -> ::protected::Result<()> { self.0.close() }
            pub fn connect(link: impl ::protected::Transport + 'static) -> ::protected::Result<Self> {
                ::protected::Client::connect(<dyn #name>::contract(), ::protected::wire::boxed(link)).map(Self)
            }
            #(#calls)*
        }
        const _: () = assert!(<dyn #name>::MAXIMUM <= ::protected::wire::MAX_PAYLOAD);
        impl dyn #name {
            const MAXIMUM: usize = {
                let mut width = 34usize;
                #(#widths)*
                24 + width
            };
            pub fn contract() -> ::protected::Contract {
                let mut schema = ::protected::wire::Schema::new(#id, #version, #count);
                #(#schema)*
                ::protected::Contract { id: #id, version: #version, digest: schema.finish(), maximum: Self::MAXIMUM, methods: &[#(#layout),*] }
            }
            #[doc(hidden)]
            pub fn __validate(method: u32, mut data: &[u8]) -> ::protected::Result<usize> {
                match method { #(#checks)* _ => Err(::protected::Error::Denied) }
            }
            #[doc(hidden)]
            pub fn __invoke<T: #name>(state: &mut T, method: u32, mut data: &[u8], mut out: &mut [u8]) -> ::protected::Result<()> {
                match method { #(#invoke)* _ => Err(::protected::Error::Denied) }
            }
        }
    })
}

pub fn entry(contract: Path, item: ItemFn) -> TokenStream {
    let init = &item.sig.ident;
    quote! {
        #item
        pub fn domain() -> impl ::protected::Handler {
            ::protected::Domain::new(<dyn #contract>::contract(), #init,
                <dyn #contract>::__validate, <dyn #contract>::__invoke)
        }
    }
}

pub fn wire(item: syn::DeriveInput) -> Result<TokenStream> {
    let name = &item.ident;
    if !item.generics.params.is_empty() {
        return Err(Error::new_spanned(name, "expected a fixed value"));
    }
    let (size, describe, read, write) = match &item.data {
        syn::Data::Struct(data) if matches!(data.fields, syn::Fields::Named(_)) => {
            let fields: Vec<_> = data
                .fields
                .iter()
                .map(|f| f.ident.as_ref().unwrap())
                .collect();
            let types: Vec<_> = data.fields.iter().map(|f| &f.ty).collect();
            let count = fields.len() as u32;
            (
                quote!(0usize #(+ <#types as ::protected::Wire>::SIZE)*),
                quote! {
                   schema.name("record");
                   schema.number(#count);
                   #(schema.name(stringify!(#fields)); <#types as ::protected::Wire>::describe(schema);)*
                },
                quote!(Ok(Self { #(#fields: <#types as ::protected::Wire>::read(input)?),* })),
                quote! { #(<#types as ::protected::Wire>::write(&self.#fields, output)?;)* Ok(()) },
            )
        }
        syn::Data::Enum(data) if !data.variants.is_empty() => {
            let mut variants = BTreeMap::new();
            for v in &data.variants {
                let tag = v
                    .attrs
                    .iter()
                    .filter(|a| a.path().is_ident("tag"))
                    .collect::<Vec<_>>();
                let [attr] = tag.as_slice() else {
                    return Err(Error::new_spanned(v, "expected #[tag(n)]"));
                };
                let n = attr.parse_args::<LitInt>()?.base10_parse::<u32>()?;
                if variants.insert(n, v).is_some() {
                    return Err(Error::new_spanned(v, "duplicate tag"));
                }
            }
            let count = variants.len() as u32;
            let mut widths = Vec::new();
            let mut schema = Vec::new();
            let mut reads = Vec::new();
            let mut writes = Vec::new();
            for (n, v) in variants {
                let variant = &v.ident;
                let (ty, pattern, value, construct) = match &v.fields {
                    syn::Fields::Unit => {
                        (quote!(()), quote!(), quote!(&()), quote!(Self::#variant))
                    }
                    syn::Fields::Unnamed(f) if f.unnamed.len() == 1 => {
                        let ty = &f.unnamed[0].ty;
                        (
                            quote!(#ty),
                            quote!((value)),
                            quote!(value),
                            quote!(Self::#variant(<#ty as ::protected::Wire>::read(&mut data)?)),
                        )
                    }
                    _ => return Err(Error::new_spanned(v, "expected unit or one value")),
                };
                widths.push(quote! { if <#ty as ::protected::Wire>::SIZE > width { width = <#ty as ::protected::Wire>::SIZE; } });
                schema.push(
                    quote! { schema.number(#n); <#ty as ::protected::Wire>::describe(schema); },
                );
                reads.push(quote! { #n => #construct, });
                writes.push(quote! { Self::#variant #pattern => {
                    <u32 as ::protected::Wire>::write(&#n, &mut data)?;
                    <#ty as ::protected::Wire>::write(#value, &mut data)
                } });
            }
            (
                quote!({let mut width = 0usize; #(#widths)* 4usize + width}),
                quote! { schema.name("enum"); schema.number(#count); #(#schema)* },
                quote! {
                   let mut data = ::protected::wire::take(input, Self::SIZE)?;
                   let result = match <u32 as ::protected::Wire>::read(&mut data)? {
                       #(#reads)* _ => return Err(::protected::Error::InvalidArgument),
                   };
                   ::protected::wire::padding(data)?;
                   Ok(result)
                },
                quote! {
                   let mut data = ::protected::wire::reserve(output, Self::SIZE)?;
                   data.fill(0);
                   match self { #(#writes)* }
                },
            )
        }
        _ => {
            return Err(Error::new_spanned(
                name,
                "expected named fields or tagged variants",
            ));
        }
    };
    Ok(quote! {
        impl ::protected::Wire for #name {
            const SIZE: usize = #size;
            fn describe(schema: &mut ::protected::wire::Schema) { #describe }
            fn read(input: &mut &[u8]) -> ::protected::Result<Self> { #read }
            fn write(&self, output: &mut &mut [u8]) -> ::protected::Result<()> { #write }
        }
    })
}
