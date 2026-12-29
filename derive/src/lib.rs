//! Derive macros for [`shiori-parse`](https://docs.rs/shiori-parse/).
//! Use the re-exports from `shiori_parse` to keep the runtime and generated code in sync.
#![forbid(unsafe_code)]

use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::{
    Attribute, Data, DeriveInput, Error, Fields, GenericArgument, Ident, LitStr, PathArguments,
    Result, Type, ext::IdentExt, parse_macro_input, parse_quote,
};

/// Select one large root field with `#[parallel(rows)]`,
/// `#[parallel(serde_rows)]`, `#[parallel(array)]` or `#[parallel(tables)]`.
#[proc_macro_derive(TomlDecode, attributes(parallel))]
pub fn derive_decode(input: TokenStream) -> TokenStream {
    expand(parse_macro_input!(input as DeriveInput), false)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

/// Generate a direct decoder for a named-field row in a TOML array of tables.
///
/// `#[parallel(serde)]` on the struct uses its Serde implementation for every
/// row instead. Fields can then have any type, such as a nested table.
#[proc_macro_derive(TomlRow, attributes(parallel))]
pub fn derive_row(input: TokenStream) -> TokenStream {
    expand(parse_macro_input!(input as DeriveInput), true)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn serde_attrs(attrs: &[Attribute], mut name: String, container: bool) -> Result<(String, bool)> {
    let mut default = false;
    for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if container && meta.path.is_ident("deny_unknown_fields") { return Ok(()); }
            if !container {
                if meta.path.is_ident("rename") {
                    name = meta.value()?.parse::<LitStr>()?.value();
                    return Ok(());
                }
                if meta.path.is_ident("borrow") { return Ok(()); }
                if meta.path.is_ident("default") { default = true; return Ok(()); }
            }
            Err(meta.error("unsupported Serde attribute on a generated decoder; use parallel(serde_rows) without TomlRow for a custom row"))
        })?;
    }
    Ok((name, default))
}

fn expand(input: DeriveInput, row: bool) -> Result<Tokens> {
    let name = &input.ident;
    let Data::Struct(ref data) = input.data else {
        return Err(Error::new_spanned(name, "expected a struct"));
    };
    let Fields::Named(ref fields) = data.fields else {
        return Err(Error::new_spanned(name, "expected named fields"));
    };
    let serde_only = row && serde_only(&input.attrs)?;
    if !serde_only {
        serde_attrs(&input.attrs, String::new(), true)?;
    }
    let mut generics = input.generics.clone();
    let mut de: syn::LifetimeParam = parse_quote!('__shiori_parse);
    for lt in input.generics.lifetimes() {
        de.bounds.push(lt.lifetime.clone());
    }
    generics.params.insert(0, syn::GenericParam::Lifetime(de));
    let (impl_generics, _, constraints) = generics.split_for_impl();
    let (_, ty, _) = input.generics.split_for_impl();
    let rt = quote!(::shiori_parse);
    if row {
        let family = family(&input, &rt);
        if serde_only {
            return Ok(quote! {
                #family
                impl #impl_generics #rt::TomlRow<'__shiori_parse> for #name #ty #constraints {
                    const DIRECT: bool = false;
                    fn read(_: &mut #rt::__private::Cursor<'__shiori_parse>) -> Option<Self> {
                        None
                    }
                }
            });
        }
        let mut ordered = Vec::new();
        let mut slots = Vec::new();
        let mut cases = Vec::new();
        let mut assign = Vec::new();
        let mut names = std::collections::BTreeSet::new();
        for (i, f) in fields.named.iter().enumerate() {
            let id = f.ident.as_ref().unwrap();
            let (key, default) = serde_attrs(&f.attrs, id.unraw().to_string(), false)?;
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err(Error::new_spanned(
                    id,
                    "generated field names must be bare TOML keys",
                ));
            }
            if !names.insert(key.clone()) {
                return Err(Error::new_spanned(id, "duplicate TOML key"));
            }
            let prefix = format!("{key} = ");
            let slot = format_ident!("__slot_{i}");
            let t = &f.ty;
            let optional = matches!(t, Type::Path(p) if p.path.segments.last().is_some_and(|s|s.ident=="Option"));
            ordered.push(quote!{ #id: { c.eat(#prefix)?; let value = c.value::<#t>()?; c.line_end()?; value } });
            slots.push(quote! { let mut #slot = ::core::option::Option::<#t>::None; });
            cases.push(quote! { #key if #slot.is_none() => #slot = Some(c.value()?) });
            if default || optional {
                assign.push(quote! { #id: #slot.unwrap_or_default() });
            } else {
                assign.push(quote! { #id: #slot? });
            }
        }
        return Ok(quote! {
            #family
            impl #impl_generics #rt::TomlRow<'__shiori_parse> for #name #ty #constraints {
                #[inline]
                fn read(cursor: &mut #rt::__private::Cursor<'__shiori_parse>) -> Option<Self> {
                    // Stable producer order: compare literal "key = " prefixes.
                    // Retry the same row with field dispatch on a mismatch.
                    let mut c = *cursor;
                    if let Some(value) = (|| Some(Self { #(#ordered),* }))() {
                        *cursor = c;
                        return Some(value);
                    }
                    #(#slots)*
                    while !cursor.end_of_row()? {
                        let c = &mut *cursor;
                        match c.key()?.as_ref() { #(#cases,)* _ => return None }
                        c.line_end()?;
                    }
                    Some(Self { #(#assign),* })
                }
            }
        });
    }

    let mut plan = None;
    for f in &fields.named {
        for attr in f.attrs.iter().filter(|a| a.path().is_ident("parallel")) {
            if plan.is_some() {
                return Err(Error::new_spanned(attr, "select one large field"));
            }
            let kind = attr.parse_args::<Ident>()?;
            let id = f.ident.as_ref().unwrap();
            let (key, _) = serde_attrs(&f.attrs, id.unraw().to_string(), false)?;
            let inner = last_type(&f.ty).ok_or_else(|| {
                Error::new_spanned(&f.ty, "expected Vec<T>, Chunks<T> or BTreeMap<String,T>")
            })?;
            let call = match kind.to_string().as_str() {
                "rows" => {
                    quote!(#rt::__private::rows::<Self,#inner>(input, parser, #key, <#inner as #rt::TomlRow<'__shiori_parse>>::read))
                }
                "serde_rows" => {
                    quote!(#rt::__private::rows::<Self,#inner>(input, parser, #key, |_| None))
                }
                "array" => quote!(#rt::__private::array::<Self,#inner>(input, parser, #key)),
                "tables" => quote!(#rt::__private::tables::<Self,#inner>(input, parser, #key)),
                _ => {
                    return Err(Error::new_spanned(
                        kind,
                        "expected rows, serde_rows, array or tables",
                    ));
                }
            };
            plan = Some(quote! {
                let (mut doc, decoded, stats) = #call?;
                doc.#id = decoded.into();
                Some((doc, stats))
            });
        }
    }
    let body = plan.ok_or_else(||Error::new_spanned(name,"mark one field with #[parallel(rows)], #[parallel(serde_rows)], #[parallel(tables)] or #[parallel(array)]"))?;
    Ok(quote! {
        impl #impl_generics #rt::TomlDecode<'__shiori_parse> for #name #ty #constraints {
            fn accelerated(input: #rt::Input<'__shiori_parse>, parser: #rt::Parser) -> Option<(Self, #rt::Stats)> {
                #body
            }
        }
    })
}

fn serde_only(attrs: &[Attribute]) -> Result<bool> {
    let mut found = false;
    for attr in attrs.iter().filter(|a| a.path().is_ident("parallel")) {
        let kind = attr.parse_args::<Ident>()?;
        if kind != "serde" {
            return Err(Error::new_spanned(kind, "expected serde on a row struct"));
        }
        found = true;
    }
    Ok(found)
}

// The same struct for every borrow. A row with type parameters has no single
// family, but still works with parallel(rows).
fn family(input: &DeriveInput, rt: &Tokens) -> Option<Tokens> {
    if input.generics.type_params().next().is_some() {
        return None;
    }
    let name = &input.ident;
    let args = input.generics.params.iter().map(|param| match param {
        syn::GenericParam::Const(c) => {
            let id = &c.ident;
            quote!(#id)
        }
        _ => quote!('__shiori_parse),
    });
    let args = (!input.generics.params.is_empty()).then(|| quote!(<#(#args),*>));
    let (impl_generics, ty, constraints) = input.generics.split_for_impl();
    Some(quote! {
        impl #impl_generics #rt::RowFamily for #name #ty #constraints {
            type Row<'__shiori_parse> = #name #args;
        }
    })
}

fn last_type(t: &Type) -> Option<&Type> {
    let Type::Path(path) = t else {
        return None;
    };
    let PathArguments::AngleBracketed(args) = &path.path.segments.last()?.arguments else {
        return None;
    };
    let GenericArgument::Type(item) = args.args.last()? else {
        return None;
    };
    Some(item)
}
