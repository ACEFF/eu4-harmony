//! Strongly typed native game-object handles and dual-mode field access.
//!
//! Native C++ objects in `eu4.exe` are represented as zero-cost `#[repr(transparent)]`
//! wrappers around [`core::num::NonZeroUsize`], declared via [`eu4_harmony_core_macros::native_object`].
//! Each declared field exposes:
//! - an uppercase offset constant (`Obj::FIELD`) compatible with `Point::uses`;
//! - an SEH-guarded reader (`obj.field(m)`) for cold/capability/session/repair paths;
//! - an `#[inline(always)]` raw reader (`unsafe { obj.field_raw() }`) for hot-path
//!   `speed` inner loops, using unaligned reads so packed game fields remain sound
//!   with zero codegen overhead on x86-64.
use crate::{
    containers,
    memory::Memory,
    objects::{campaign::Tag, list},
};
use core::{marker::PhantomData, num::NonZeroUsize};
use eu4_harmony_core_base::Result;

/// Re-exported proc-macro entry point so crates outside `core/native` can
/// declare module-local typed handles via `eu4_harmony_core_native::native_object!`.
#[doc(hidden)]
pub use eu4_harmony_core_macros::native_object as __native_object_impl;

/// Declares a strongly typed native game object handle from any crate depending
/// on `eu4-harmony-core-native`.
#[macro_export]
macro_rules! native_object {
    ($($tt:tt)*) => {
        $crate::layout::__native_object_impl! {
            @crate = $crate;
            $($tt)*
        }
    };
}

/// Aligned non-null sentinel address inside the Windows 64 KiB null-guard page
/// for unit tests that construct dummy handles without dereferencing them.
#[cfg(any(test, feature = "testing"))]
pub const DUMMY_ADDR: std::num::NonZeroUsize = std::num::NonZeroUsize::new(0x10).unwrap();

/// Marker trait implemented by every strongly typed native game-object handle.
///
/// # Safety
/// Implementors MUST be `#[repr(transparent)]` around [`core::num::NonZeroUsize`]
/// (or layout-identical with the exact same `0` null-niche representation), so
/// `Option<Self>` has the same size, alignment, and bit-level representation as
/// `usize` (`0` = `None`, non-zero = `Some(addr)`).
pub unsafe trait NativeObject: Copy + Sized {
    /// Wraps a raw address, returning `None` for null (`0`).
    fn from_addr(addr: usize) -> Option<Self>;
    /// Raw address of this native object in `eu4.exe` memory.
    fn addr(self) -> usize;
}

/// Marker trait for a [`NativeObject`] whose total inline byte size in
/// `eu4.exe` memory is known (declared via `native_object! { pub struct Foo (size = 0x...) { ... } }`).
///
/// Used as the element stride by [`StructVec<T>`].
pub trait SizedNativeObject: NativeObject {
    /// Total size in bytes of one inline element in `eu4.exe` memory.
    const SIZE: usize;
}

/// A value readable from a native game object field, both through SEH-guarded
/// [`Memory`] and via direct hot-path dereference.
pub trait NativeValue: Sized {
    /// Size in bytes of this value in `eu4.exe` memory (used as element stride
    /// by [`ValVec`] and [`InlineArray`]).
    const SIZE: usize;

    /// Reads a value at `addr` through SEH-guarded [`Memory`].
    fn read_mem(m: &Memory, addr: usize) -> Result<Self>;

    /// Reads a value directly from `addr` without SEH overhead.
    ///
    /// # Safety
    /// `addr` must point to a valid, readable value of this type in live game memory.
    unsafe fn read_raw(addr: usize) -> Self;
}

/// A value writable to a mutable native game object field.
pub trait NativeWrite: NativeValue {
    /// Writes `value` at `addr` through SEH-guarded in-process memory write.
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()>;

    /// Writes `value` directly to `addr` without SEH overhead.
    ///
    /// # Safety
    /// `addr` must point to a valid, writable value of this type in live game memory.
    unsafe fn write_raw(addr: usize, value: Self);
}

impl NativeValue for u8 {
    const SIZE: usize = 1;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        m.u8(addr)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const u8) }
    }
}

impl NativeWrite for u8 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &[value])
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut u8, value) }
    }
}

impl NativeValue for bool {
    const SIZE: usize = 1;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        Ok(m.u8(addr)? != 0)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const u8) != 0 }
    }
}

impl NativeWrite for bool {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &[u8::from(value)])
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut u8, u8::from(value)) }
    }
}

impl NativeValue for u16 {
    const SIZE: usize = 2;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        m.u16(addr)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const u16) }
    }
}

impl NativeWrite for u16 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut u16, value) }
    }
}

impl NativeValue for u32 {
    const SIZE: usize = 4;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        m.u32(addr)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const u32) }
    }
}

impl NativeWrite for u32 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut u32, value) }
    }
}

impl NativeValue for i32 {
    const SIZE: usize = 4;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        m.i32(addr)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const i32) }
    }
}

impl NativeWrite for i32 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut i32, value) }
    }
}

impl NativeValue for u64 {
    const SIZE: usize = 8;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        m.u64(addr)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const u64) }
    }
}

impl NativeWrite for u64 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut u64, value) }
    }
}

impl NativeValue for i64 {
    const SIZE: usize = 8;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        Ok(m.u64(addr)? as i64)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const i64) }
    }
}

impl NativeWrite for i64 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut i64, value) }
    }
}

impl NativeValue for usize {
    const SIZE: usize = std::mem::size_of::<usize>();

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        m.ptr(addr)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const usize) }
    }
}

impl NativeWrite for usize {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut usize, value) }
    }
}

impl NativeValue for f32 {
    const SIZE: usize = 4;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        Ok(f32::from_bits(m.u32(addr)?))
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const f32) }
    }
}

impl NativeWrite for f32 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_bits().to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut f32, value) }
    }
}

impl NativeValue for f64 {
    const SIZE: usize = 8;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        Ok(f64::from_bits(m.u64(addr)?))
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const f64) }
    }
}

impl NativeWrite for f64 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_bits().to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut f64, value) }
    }
}

impl NativeValue for Tag {
    const SIZE: usize = 8;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        Ok(Tag(m.u64(addr)?))
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        Tag(unsafe { std::ptr::read_unaligned(addr as *const u64) })
    }
}

impl NativeWrite for Tag {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.0.to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut u64, value.0) }
    }
}

impl<T: NativeObject> NativeValue for Option<T> {
    const SIZE: usize = std::mem::size_of::<usize>();

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        Ok(T::from_addr(m.ptr(addr)?))
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        T::from_addr(unsafe { std::ptr::read_unaligned(addr as *const usize) })
    }
}

impl<T: NativeObject> NativeWrite for Option<T> {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.map_or(0usize, T::addr).to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut usize, value.map_or(0usize, T::addr)) }
    }
}

/// Reads a `std::vector<T*>` (`begin` at `+0`, `end` at `+8`) through SEH-guarded
/// [`Memory`], preserving slot indices as `Option<T>`.
pub fn read_ptr_vec_slots<T: NativeObject>(m: &Memory, vec_addr: usize, most: usize) -> Result<Vec<Option<T>>> {
    Ok(containers::pointers(m, vec_addr, most)?.into_iter().map(T::from_addr).collect())
}

/// Reads non-null elements of a `std::vector<T*>` through SEH-guarded [`Memory`].
pub fn read_ptr_vec<T: NativeObject>(m: &Memory, vec_addr: usize, most: usize) -> Result<Vec<T>> {
    Ok(containers::pointers(m, vec_addr, most)?.into_iter().filter_map(T::from_addr).collect())
}

/// Reads a Clausewitz `CArray<T*>` (`data` at `+8`, `count: i32` at `+0x14`)
/// through SEH-guarded [`Memory`], preserving slot indices as `Option<T>`.
pub fn read_carray_slots<T: NativeObject>(m: &Memory, array_addr: usize, most: usize) -> Result<Vec<Option<T>>> {
    Ok(containers::array(m, array_addr, most)?.into_iter().map(T::from_addr).collect())
}

/// Reads non-null elements of a Clausewitz `CArray<T*>` through SEH-guarded [`Memory`].
pub fn read_carray<T: NativeObject>(m: &Memory, array_addr: usize, most: usize) -> Result<Vec<T>> {
    Ok(containers::array(m, array_addr, most)?.into_iter().filter_map(T::from_addr).collect())
}

/// Returns `(base_ptr, count)` for a native `std::vector<T*>` (`begin` at `+0`,
/// `end` at `+8`) without SEH overhead. Returns `None` when empty or malformed.
///
/// # Safety
/// `vec_addr` must point to a live, readable `std::vector<T*>` header.
#[inline(always)]
pub unsafe fn raw_ptr_vec_bounds(vec_addr: usize) -> Option<(usize, usize)> {
    let begin = unsafe { std::ptr::read_unaligned(vec_addr as *const usize) };
    let end = unsafe { std::ptr::read_unaligned((vec_addr + 8) as *const usize) };
    if begin == 0 || end <= begin {
        return None;
    }
    let bytes = end - begin;
    if !bytes.is_multiple_of(8) {
        return None;
    }
    Some((begin, bytes / 8))
}

/// Returns a raw `&[Option<T>]` slice over a native `std::vector<T*>` without
/// copying or SEH overhead. Returns an empty slice when empty, misaligned, or
/// malformed.
///
/// # Safety
/// `vec_addr` must point to a live `std::vector<T*>` whose backing buffer stays
/// valid and unmutated for `'a`.
#[inline(always)]
pub unsafe fn raw_ptr_vec_slice<'a, T: NativeObject>(vec_addr: usize) -> &'a [Option<T>] {
    const {
        assert!(std::mem::size_of::<Option<T>>() == std::mem::size_of::<usize>());
        assert!(std::mem::align_of::<Option<T>>() == std::mem::align_of::<usize>());
    }
    let Some((begin, count)) = (unsafe { raw_ptr_vec_bounds(vec_addr) }) else {
        return &[];
    };
    let Some(bytes) = count.checked_mul(std::mem::size_of::<Option<T>>()) else {
        return &[];
    };
    if !begin.is_multiple_of(std::mem::align_of::<Option<T>>()) || bytes > isize::MAX as usize {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(begin as *const Option<T>, count) }
}

/// Returns `(data_ptr, count)` for a native Clausewitz `CArray<T*>` (`data` at
/// `+8`, `count: i32` at `+0x14`) without SEH overhead.
///
/// # Safety
/// `array_addr` must point to a live, readable `CArray<T*>` header.
#[inline(always)]
pub unsafe fn raw_carray_bounds(array_addr: usize) -> Option<(usize, usize)> {
    let data = unsafe { std::ptr::read_unaligned((array_addr + containers::ARRAY_DATA) as *const usize) };
    let count = unsafe { std::ptr::read_unaligned((array_addr + containers::ARRAY_COUNT) as *const i32) };
    if data == 0 || count <= 0 {
        return None;
    }
    Some((data, count as usize))
}

/// Returns a raw `&[Option<T>]` slice over a native Clausewitz `CArray<T*>`
/// without copying or SEH overhead. Returns an empty slice when empty,
/// misaligned, or malformed.
///
/// # Safety
/// `array_addr` must point to a live `CArray<T*>` whose backing buffer stays
/// valid and unmutated for `'a`.
#[inline(always)]
pub unsafe fn raw_carray_slice<'a, T: NativeObject>(array_addr: usize) -> &'a [Option<T>] {
    const {
        assert!(std::mem::size_of::<Option<T>>() == std::mem::size_of::<usize>());
        assert!(std::mem::align_of::<Option<T>>() == std::mem::align_of::<usize>());
    }
    let Some((data, count)) = (unsafe { raw_carray_bounds(array_addr) }) else {
        return &[];
    };
    let Some(bytes) = count.checked_mul(std::mem::size_of::<Option<T>>()) else {
        return &[];
    };
    if !data.is_multiple_of(std::mem::align_of::<Option<T>>()) || bytes > isize::MAX as usize {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(data as *const Option<T>, count) }
}

crate::native_object! {
    /// Embedded Clausewitz doubly linked list header (`objects::list`).
    pub struct NativeList {
        /// First node pointer (`0` when empty).
        head: usize @ 0x00,
        /// Last node pointer (`0` when empty).
        tail: usize @ 0x08,
        /// Number of nodes in the list (`i32`).
        count: i32 @ 0x10,
        /// Nonzero while the list is currently being walked.
        changing: bool @ 0x14,
    }
}

crate::native_object! {
    /// Embedded MSVC `std::vector` header (`begin`, `end`, `capacity`).
    pub struct NativeVec {
        /// Pointer to the first element (`0` when empty/unallocated).
        begin: usize @ 0x00,
        /// One-past-the-end pointer.
        end: usize @ 0x08,
        /// End of allocated capacity pointer.
        cap: usize @ 0x10,
    }
}

impl NativeVec {
    /// Reads `(begin, end)` through SEH-guarded [`Memory`].
    #[inline]
    pub fn bounds(self, m: &Memory) -> Result<(usize, usize)> {
        Ok((self.begin(m)?, self.end(m)?))
    }

    /// Reads raw pointer elements of a `std::vector<*>` through SEH-guarded [`Memory`].
    #[inline]
    pub fn pointers(self, m: &Memory, most: usize) -> Result<Vec<usize>> {
        containers::pointers(m, self.addr(), most)
    }

    /// Reads a `std::vector<T*>` through SEH-guarded [`Memory`], preserving null slots.
    #[inline]
    pub fn typed_slots<T: NativeObject>(self, m: &Memory, most: usize) -> Result<Vec<Option<T>>> {
        read_ptr_vec_slots(m, self.addr(), most)
    }

    /// Reads non-null elements of a `std::vector<T*>` through SEH-guarded [`Memory`].
    #[inline]
    pub fn typed<T: NativeObject>(self, m: &Memory, most: usize) -> Result<Vec<T>> {
        read_ptr_vec(m, self.addr(), most)
    }

    /// Returns `(begin, count)` for a `std::vector<T*>` without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `std::vector<T*>` header.
    #[inline(always)]
    pub unsafe fn raw_bounds(self) -> Option<(usize, usize)> {
        unsafe { raw_ptr_vec_bounds(self.addr()) }
    }

    /// Returns a zero-copy `&[Option<T>]` slice over a `std::vector<T*>` without
    /// SEH overhead, tying the slice lifetime to `&self`.
    ///
    /// # Safety
    /// `self` must point to a live `std::vector<T*>` whose backing buffer stays
    /// valid and unmutated while the returned slice is in use.
    #[inline(always)]
    pub unsafe fn raw_slice<T: NativeObject>(&self) -> &[Option<T>] {
        unsafe { raw_ptr_vec_slice(self.addr()) }
    }
}

crate::native_object! {
    /// Embedded Clausewitz `CArray` header (`data` at `+0x08`, `count: i32` at `+0x14`).
    pub struct NativeCArray {
        /// Pointer to the backing data buffer.
        data: usize @ 0x08,
        /// Allocated capacity (`i32`).
        capacity: i32 @ 0x10,
        /// Current element count (`i32`).
        count: i32 @ 0x14,
    }
}

impl NativeCArray {
    /// Reads raw pointer elements of a `CArray<*>` through SEH-guarded [`Memory`].
    #[inline]
    pub fn pointers(self, m: &Memory, most: usize) -> Result<Vec<usize>> {
        containers::array(m, self.addr(), most)
    }

    /// Reads a `CArray<T*>` through SEH-guarded [`Memory`], preserving null slots.
    #[inline]
    pub fn typed_slots<T: NativeObject>(self, m: &Memory, most: usize) -> Result<Vec<Option<T>>> {
        read_carray_slots(m, self.addr(), most)
    }

    /// Reads non-null elements of a `CArray<T*>` through SEH-guarded [`Memory`].
    #[inline]
    pub fn typed<T: NativeObject>(self, m: &Memory, most: usize) -> Result<Vec<T>> {
        read_carray(m, self.addr(), most)
    }

    /// Returns `(data_ptr, count)` for a `CArray<T*>` without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `CArray<T*>` header.
    #[inline(always)]
    pub unsafe fn raw_bounds(self) -> Option<(usize, usize)> {
        unsafe { raw_carray_bounds(self.addr()) }
    }

    /// Returns a zero-copy `&[Option<T>]` slice over a `CArray<T*>` without
    /// SEH overhead, tying the slice lifetime to `&self`.
    ///
    /// # Safety
    /// `self` must point to a live `CArray<T*>` whose backing buffer stays
    /// valid and unmutated while the returned slice is in use.
    #[inline(always)]
    pub unsafe fn raw_slice<T: NativeObject>(&self) -> &[Option<T>] {
        unsafe { raw_carray_slice(self.addr()) }
    }
}

macro_rules! impl_typed_container_handle {
    ($name:ident < $param:ident $(, const $c:ident : usize)? >) => {
        impl<$param $(, const $c: usize)?> Clone for $name<$param $(, $c)?> {
            #[inline(always)]
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<$param $(, const $c: usize)?> Copy for $name<$param $(, $c)?> {}

        impl<$param $(, const $c: usize)?> std::fmt::Debug for $name<$param $(, $c)?> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.0).finish()
            }
        }

        impl<$param $(, const $c: usize)?> PartialEq for $name<$param $(, $c)?> {
            #[inline(always)]
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }

        impl<$param $(, const $c: usize)?> Eq for $name<$param $(, $c)?> {}

        impl<$param $(, const $c: usize)?> PartialOrd for $name<$param $(, $c)?> {
            #[inline(always)]
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        impl<$param $(, const $c: usize)?> Ord for $name<$param $(, $c)?> {
            #[inline(always)]
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                self.0.cmp(&other.0)
            }
        }

        impl<$param $(, const $c: usize)?> std::hash::Hash for $name<$param $(, $c)?> {
            #[inline(always)]
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.0.hash(state);
            }
        }

        // SAFETY: `#[repr(transparent)]` around `NonZeroUsize` with a zero-sized `PhantomData`.
        unsafe impl<$param $(, const $c: usize)?> NativeObject for $name<$param $(, $c)?> {
            #[inline(always)]
            fn from_addr(addr: usize) -> Option<Self> {
                Self::from_addr(addr)
            }

            #[inline(always)]
            fn addr(self) -> usize {
                self.0.get()
            }
        }

        impl<$param $(, const $c: usize)?> $name<$param $(, $c)?> {
            /// Wraps a known non-null container address.
            #[inline(always)]
            pub const fn new(addr: NonZeroUsize) -> Self {
                Self(addr, PhantomData)
            }

            /// Wraps a raw container address, returning `None` for null (`0`).
            #[inline(always)]
            pub const fn from_addr(addr: usize) -> Option<Self> {
                match NonZeroUsize::new(addr) {
                    Some(nz) => Some(Self(nz, PhantomData)),
                    None => None,
                }
            }

            /// Raw address of this embedded container header in `eu4.exe` memory.
            #[inline(always)]
            pub const fn addr(self) -> usize {
                self.0.get()
            }
        }
    };
}

/// Strongly typed handle to an embedded `std::vector<T*>` (`begin` at `+0`, `end` at `+8`).
#[repr(transparent)]
pub struct PtrVec<T>(NonZeroUsize, PhantomData<fn() -> T>);
impl_typed_container_handle!(PtrVec<T>);

impl<T: NativeObject> PtrVec<T> {
    /// Reads `begin` pointer through SEH-guarded [`Memory`].
    #[inline]
    pub fn begin(self, m: &Memory) -> Result<usize> {
        m.ptr(self.addr())
    }

    /// Reads `end` pointer through SEH-guarded [`Memory`].
    #[inline]
    pub fn end(self, m: &Memory) -> Result<usize> {
        let end_addr = self.addr().checked_add(8).ok_or_else(|| "PtrVec end address overflow".to_string())?;
        m.ptr(end_addr)
    }

    /// Reads `(begin, end)` through SEH-guarded [`Memory`].
    #[inline]
    pub fn bounds(self, m: &Memory) -> Result<(usize, usize)> {
        Ok((self.begin(m)?, self.end(m)?))
    }

    /// Reads every pointer slot through SEH-guarded [`Memory`], preserving null slots.
    #[inline]
    pub fn slots(self, m: &Memory, most: usize) -> Result<Vec<Option<T>>> {
        read_ptr_vec_slots(m, self.addr(), most)
    }

    /// Reads non-null element handles through SEH-guarded [`Memory`].
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<T>> {
        read_ptr_vec(m, self.addr(), most)
    }

    /// Returns `(begin, count)` without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `std::vector<T*>` header.
    #[inline(always)]
    pub unsafe fn raw_bounds(self) -> Option<(usize, usize)> {
        unsafe { raw_ptr_vec_bounds(self.addr()) }
    }

    /// Returns a zero-copy `&[Option<T>]` slice without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live `std::vector<T*>` whose backing buffer stays
    /// valid and unmutated while the returned slice is in use.
    #[inline(always)]
    pub unsafe fn raw_slice(&self) -> &[Option<T>] {
        unsafe { raw_ptr_vec_slice(self.addr()) }
    }
}

/// Strongly typed handle to an embedded `std::vector<V>` of inline scalar values.
#[repr(transparent)]
pub struct ValVec<V>(NonZeroUsize, PhantomData<fn() -> V>);
impl_typed_container_handle!(ValVec<V>);

impl<V: NativeValue> ValVec<V> {
    /// Reads `begin` pointer through SEH-guarded [`Memory`].
    #[inline]
    pub fn begin(self, m: &Memory) -> Result<usize> {
        m.ptr(self.addr())
    }

    /// Reads `end` pointer through SEH-guarded [`Memory`].
    #[inline]
    pub fn end(self, m: &Memory) -> Result<usize> {
        let end_addr = self.addr().checked_add(8).ok_or_else(|| "ValVec end address overflow".to_string())?;
        m.ptr(end_addr)
    }

    /// Reads `(begin, end)` through SEH-guarded [`Memory`].
    #[inline]
    pub fn bounds(self, m: &Memory) -> Result<(usize, usize)> {
        Ok((self.begin(m)?, self.end(m)?))
    }

    /// Returns the number of `V` elements bounded by `most`.
    #[inline]
    pub fn len(self, m: &Memory, most: usize) -> Result<usize> {
        const { assert!(V::SIZE > 0) };
        let (begin, end) = self.bounds(m)?;
        containers::span(begin, end, V::SIZE, most)
    }

    /// Reads the element at `index`, returning `Ok(None)` when out of bounds.
    #[inline]
    pub fn get(self, m: &Memory, index: usize, most: usize) -> Result<Option<V>> {
        const { assert!(V::SIZE > 0) };
        let (begin, end) = self.bounds(m)?;
        let count = containers::span(begin, end, V::SIZE, most)?;
        if index >= count {
            return Ok(None);
        }
        let addr = index.checked_mul(V::SIZE).and_then(|off| begin.checked_add(off)).ok_or_else(|| "ValVec element address overflow".to_string())?;
        Ok(Some(V::read_mem(m, addr)?))
    }

    /// Reads all elements through SEH-guarded [`Memory`], bounded by `most`.
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<V>> {
        const { assert!(V::SIZE > 0) };
        let (begin, end) = self.bounds(m)?;
        let count = containers::span(begin, end, V::SIZE, most)?;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let addr = i.checked_mul(V::SIZE).and_then(|off| begin.checked_add(off)).ok_or_else(|| "ValVec element address overflow".to_string())?;
            out.push(V::read_mem(m, addr)?);
        }
        Ok(out)
    }
}

/// Strongly typed handle to an embedded `std::vector<Struct>` whose inline
/// elements each occupy `T::SIZE` bytes and are accessed as typed handle `T`.
#[repr(transparent)]
pub struct StructVec<T>(NonZeroUsize, PhantomData<fn() -> T>);
impl_typed_container_handle!(StructVec<T>);

impl<T: SizedNativeObject> StructVec<T> {
    /// Reads `begin` pointer through SEH-guarded [`Memory`].
    #[inline]
    pub fn begin(self, m: &Memory) -> Result<usize> {
        m.ptr(self.addr())
    }

    /// Reads `end` pointer through SEH-guarded [`Memory`].
    #[inline]
    pub fn end(self, m: &Memory) -> Result<usize> {
        let end_addr = self.addr().checked_add(8).ok_or_else(|| "StructVec end address overflow".to_string())?;
        m.ptr(end_addr)
    }

    /// Reads `(begin, end)` through SEH-guarded [`Memory`].
    #[inline]
    pub fn bounds(self, m: &Memory) -> Result<(usize, usize)> {
        Ok((self.begin(m)?, self.end(m)?))
    }

    /// Returns the number of `T::SIZE`-byte structs bounded by `most`.
    #[inline]
    pub fn len(self, m: &Memory, most: usize) -> Result<usize> {
        const { assert!(T::SIZE > 0) };
        let (begin, end) = self.bounds(m)?;
        containers::span(begin, end, T::SIZE, most)
    }

    /// Returns the typed handle for element `index`, or `Ok(None)` if out of bounds.
    #[inline]
    pub fn get(self, m: &Memory, index: usize, most: usize) -> Result<Option<T>> {
        const { assert!(T::SIZE > 0) };
        let (begin, end) = self.bounds(m)?;
        let count = containers::span(begin, end, T::SIZE, most)?;
        if index >= count {
            return Ok(None);
        }
        let addr = index.checked_mul(T::SIZE).and_then(|off| begin.checked_add(off)).ok_or_else(|| "StructVec element address overflow".to_string())?;
        Ok(T::from_addr(addr))
    }

    /// Returns typed handles for every element, bounded by `most`.
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<T>> {
        const { assert!(T::SIZE > 0) };
        let (begin, end) = self.bounds(m)?;
        let count = containers::span(begin, end, T::SIZE, most)?;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let addr = i.checked_mul(T::SIZE).and_then(|off| begin.checked_add(off)).ok_or_else(|| "StructVec element address overflow".to_string())?;
            if let Some(elem) = T::from_addr(addr) {
                out.push(elem);
            }
        }
        Ok(out)
    }
}

/// Strongly typed handle to an embedded Clausewitz `CArray<T*>` (`data` at
/// `+0x08`, `count: i32` at `+0x14`).
#[repr(transparent)]
pub struct PtrCArray<T>(NonZeroUsize, PhantomData<fn() -> T>);
impl_typed_container_handle!(PtrCArray<T>);

impl<T: NativeObject> PtrCArray<T> {
    /// Reads the backing data buffer pointer (`+0x08`).
    #[inline]
    pub fn data(self, m: &Memory) -> Result<usize> {
        let addr = self.addr().checked_add(containers::ARRAY_DATA).ok_or_else(|| "PtrCArray data address overflow".to_string())?;
        m.ptr(addr)
    }

    /// Reads the element count (`i32` at `+0x14`).
    #[inline]
    pub fn count(self, m: &Memory) -> Result<i32> {
        let addr = self.addr().checked_add(containers::ARRAY_COUNT).ok_or_else(|| "PtrCArray count address overflow".to_string())?;
        m.i32(addr)
    }

    /// Reads every slot through SEH-guarded [`Memory`], preserving null slots.
    #[inline]
    pub fn slots(self, m: &Memory, most: usize) -> Result<Vec<Option<T>>> {
        read_carray_slots(m, self.addr(), most)
    }

    /// Reads non-null element handles through SEH-guarded [`Memory`].
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<T>> {
        read_carray(m, self.addr(), most)
    }

    /// Reads the element at `index`, returning `Ok(None)` when out of bounds or null.
    #[inline]
    pub fn get(self, m: &Memory, index: usize, most: usize) -> Result<Option<T>> {
        let count = containers::bounded(self.count(m)?, most)?;
        if index >= count {
            return Ok(None);
        }
        let data = self.data(m)?;
        if data == 0 {
            return Ok(None);
        }
        let addr = index
            .checked_mul(std::mem::size_of::<usize>())
            .and_then(|off| data.checked_add(off))
            .ok_or_else(|| "PtrCArray element address overflow".to_string())?;
        Ok(T::from_addr(m.ptr(addr)?))
    }

    /// Returns `(data_ptr, count)` without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `CArray<T*>` header.
    #[inline(always)]
    pub unsafe fn raw_bounds(self) -> Option<(usize, usize)> {
        unsafe { raw_carray_bounds(self.addr()) }
    }

    /// Returns a zero-copy `&[Option<T>]` slice without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live `CArray<T*>` whose backing buffer stays
    /// valid and unmutated while the returned slice is in use.
    #[inline(always)]
    pub unsafe fn raw_slice(&self) -> &[Option<T>] {
        unsafe { raw_carray_slice(self.addr()) }
    }
}

/// Strongly typed handle to an inline fixed-size array `[V; N]`.
#[repr(transparent)]
pub struct InlineArray<V, const N: usize>(NonZeroUsize, PhantomData<fn() -> V>);
impl_typed_container_handle!(InlineArray<V, const N: usize>);

impl<V: NativeValue, const N: usize> InlineArray<V, N> {
    /// Number of inline elements in this array.
    pub const LEN: usize = N;

    /// Reads element `index` through SEH-guarded [`Memory`], rejecting `index >= N`.
    #[inline]
    pub fn get(self, m: &Memory, index: usize) -> Result<V> {
        const { assert!(V::SIZE > 0) };
        if index >= N {
            return Err(format!("inline array index {index} out of bounds (len {N})"));
        }
        let addr = index.checked_mul(V::SIZE).and_then(|off| self.addr().checked_add(off)).ok_or_else(|| "InlineArray element address overflow".to_string())?;
        V::read_mem(m, addr)
    }

    /// Reads element `index` directly without SEH overhead, returning `None` if `index >= N`.
    ///
    /// # Safety
    /// When `index < N`, `self.addr() + index * V::SIZE` must point to a live, readable `V`.
    #[inline(always)]
    pub unsafe fn get_raw(self, index: usize) -> Option<V> {
        const { assert!(V::SIZE > 0) };
        if index >= N {
            return None;
        }
        let addr = index.checked_mul(V::SIZE).and_then(|off| self.addr().checked_add(off))?;
        Some(unsafe { V::read_raw(addr) })
    }

    /// Reads all `N` elements through SEH-guarded [`Memory`].
    #[inline]
    pub fn read_all(self, m: &Memory) -> Result<Vec<V>> {
        let mut out = Vec::with_capacity(N);
        for i in 0..N {
            out.push(self.get(m, i)?);
        }
        Ok(out)
    }
}

/// Strongly typed handle to a Clausewitz doubly linked list (`objects::list`)
/// whose node item (`+0`) stores a pointer `T*`.
#[repr(transparent)]
pub struct PtrList<T>(NonZeroUsize, PhantomData<fn() -> T>);
impl_typed_container_handle!(PtrList<T>);

impl<T: NativeObject> PtrList<T> {
    /// First node pointer (`0` when empty).
    #[inline]
    pub fn head(self, m: &Memory) -> Result<usize> {
        m.ptr(self.addr())
    }

    /// Last node pointer (`0` when empty).
    #[inline]
    pub fn tail(self, m: &Memory) -> Result<usize> {
        let addr = self.addr().checked_add(list::TAIL).ok_or_else(|| "PtrList tail address overflow".to_string())?;
        m.ptr(addr)
    }

    /// Number of nodes in the list (`i32`).
    #[inline]
    pub fn count(self, m: &Memory) -> Result<i32> {
        let addr = self.addr().checked_add(list::COUNT).ok_or_else(|| "PtrList count address overflow".to_string())?;
        m.i32(addr)
    }

    /// Nonzero while the list is currently being walked.
    #[inline]
    pub fn changing(self, m: &Memory) -> Result<bool> {
        let addr = self.addr().checked_add(list::CHANGING).ok_or_else(|| "PtrList changing address overflow".to_string())?;
        Ok(m.u8(addr)? != 0)
    }

    /// Walks the list and returns all non-null element handles, bounded by `most`.
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<T>> {
        let mut out = Vec::new();
        for node in containers::chain(m, self.head(m)?, list::NEXT, most)? {
            if let Some(item) = T::from_addr(m.ptr(node + list::ITEM)?) {
                out.push(item);
            }
        }
        Ok(out)
    }
}

/// Strongly typed handle to a Clausewitz doubly linked list (`objects::list`)
/// whose node item (`+0`) stores an inline value `V` (such as `Tag`).
#[repr(transparent)]
pub struct ValList<V>(NonZeroUsize, PhantomData<fn() -> V>);
impl_typed_container_handle!(ValList<V>);

impl<V: NativeValue> ValList<V> {
    /// First node pointer (`0` when empty).
    #[inline]
    pub fn head(self, m: &Memory) -> Result<usize> {
        m.ptr(self.addr())
    }

    /// Last node pointer (`0` when empty).
    #[inline]
    pub fn tail(self, m: &Memory) -> Result<usize> {
        let addr = self.addr().checked_add(list::TAIL).ok_or_else(|| "ValList tail address overflow".to_string())?;
        m.ptr(addr)
    }

    /// Number of nodes in the list (`i32`).
    #[inline]
    pub fn count(self, m: &Memory) -> Result<i32> {
        let addr = self.addr().checked_add(list::COUNT).ok_or_else(|| "ValList count address overflow".to_string())?;
        m.i32(addr)
    }

    /// Nonzero while the list is currently being walked.
    #[inline]
    pub fn changing(self, m: &Memory) -> Result<bool> {
        let addr = self.addr().checked_add(list::CHANGING).ok_or_else(|| "ValList changing address overflow".to_string())?;
        Ok(m.u8(addr)? != 0)
    }

    /// Walks the list and reads every inline value, bounded by `most`.
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<V>> {
        let mut out = Vec::new();
        for node in containers::chain(m, self.head(m)?, list::NEXT, most)? {
            out.push(V::read_mem(m, node + list::ITEM)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::Object;

    crate::native_object! {
        pub struct Child (size = 0x10) {
            value: i32 @ 0x08,
        }
    }

    crate::native_object! {
        pub struct Embedded {
            flag: bool @ 0x04,
        }
    }

    crate::native_object! {
        pub struct Parent {
            /// A mutable counter.
            mut count: i32 @ 0x10,
            child: Option<Child> @ 0x18,
            tag: Tag @ 0x20,
            sub inner: Embedded @ 0x30,
            addr raw_table @ 0x38,
            r#type: u32 @ 0x40,
        }
    }

    #[test]
    fn native_object_reads_writes_and_handles_null_and_embedded() {
        assert_eq!(std::mem::size_of::<Parent>(), std::mem::size_of::<usize>());
        assert_eq!(std::mem::size_of::<Option<Parent>>(), std::mem::size_of::<usize>());
        assert_eq!(Parent::COUNT, 0x10);
        assert_eq!(Parent::CHILD, 0x18);
        assert_eq!(Parent::TAG, 0x20);
        assert_eq!(Parent::INNER, 0x30);
        assert_eq!(Parent::RAW_TABLE, 0x38);
        assert_eq!(Parent::TYPE, 0x40);
        assert_eq!(Parent::from_addr(0), None);

        let m = Memory { base: 0 };
        let child_obj = Object::new(0x10).i32(Child::VALUE, 77);
        let child_addr = child_obj.at();
        let parent_obj = Object::new(0x48)
            .i32(Parent::COUNT, 12)
            .points_to(Parent::CHILD, child_obj)
            .u64(Parent::TAG, 0x0100_0002_0041_5246)
            .u8(Parent::INNER + Embedded::FLAG, 1)
            .u32(Parent::TYPE, 55);

        let parent = Parent::from_addr(parent_obj.at()).expect("non-null parent");
        assert_eq!(parent.count(&m).unwrap(), 12);
        assert_eq!(unsafe { parent.count_raw() }, 12);
        assert_eq!(parent.tag(&m).unwrap(), Tag(0x0100_0002_0041_5246));
        assert!(parent.inner().flag(&m).unwrap());
        assert!(unsafe { parent.inner().flag_raw() });
        assert_eq!(parent.raw_table_addr(), parent.addr() + Parent::RAW_TABLE);
        assert_eq!(parent.r#type(&m).unwrap(), 55);
        assert_eq!(unsafe { parent.type_raw() }, 55);

        // Overflowing offset returns Err instead of wrapping.
        assert!(parent.read_at::<u8>(&m, usize::MAX).is_err());
        assert!(parent.write_at::<u8>(&m, usize::MAX, 1).is_err());

        let child = parent.child(&m).unwrap().expect("child present");
        assert_eq!(child.addr(), child_addr);
        assert_eq!(child.value(&m).unwrap(), 77);
        assert_eq!(unsafe { child.value_raw() }, 77);

        parent.set_count(&m, 99).unwrap();
        assert_eq!(parent.count(&m).unwrap(), 99);
        unsafe { parent.set_count_raw(-5) };
        assert_eq!(parent.count(&m).unwrap(), -5);

        // Null child pointer returns None cleanly.
        m.write_in_process(parent.addr() + Parent::CHILD, &0usize.to_le_bytes()).unwrap();
        assert_eq!(parent.child(&m).unwrap(), None);
        assert_eq!(unsafe { parent.child_raw() }, None);
    }

    #[test]
    fn raw_slices_reject_misaligned_headers_cleanly() {
        let misaligned = Object::new(0x18).u64(0, 0x1001).u64(8, 0x1009);
        assert!(unsafe { raw_ptr_vec_slice::<Child>(misaligned.at()) }.is_empty());

        let misaligned_carray = Object::new(0x18).u64(containers::ARRAY_DATA, 0x1004).i32(containers::ARRAY_COUNT, 1);
        assert!(unsafe { raw_carray_slice::<Child>(misaligned_carray.at()) }.is_empty());
    }

    #[test]
    fn generic_typed_containers_are_zero_overhead_and_read_correctly() {
        assert_eq!(std::mem::size_of::<PtrVec<Child>>(), std::mem::size_of::<usize>());
        assert_eq!(std::mem::size_of::<Option<PtrVec<Child>>>(), std::mem::size_of::<usize>());
        assert_eq!(std::mem::size_of::<ValVec<i32>>(), std::mem::size_of::<usize>());
        assert_eq!(std::mem::size_of::<StructVec<Child>>(), std::mem::size_of::<usize>());
        assert_eq!(Child::SIZE, 0x10);
        assert_eq!(<Child as SizedNativeObject>::SIZE, 0x10);
        assert_eq!(std::mem::size_of::<PtrCArray<Child>>(), std::mem::size_of::<usize>());
        assert_eq!(std::mem::size_of::<InlineArray<i32, 4>>(), std::mem::size_of::<usize>());
        assert_eq!(std::mem::size_of::<PtrList<Child>>(), std::mem::size_of::<usize>());
        assert_eq!(std::mem::size_of::<ValList<Tag>>(), std::mem::size_of::<usize>());

        let m = Memory { base: 0 };

        // PtrVec<Child>
        let c1 = Object::new(0x10).i32(Child::VALUE, 11);
        let c2 = Object::new(0x10).i32(Child::VALUE, 22);
        let pvec_obj = Object::new(0x18).vector(0, &[c1.at() as u64, 0, c2.at() as u64]);
        let pvec = PtrVec::<Child>::from_addr(pvec_obj.at()).unwrap();
        assert_eq!(pvec.slots(&m, 10).unwrap(), vec![Child::from_addr(c1.at()), None, Child::from_addr(c2.at())]);
        assert_eq!(pvec.read(&m, 10).unwrap().len(), 2);
        assert_eq!(unsafe { pvec.raw_slice() }.len(), 3);

        // ValVec<i32>
        let mut val_buf = Object::new(12);
        val_buf = val_buf.i32(0, 100).i32(4, 200).i32(8, -300);
        let vvec_obj = Object::new(0x18).u64(0, val_buf.at() as u64).u64(8, (val_buf.at() + 12) as u64);
        let vvec = ValVec::<i32>::from_addr(vvec_obj.at()).unwrap();
        assert_eq!(vvec.len(&m, 10).unwrap(), 3);
        assert_eq!(vvec.get(&m, 1, 10).unwrap(), Some(200));
        assert_eq!(vvec.get(&m, 3, 10).unwrap(), None);
        assert_eq!(vvec.read(&m, 10).unwrap(), vec![100, 200, -300]);

        // StructVec<Child>
        let sbuf = Object::new(0x20).i32(Child::VALUE, 7).i32(0x10 + Child::VALUE, 9);
        let svec_obj = Object::new(0x18).u64(0, sbuf.at() as u64).u64(8, (sbuf.at() + 0x20) as u64);
        let svec = StructVec::<Child>::from_addr(svec_obj.at()).unwrap();
        assert_eq!(svec.len(&m, 10).unwrap(), 2);
        assert_eq!(svec.get(&m, 0, 10).unwrap().unwrap().value(&m).unwrap(), 7);
        assert_eq!(svec.get(&m, 1, 10).unwrap().unwrap().value(&m).unwrap(), 9);
        assert_eq!(svec.get(&m, 2, 10).unwrap(), None);
        let all_s = svec.read(&m, 10).unwrap();
        assert_eq!(all_s.len(), 2);

        // PtrCArray<Child>
        let carray_obj = Object::new(0x18).vector(containers::ARRAY_DATA, &[0, c1.at() as u64, c2.at() as u64]).i32(containers::ARRAY_COUNT, 3);
        let carray = PtrCArray::<Child>::from_addr(carray_obj.at()).unwrap();
        assert_eq!(carray.get(&m, 0, 10).unwrap(), None);
        assert_eq!(carray.get(&m, 1, 10).unwrap(), Child::from_addr(c1.at()));
        assert_eq!(carray.get(&m, 3, 10).unwrap(), None);
        assert_eq!(carray.read(&m, 10).unwrap().len(), 2);
        assert_eq!(unsafe { carray.raw_slice() }.len(), 3);

        // InlineArray<i32, 3>
        let inline_obj = Object::new(12).i32(0, 5).i32(4, 15).i32(8, 25);
        let arr = InlineArray::<i32, 3>::from_addr(inline_obj.at()).unwrap();
        assert_eq!(arr.get(&m, 2).unwrap(), 25);
        assert!(arr.get(&m, 3).is_err());
        assert_eq!(unsafe { arr.get_raw(1) }, Some(15));
        assert_eq!(unsafe { arr.get_raw(3) }, None);
        assert_eq!(arr.read_all(&m).unwrap(), vec![5, 15, 25]);

        // PtrList<Child>
        let pn2 = Object::new(list::NODE_SIZE).u64(list::ITEM, c2.at() as u64);
        let pn1 = Object::new(list::NODE_SIZE).u64(list::ITEM, c1.at() as u64).u64(list::NEXT, pn2.at() as u64);
        let plist_obj = Object::new(list::SIZE).u64(list::HEAD, pn1.at() as u64).u64(list::TAIL, pn2.at() as u64).i32(list::COUNT, 2).u8(list::CHANGING, 1);
        let plist = PtrList::<Child>::from_addr(plist_obj.at()).unwrap();
        assert_eq!(plist.count(&m).unwrap(), 2);
        assert!(plist.changing(&m).unwrap());
        assert_eq!(plist.read(&m, 10).unwrap(), vec![Child::from_addr(c1.at()).unwrap(), Child::from_addr(c2.at()).unwrap()]);

        // ValList<Tag>
        let t1 = Tag(0x0100_0001_0041_5246);
        let t2 = Tag(0x0100_0002_0052_5554);
        let vn2 = Object::new(list::NODE_SIZE).u64(list::ITEM, t2.0);
        let vn1 = Object::new(list::NODE_SIZE).u64(list::ITEM, t1.0).u64(list::NEXT, vn2.at() as u64);
        let vlist_obj = Object::new(list::SIZE).u64(list::HEAD, vn1.at() as u64).i32(list::COUNT, 2);
        let vlist = ValList::<Tag>::from_addr(vlist_obj.at()).unwrap();
        assert_eq!(vlist.read(&m, 10).unwrap(), vec![t1, t2]);
    }

    #[test]
    fn typed_vec_and_carray_helpers_preserve_slots_and_filter_nulls() {
        let m = Memory { base: 0 };
        let c1 = Object::new(0x10).i32(Child::VALUE, 10);
        let c2 = Object::new(0x10).i32(Child::VALUE, 20);
        let vec_obj = Object::new(0x18).vector(0, &[c1.at() as u64, 0, c2.at() as u64]);

        let slots = read_ptr_vec_slots::<Child>(&m, vec_obj.at(), 10).unwrap();
        assert_eq!(slots.len(), 3);
        assert_eq!(slots[0].unwrap().value(&m).unwrap(), 10);
        assert_eq!(slots[1], None);
        assert_eq!(slots[2].unwrap().value(&m).unwrap(), 20);

        let nonnull = read_ptr_vec::<Child>(&m, vec_obj.at(), 10).unwrap();
        assert_eq!(nonnull.len(), 2);

        let raw_slice = unsafe { raw_ptr_vec_slice::<Child>(vec_obj.at()) };
        assert_eq!(raw_slice, slots.as_slice());

        let carray_obj = Object::new(0x18).vector(containers::ARRAY_DATA, &[0, c1.at() as u64]).i32(containers::ARRAY_COUNT, 2);
        let cslots = read_carray_slots::<Child>(&m, carray_obj.at(), 10).unwrap();
        assert_eq!(cslots, vec![None, Child::from_addr(c1.at())]);
        let craw = unsafe { raw_carray_slice::<Child>(carray_obj.at()) };
        assert_eq!(craw, cslots.as_slice());
    }
}
