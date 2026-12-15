//! `#[called_by_game]`: marks a function the game's code calls (a
//! replacement, what a jump stub calls through `call_rust!`, a window
//! procedure or another callback handed to the game or to Windows) and runs
//! its body under the core's `guarded`. A panic there is logged, the player
//! is told and the game ends, instead of the panic crossing into the game's
//! code, where Rust aborts the process without a word (ADR
//! framework-succeeds-or-fails-as-a-whole).
use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::{
    braced,
    parse::{Parse, ParseStream},
    parse_macro_input, Attribute, Expr, Ident, ItemFn, ReturnType, Token, Type, Visibility,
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
    ReadOnly,
    Mutable,
    Embedded,
}

struct ObjectField {
    attrs: Vec<Attribute>,
    kind: FieldKind,
    name: Ident,
    ty: Type,
    offset: Expr,
}

impl Parse for ObjectField {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let attrs = input.call(Attribute::parse_outer)?;
        let kind = if input.peek(Token![mut]) {
            input.parse::<Token![mut]>()?;
            FieldKind::Mutable
        } else if input.peek(Ident) && input.peek2(Ident) {
            let kw: Ident = input.parse()?;
            if kw != "sub" {
                return Err(syn::Error::new_spanned(kw, "expected `mut`, `sub`, or field name"));
            }
            FieldKind::Embedded
        } else {
            FieldKind::ReadOnly
        };
        let name: Ident = input.parse()?;
        input.parse::<Token![:]>()?;
        let ty: Type = input.parse()?;
        input.parse::<Token![@]>()?;
        let offset: Expr = input.parse()?;
        Ok(Self { attrs, kind, name, ty, offset })
    }
}

struct NativeObjectDef {
    attrs: Vec<Attribute>,
    vis: Visibility,
    name: Ident,
    fields: Vec<ObjectField>,
}

impl Parse for NativeObjectDef {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let attrs = input.call(Attribute::parse_outer)?;
        let vis: Visibility = input.parse()?;
        input.parse::<Token![struct]>()?;
        let name: Ident = input.parse()?;
        let content;
        braced!(content in input);
        let mut fields = Vec::new();
        while !content.is_empty() {
            fields.push(content.parse()?);
            if content.peek(Token![,]) {
                content.parse::<Token![,]>()?;
            }
        }
        Ok(Self { attrs, vis, name, fields })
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
/// - a compile-time assertion that no two declared fields share an offset.
#[proc_macro]
pub fn native_object(input: TokenStream) -> TokenStream {
    let def = parse_macro_input!(input as NativeObjectDef);
    let NativeObjectDef { attrs, vis, name, fields } = def;

    let mut consts = Vec::with_capacity(fields.len());
    let mut const_names = Vec::with_capacity(fields.len());
    let mut methods = Vec::with_capacity(fields.len());

    for field in &fields {
        let f_attrs = &field.attrs;
        let f_name = &field.name;
        let f_ty = &field.ty;
        let f_offset = &field.offset;
        let upper = format_ident!("{}", f_name.to_string().to_ascii_uppercase());
        consts.push(quote! {
            #(#f_attrs)*
            pub const #upper: usize = #f_offset;
        });
        const_names.push(upper.clone());

        match field.kind {
            FieldKind::ReadOnly | FieldKind::Mutable => {
                let raw_name = format_ident!("{}_raw", f_name);
                methods.push(quote! {
                    #(#f_attrs)*
                    #[inline]
                    pub fn #f_name(self, m: &crate::memory::Memory) -> ::eu4_harmony_core_base::Result<#f_ty> {
                        self.read_at(m, Self::#upper)
                    }

                    #(#f_attrs)*
                    ///
                    /// # Safety
                    /// `self` must point to a live, readable native object of this type.
                    #[inline(always)]
                    pub unsafe fn #raw_name(self) -> #f_ty {
                        unsafe { self.raw_at(Self::#upper) }
                    }
                });
                if matches!(field.kind, FieldKind::Mutable) {
                    let set_name = format_ident!("set_{}", f_name);
                    let set_raw_name = format_ident!("set_{}_raw", f_name);
                    methods.push(quote! {
                        #(#f_attrs)*
                        #[inline]
                        pub fn #set_name(self, m: &crate::memory::Memory, value: #f_ty) -> ::eu4_harmony_core_base::Result<()> {
                            self.write_at(m, Self::#upper, value)
                        }

                        #(#f_attrs)*
                        ///
                        /// # Safety
                        /// `self` must point to a live, writable native object of this type.
                        #[inline(always)]
                        pub unsafe fn #set_raw_name(self, value: #f_ty) {
                            unsafe { self.write_raw_at(Self::#upper, value) }
                        }
                    });
                }
            }
            FieldKind::Embedded => {
                methods.push(quote! {
                    #(#f_attrs)*
                    #[inline(always)]
                    pub const fn #f_name(self) -> #f_ty {
                        <#f_ty>::new(
                            ::core::num::NonZeroUsize::new(self.0.get() + Self::#upper)
                                .expect("embedded native sub-object address overflow"),
                        )
                    }
                });
            }
        }
    }

    let unique_check = if const_names.len() >= 2 {
        quote! {
            const _: () = {
                const OFFSETS: &[usize] = &[#(#name::#const_names),*];
                let mut i = 0;
                while i < OFFSETS.len() {
                    let mut j = i + 1;
                    while j < OFFSETS.len() {
                        assert!(OFFSETS[i] != OFFSETS[j], "duplicate field offset in native_object!");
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

        impl crate::layout::NativeObject for #name {
            #[inline(always)]
            fn from_addr(addr: usize) -> Option<Self> {
                Self::from_addr(addr)
            }

            #[inline(always)]
            fn addr(self) -> usize {
                self.0.get()
            }
        }

        impl #name {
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

            /// Reads a typed field at `offset` through SEH-guarded [`crate::memory::Memory`].
            #[inline]
            pub fn read_at<V: crate::layout::NativeValue>(self, m: &crate::memory::Memory, offset: usize) -> ::eu4_harmony_core_base::Result<V> {
                V::read_mem(m, self.0.get() + offset)
            }

            /// Reads a typed field at `offset` directly without SEH overhead.
            ///
            /// # Safety
            /// `self.addr() + offset` must be a valid, readable value of type `V`.
            #[inline(always)]
            pub unsafe fn raw_at<V: crate::layout::NativeValue>(self, offset: usize) -> V {
                unsafe { V::read_raw(self.0.get() + offset) }
            }

            /// Writes a typed field at `offset` through SEH-guarded in-process memory write.
            #[inline]
            pub fn write_at<V: crate::layout::NativeWrite>(self, m: &crate::memory::Memory, offset: usize, value: V) -> ::eu4_harmony_core_base::Result<()> {
                V::write_mem(m, self.0.get() + offset, value)
            }

            /// Writes a typed field at `offset` directly without SEH overhead.
            ///
            /// # Safety
            /// `self.addr() + offset` must be a valid, writable value of type `V`.
            #[inline(always)]
            pub unsafe fn write_raw_at<V: crate::layout::NativeWrite>(self, offset: usize, value: V) {
                unsafe { V::write_raw(self.0.get() + offset, value) }
            }

            /// Reads this object's vtable pointer through SEH-guarded [`crate::memory::Memory`].
            #[inline]
            pub fn vtable(self, m: &crate::memory::Memory) -> ::eu4_harmony_core_base::Result<usize> {
                m.ptr(self.0.get())
            }

            /// Checks whether this object's vtable matches the checked class RVA `class_rva`.
            #[inline]
            pub fn is_class(self, m: &crate::memory::Memory, class_rva: usize) -> ::eu4_harmony_core_base::Result<bool> {
                Ok(m.ptr(self.0.get())? == m.at(class_rva))
            }

            #(#methods)*
        }

        #unique_check
    }
    .into()
}
