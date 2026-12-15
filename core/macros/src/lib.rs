//! `#[called_by_game]`: marks a function the game's code calls (a
//! replacement, what a jump stub calls through `call_rust!`, a window
//! procedure or another callback handed to the game or to Windows) and runs
//! its body under the core's `guarded`. A panic there is logged, the player
//! is told and the game ends, instead of the panic crossing into the game's
//! code, where Rust aborts the process without a word (ADR
//! framework-succeeds-or-fails-as-a-whole).
use proc_macro::TokenStream;
use quote::{format_ident, quote};
use std::collections::BTreeMap;
use syn::{
    braced,
    ext::IdentExt,
    parenthesized,
    parse::{Parse, ParseStream},
    parse_macro_input,
    punctuated::Punctuated,
    Attribute, Expr, ExprLit, Ident, ItemFn, Lit, Path, ReturnType, Token, Type, Visibility,
};

#[proc_macro_attribute]
pub fn called_by_game(args: TokenStream, item: TokenStream) -> TokenStream {
    if !args.is_empty() {
        let args = proc_macro2::TokenStream::from(args);
        return syn::Error::new_spanned(args, "called_by_game takes no arguments").to_compile_error().into();
    }
    let mut function = parse_macro_input!(item as ItemFn);
    if function.sig.abi.is_none() {
        return syn::Error::new_spanned(&function.sig, "the game calls only an extern function").to_compile_error().into();
    }
    let name = function.sig.ident.to_string();
    let output = match &function.sig.output {
        ReturnType::Default => quote!(()),
        ReturnType::Type(_, ty) => quote!(#ty),
    };
    let body = &function.block;
    function.block = syn::parse_quote!({
        ::eu4_harmony_core_base::guarded(concat!(module_path!(), "::", #name), move || -> #output #body)
    });
    quote!(#function).into()
}

enum FieldKind {
    ReadOnly(Type),
    Mutable(Type),
    Embedded(Type),
    AddressOnly,
}

struct ObjectField {
    attrs: Vec<Attribute>,
    kind: FieldKind,
    name: Ident,
    offset: Expr,
}

impl Parse for ObjectField {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let attrs = input.call(Attribute::parse_outer)?;
        let (kind_tag, name) = if input.peek(Token![mut]) {
            input.parse::<Token![mut]>()?;
            ("mut", input.parse::<Ident>()?)
        } else if input.peek(Ident) && input.peek2(Ident) {
            let kw: Ident = input.parse()?;
            if kw == "sub" {
                ("sub", input.parse::<Ident>()?)
            } else if kw == "addr" {
                ("addr", input.parse::<Ident>()?)
            } else {
                return Err(syn::Error::new_spanned(kw, "expected `mut`, `sub`, `addr`, or field name"));
            }
        } else {
            ("ro", input.parse::<Ident>()?)
        };

        let kind = match kind_tag {
            "addr" => FieldKind::AddressOnly,
            "mut" => {
                input.parse::<Token![:]>()?;
                FieldKind::Mutable(input.parse()?)
            }
            "sub" => {
                input.parse::<Token![:]>()?;
                FieldKind::Embedded(input.parse()?)
            }
            _ => {
                input.parse::<Token![:]>()?;
                FieldKind::ReadOnly(input.parse()?)
            }
        };
        input.parse::<Token![@]>()?;
        let offset: Expr = input.parse()?;
        Ok(Self { attrs, kind, name, offset })
    }
}

struct NativeObjectDef {
    crate_path: Path,
    attrs: Vec<Attribute>,
    vis: Visibility,
    name: Ident,
    size: Option<Expr>,
    fields: Punctuated<ObjectField, Token![,]>,
}

impl Parse for NativeObjectDef {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let crate_path = if input.peek(Token![@]) {
            input.parse::<Token![@]>()?;
            input.parse::<Token![crate]>()?;
            input.parse::<Token![=]>()?;
            let path: Path = input.parse()?;
            input.parse::<Token![;]>()?;
            path
        } else {
            syn::parse_quote!(crate)
        };
        let attrs = input.call(Attribute::parse_outer)?;
        let vis: Visibility = input.parse()?;
        input.parse::<Token![struct]>()?;
        let name: Ident = input.parse()?;
        let size = if input.peek(syn::token::Paren) {
            let inner;
            parenthesized!(inner in input);
            let kw: Ident = inner.parse()?;
            if kw != "size" {
                return Err(syn::Error::new_spanned(kw, "expected `size`"));
            }
            inner.parse::<Token![=]>()?;
            let expr: Expr = inner.parse()?;
            if !inner.is_empty() {
                return Err(inner.error("unexpected token after size expression"));
            }
            Some(expr)
        } else {
            None
        };
        let content;
        braced!(content in input);
        let fields = content.parse_terminated(ObjectField::parse, Token![,])?;
        Ok(Self { crate_path, attrs, vis, name, size, fields })
    }
}

fn literal_usize(expr: &Expr) -> Option<usize> {
    if let Expr::Lit(ExprLit { lit: Lit::Int(int), .. }) = expr {
        int.base10_parse::<usize>().ok()
    } else {
        None
    }
}

/// Declares a strongly typed native game object handle wrapping a non-null
/// address (`NonZeroUsize`), generating:
/// - `UPPER_CASE` offset constants compatible with `Point::uses`;
/// - SEH-guarded readers (`obj.field(m)`) and zero-cost `#[inline(always)]`
///   hot-path readers (`unsafe { obj.field_raw() }`);
/// - writers (`obj.set_field(m, v)` / `unsafe { obj.set_field_raw(v) }`) for
///   `mut` fields;
/// - zero-dereference sub-object accessors (`obj.sub_field()`) for `sub` fields;
/// - zero-dereference address accessors (`obj.field_addr()`) for `addr` fields
///   (inline fixed-size tables or opaque embedded blocks);
/// - compile-time checks that no two declared fields share an offset.
#[proc_macro]
pub fn native_object(input: TokenStream) -> TokenStream {
    let def = parse_macro_input!(input as NativeObjectDef);
    let NativeObjectDef { crate_path, attrs, vis, name, size, fields } = def;
    let struct_cfg_attrs: Vec<&Attribute> = attrs.iter().filter(|a| a.path().is_ident("cfg")).collect();

    let mut consts = Vec::with_capacity(fields.len());
    let mut offset_entries = Vec::with_capacity(fields.len());
    let mut size_checks = Vec::with_capacity(fields.len());
    let mut methods = Vec::with_capacity(fields.len());
    let mut seen_literals: BTreeMap<usize, Ident> = BTreeMap::new();

    for field in &fields {
        let doc_attrs: Vec<&Attribute> = field.attrs.iter().filter(|a| a.path().is_ident("doc")).collect();
        let cfg_attrs: Vec<&Attribute> = field.attrs.iter().filter(|a| a.path().is_ident("cfg")).collect();
        let f_name = &field.name;
        let raw_ident_str = f_name.unraw().to_string();
        let f_offset = &field.offset;
        let upper = format_ident!("{}", raw_ident_str.to_ascii_uppercase(), span = f_name.span());

        if size.is_some() && raw_ident_str.eq_ignore_ascii_case("size") {
            return syn::Error::new_spanned(f_name, format!("field `{f_name}` collides with generated `pub const SIZE` in sized native_object `{name}`"))
                .to_compile_error()
                .into();
        }

        if cfg_attrs.is_empty() {
            if let Some(val) = literal_usize(f_offset) {
                if let Some(prev) = seen_literals.insert(val, f_name.clone()) {
                    return syn::Error::new_spanned(
                        f_offset,
                        format!("duplicate field offset {val:#x} in {name}: `{prev}` and `{f_name}` share the same offset"),
                    )
                    .to_compile_error()
                    .into();
                }
            }
        }

        consts.push(quote! {
            #(#doc_attrs)*
            #(#cfg_attrs)*
            pub const #upper: usize = #f_offset;
        });
        offset_entries.push(quote! {
            #(#cfg_attrs)*
            #name::#upper
        });

        match &field.kind {
            FieldKind::ReadOnly(f_ty) | FieldKind::Mutable(f_ty) => {
                size_checks.push(quote! {
                    #(#cfg_attrs)*
                    assert!(
                        matches!(
                            #name::#upper.checked_add(<#f_ty as #crate_path::layout::NativeValue>::SIZE),
                            Some(end) if end <= #name::SIZE
                        ),
                        concat!("field `", stringify!(#f_name), "` extends past struct size in ", stringify!(#name)),
                    );
                });
                let raw_name = format_ident!("{raw_ident_str}_raw", span = f_name.span());
                methods.push(quote! {
                    #(#doc_attrs)*
                    #(#cfg_attrs)*
                    #[inline]
                    pub fn #f_name(self, m: &#crate_path::memory::Memory) -> ::eu4_harmony_core_base::Result<#f_ty> {
                        self.read_at(m, Self::#upper)
                    }

                    #(#doc_attrs)*
                    ///
                    /// # Safety
                    /// `self` must point to a live, readable native object of this type.
                    #(#cfg_attrs)*
                    #[inline(always)]
                    pub unsafe fn #raw_name(self) -> #f_ty {
                        unsafe { self.read_raw_at(Self::#upper) }
                    }
                });
                if matches!(field.kind, FieldKind::Mutable(_)) {
                    let set_name = format_ident!("set_{raw_ident_str}", span = f_name.span());
                    let set_raw_name = format_ident!("set_{raw_ident_str}_raw", span = f_name.span());
                    methods.push(quote! {
                        #(#doc_attrs)*
                        #(#cfg_attrs)*
                        #[inline]
                        pub fn #set_name(self, m: &#crate_path::memory::Memory, value: #f_ty) -> ::eu4_harmony_core_base::Result<()> {
                            self.write_at(m, Self::#upper, value)
                        }

                        #(#doc_attrs)*
                        ///
                        /// # Safety
                        /// `self` must point to a live, writable native object of this type.
                        #(#cfg_attrs)*
                        #[inline(always)]
                        pub unsafe fn #set_raw_name(self, value: #f_ty) {
                            unsafe { self.write_raw_at(Self::#upper, value) }
                        }
                    });
                }
            }
            FieldKind::Embedded(f_ty) => {
                size_checks.push(quote! {
                    #(#cfg_attrs)*
                    assert!(
                        #name::#upper < #name::SIZE
                            && matches!(
                                #name::#upper.checked_add(<#f_ty as #crate_path::layout::NativeObject>::MIN_SIZE),
                                Some(end) if end <= #name::SIZE
                            ),
                        concat!("embedded field `", stringify!(#f_name), "` extends past struct size in ", stringify!(#name)),
                    );
                });
                methods.push(quote! {
                    #(#doc_attrs)*
                    #(#cfg_attrs)*
                    #[inline(always)]
                    pub const fn #f_name(self) -> #f_ty {
                        match self.0.get().checked_add(Self::#upper) {
                            Some(addr) => match ::core::num::NonZeroUsize::new(addr) {
                                Some(nz) => <#f_ty>::new(nz),
                                None => panic!("embedded native sub-object address is null"),
                            },
                            None => panic!("embedded native sub-object address overflow"),
                        }
                    }
                });
            }
            FieldKind::AddressOnly => {
                size_checks.push(quote! {
                    #(#cfg_attrs)*
                    assert!(
                        #name::#upper < #name::SIZE,
                        concat!("field `", stringify!(#f_name), "` exceeds struct size in ", stringify!(#name)),
                    );
                });
                let addr_name = format_ident!("{raw_ident_str}_addr", span = f_name.span());
                methods.push(quote! {
                    #(#doc_attrs)*
                    #(#cfg_attrs)*
                    #[inline(always)]
                    pub const fn #addr_name(self) -> usize {
                        match self.0.get().checked_add(Self::#upper) {
                            Some(addr) => addr,
                            None => panic!("inline native field address overflow"),
                        }
                    }
                });
            }
        }
    }

    let size_const = size.as_ref().map(|expr| {
        quote! {
            /// Total size in bytes of this native object in `eu4.exe` memory.
            pub const SIZE: usize = #expr;
        }
    });

    let min_size_const = size.as_ref().map(|_| {
        quote! {
            const MIN_SIZE: usize = Self::SIZE;
        }
    });

    let sized_impl_and_check = size.as_ref().map(|_| {
        quote! {
            #(#struct_cfg_attrs)*
            impl #crate_path::layout::SizedNativeObject for #name {
                const SIZE: usize = Self::SIZE;
            }

            #(#struct_cfg_attrs)*
            const _: () = {
                assert!(#name::SIZE > 0, concat!("native object size must be positive in ", stringify!(#name)));
                #(#size_checks)*
            };
        }
    });

    let unique_check = if offset_entries.len() >= 2 {
        quote! {
            #(#struct_cfg_attrs)*
            const _: () = {
                const OFFSETS: &[usize] = &[#(#offset_entries),*];
                let mut i = 0;
                while i < OFFSETS.len() {
                    let mut j = i + 1;
                    while j < OFFSETS.len() {
                        assert!(OFFSETS[i] != OFFSETS[j], concat!("duplicate field offset in ", stringify!(#name)));
                        j += 1;
                    }
                    i += 1;
                }
            };
        }
    } else {
        quote!()
    };

    quote! {
        #(#attrs)*
        #[repr(transparent)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #vis struct #name(::core::num::NonZeroUsize);

        // SAFETY: `#name` is `#[repr(transparent)]` around `NonZeroUsize`, so
        // `Option<#name>` has identical size, alignment, and null-niche layout
        // to `usize`.
        #(#struct_cfg_attrs)*
        unsafe impl #crate_path::layout::NativeObject for #name {
            #min_size_const

            #[inline(always)]
            fn from_addr(addr: usize) -> Option<Self> {
                Self::from_addr(addr)
            }

            #[inline(always)]
            fn addr(self) -> usize {
                self.0.get()
            }
        }

        #(#struct_cfg_attrs)*
        impl #name {
            #size_const
            #(#consts)*

            /// Wraps a known non-null native object address.
            #[inline(always)]
            pub const fn new(addr: ::core::num::NonZeroUsize) -> Self {
                Self(addr)
            }

            /// Wraps a raw native address, returning `None` for null (`0`).
            #[inline(always)]
            pub const fn from_addr(addr: usize) -> Option<Self> {
                match ::core::num::NonZeroUsize::new(addr) {
                    Some(nz) => Some(Self(nz)),
                    None => None,
                }
            }

            /// Raw address of this native object in `eu4.exe` memory.
            #[inline(always)]
            pub const fn addr(self) -> usize {
                self.0.get()
            }

            /// Reads a typed field at `offset` through SEH-guarded [`#crate_path::memory::Memory`].
            #[inline]
            pub fn read_at<V: #crate_path::layout::NativeValue>(self, m: &#crate_path::memory::Memory, offset: usize) -> ::eu4_harmony_core_base::Result<V> {
                let addr = self.0.get().checked_add(offset).ok_or_else(|| "native object address overflow".to_string())?;
                V::read_mem(m, addr)
            }

            /// Reads a typed field at `offset` directly without SEH overhead.
            ///
            /// # Safety
            /// `self.addr() + offset` must not overflow and must point to a valid,
            /// readable value of type `V`.
            #[inline(always)]
            pub unsafe fn read_raw_at<V: #crate_path::layout::NativeValue>(self, offset: usize) -> V {
                unsafe { V::read_raw(self.0.get().wrapping_add(offset)) }
            }

            /// Writes a typed field at `offset` through SEH-guarded in-process memory write.
            #[inline]
            pub fn write_at<V: #crate_path::layout::NativeWrite>(self, m: &#crate_path::memory::Memory, offset: usize, value: V) -> ::eu4_harmony_core_base::Result<()> {
                let addr = self.0.get().checked_add(offset).ok_or_else(|| "native object address overflow".to_string())?;
                V::write_mem(m, addr, value)
            }

            /// Writes a typed field at `offset` directly without SEH overhead.
            ///
            /// # Safety
            /// `self.addr() + offset` must not overflow and must point to a valid,
            /// writable value of type `V`.
            #[inline(always)]
            pub unsafe fn write_raw_at<V: #crate_path::layout::NativeWrite>(self, offset: usize, value: V) {
                unsafe { V::write_raw(self.0.get().wrapping_add(offset), value) }
            }

            /// Reads this object's vtable pointer through SEH-guarded [`#crate_path::memory::Memory`].
            #[inline]
            pub fn vtable(self, m: &#crate_path::memory::Memory) -> ::eu4_harmony_core_base::Result<usize> {
                m.ptr(self.0.get())
            }

            /// Checks whether this object's vtable matches the checked class RVA `class_rva`.
            #[inline]
            pub fn is_class(self, m: &#crate_path::memory::Memory, class_rva: usize) -> ::eu4_harmony_core_base::Result<bool> {
                Ok(m.ptr(self.0.get())? == m.at(class_rva))
            }

            #(#methods)*
        }

        #sized_impl_and_check
        #unique_check
    }
    .into()
}
