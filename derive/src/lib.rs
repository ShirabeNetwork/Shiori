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
///
/// `#[parallel(inline)]` selects an array of inline tables, `key = [{ ... }]`.
/// If it is in a table, derive `TomlDecode` for the struct of that table as
/// well, and mark its field in the parent with `#[parallel(section)]`.
/// Only the generated decoder reads the selected inline rows. Serde reads
/// the surrounding metadata. Errors never trigger a general parser retry.
#[proc_macro_derive(TomlDecode, attributes(parallel))]
pub fn derive_decode(input: TokenStream) -> TokenStream {
    expand(parse_macro_input!(input as DeriveInput), false)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

/// Generate a direct decoder for a named-field row in a TOML array of tables,
/// or for an inline table. A field can have another type with this derive.
///
/// `#[parallel(serde)]` on the struct uses its Serde implementation for every
/// row instead. Fields can then have any type, such as a nested table.
#[proc_macro_derive(TomlRow, attributes(parallel))]
pub fn derive_row(input: TokenStream) -> TokenStream {
    expand(parse_macro_input!(input as DeriveInput), true)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

// The flag is `default` for a field and `deny_unknown_fields` for a struct.
fn serde_attrs(attrs: &[Attribute], mut name: String, container: bool) -> Result<(String, bool)> {
    let mut flag = false;
    for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if container && meta.path.is_ident("deny_unknown_fields") { flag = true; return Ok(()); }
            if !container {
                if meta.path.is_ident("rename") {
                    name = meta.value()?.parse::<LitStr>()?.value();
                    return Ok(());
                }
                if meta.path.is_ident("borrow") { return Ok(()); }
                if meta.path.is_ident("default") { flag = true; return Ok(()); }
            }
            Err(meta.error("unsupported Serde attribute on a generated decoder; use parallel(serde_rows) without TomlRow for a custom row"))
        })?;
    }
    Ok((name, flag))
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
    let deny = !serde_only && serde_attrs(&input.attrs, String::new(), true)?.1;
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
        let mut predicted = Vec::new();
        let mut members = Vec::new();
        let mut finish = Vec::new();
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
            ordered.push(quote! {
                if cursor.assignment(#prefix) {
                    #slot = Some(cursor.value::<#t>()?);
                    cursor.line_end()?;
                }
            });
            slots.push(quote! { let mut #slot = ::core::option::Option::<#t>::None; });
            predicted.push(quote! {
                if more && cursor.at_key(#key) {
                    #slot = Some(cursor.field(#key)?);
                    more = cursor.next_member()?;
                }
            });
            members.push(quote! { #key => cursor.fill(&mut #slot, #key)? });
            cases.push(quote! {
                #key => {
                    if #slot.is_some() {
                        return None;
                    }
                    #slot = Some(cursor.value()?);
                }
            });
            if default || optional {
                assign.push(quote! { #id: #slot.unwrap_or_default() });
                finish.push(quote! { #id: #slot.unwrap_or_default() });
            } else {
                assign.push(quote! { #id: #slot? });
                finish.push(quote! { #id: start.required(#slot, #key)? });
            }
        }
        let extra_row_field = if deny {
            quote!(return None)
        } else {
            quote!(unknown.skip_assignment(cursor, key)?)
        };
        let other = if deny {
            quote!(unknown.deny(cursor, key)?)
        } else {
            quote!(unknown.skip(cursor, key)?)
        };
        return Ok(quote! {
            #family
            impl #impl_generics #rt::__private::Field<'__shiori_parse> for #name #ty #constraints {
                fn read(cursor: &mut #rt::__private::Cursor<'__shiori_parse>) -> Option<Self> {
                    #rt::__private::take_table(cursor).ok()
                }
                fn take(cursor: &mut #rt::__private::Cursor<'__shiori_parse>)
                    -> ::core::result::Result<Self, #rt::__private::Fault>
                {
                    #rt::__private::take_table(cursor)
                }
            }
            impl #impl_generics #rt::TomlRow<'__shiori_parse> for #name #ty #constraints {
                #[inline]
                fn read(cursor: &mut #rt::__private::Cursor<'__shiori_parse>) -> Option<Self> {
                    // Consume the predicted fields once. Dispatch only the
                    // remaining assignments, including any quoted keys.
                    #(#slots)*
                    #(#ordered)*
                    if !cursor.end_of_row()? {
                        #[allow(unused_mut, unused_variables)]
                        let mut unknown = #rt::__private::Unknown::default();
                        loop {
                            let key = cursor.key()?;
                            match key.as_ref() { #(#cases,)* _ => #extra_row_field }
                            cursor.line_end()?;
                            if cursor.end_of_row()? {
                                break;
                            }
                        }
                    }
                    Some(Self { #(#assign),* })
                }

                #[inline]
                fn read_inline(cursor: &mut #rt::__private::Cursor<'__shiori_parse>)
                    -> ::core::result::Result<Self, #rt::__private::Fault>
                {
                    let start = *cursor;
                    #(#slots)*
                    let mut more = cursor.open()?;
                    // Producers usually keep the order of the fields. Take
                    // every member that is next in line, then look up the
                    // remaining ones by name. No value is read twice.
                    #(#predicted)*
                    if more {
                        #[allow(unused_mut)]
                        let mut unknown = #rt::__private::Unknown::default();
                        while more {
                            let key = cursor.name()?;
                            match key.as_ref() { #(#members,)* _ => #other }
                            more = cursor.next_member()?;
                        }
                    }
                    Ok(Self { #(#finish),* })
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
            let kind_name = kind.to_string();
            if kind_name == "section" {
                let section = &f.ty;
                plan = Some(inline(quote! {
                    type Row = <#section as #rt::__private::InlineRows<'__shiori_parse>>::Row;
                    fn path(keys: &mut ::std::vec::Vec<&'static str>) {
                        keys.push(#key);
                        <#section as #rt::__private::InlineRows<'__shiori_parse>>::path(keys);
                    }
                    fn fill(&mut self, rows: #rt::Chunks<Self::Row>) {
                        <#section as #rt::__private::InlineRows<'__shiori_parse>>::fill(&mut self.#id, rows);
                    }
                }));
                continue;
            }
            let inner = last_type(&f.ty).ok_or_else(|| {
                Error::new_spanned(&f.ty, "expected Vec<T>, Chunks<T> or BTreeMap<String,T>")
            })?;
            let body = match kind_name.as_str() {
                "inline" => {
                    plan = Some(inline(quote! {
                        type Row = #inner;
                        fn path(keys: &mut ::std::vec::Vec<&'static str>) {
                            keys.push(#key);
                        }
                        fn fill(&mut self, rows: #rt::Chunks<Self::Row>) {
                            self.#id = rows.into();
                        }
                    }));
                    continue;
                }
                "rows" | "serde_rows" | "array" => quote! {
                    let (mut doc, decoded, stats) =
                        #rt::__private::#kind::<Self, #inner>(input, parser, #key)?;
                    doc.#id = decoded.into();
                    Ok((doc, stats))
                },
                "tables" => quote! {
                    #rt::__private::tables::<Self, #inner>(
                        input, parser, #key, |doc, tables| doc.#id = tables
                    )
                },
                _ => {
                    return Err(Error::new_spanned(
                        kind,
                        "expected rows, serde_rows, inline, section, array or tables",
                    ));
                }
            };
            plan = Some(Plan {
                section: None,
                decode: quote! {
                    fn try_decode(input: #rt::Input<'__shiori_parse>, parser: #rt::Parser)
                        -> ::core::result::Result<(Self, #rt::Stats), #rt::Error>
                    {
                        #body
                    }
                },
            });
        }
    }
    let Plan { section, decode } = plan.ok_or_else(|| {
        Error::new_spanned(
            name,
            "mark one field with #[parallel(rows)], #[parallel(serde_rows)], #[parallel(inline)], #[parallel(section)], #[parallel(tables)] or #[parallel(array)]",
        )
    })?;
    let section = section.map(|items| {
        quote! {
            impl #impl_generics #rt::__private::InlineRows<'__shiori_parse> for #name #ty #constraints {
                #items
            }
        }
    });
    Ok(quote! {
        #section
        impl #impl_generics #rt::TomlDecode<'__shiori_parse> for #name #ty #constraints {
            #decode
        }
    })
}

struct Plan {
    /// How to reach an inline array from this struct.
    section: Option<Tokens>,
    decode: Tokens,
}

/// Both structs on the path to an inline array can be a root.
fn inline(section: Tokens) -> Plan {
    Plan {
        section: Some(section),
        decode: quote! {
            fn try_decode(input: ::shiori_parse::Input<'__shiori_parse>, parser: ::shiori_parse::Parser)
                -> ::core::result::Result<(Self, ::shiori_parse::Stats), ::shiori_parse::Error>
            {
                ::shiori_parse::__private::inline(input, parser)
            }
        },
    }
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
