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
    containers, game_string,
    memory::Memory,
    objects::{campaign::Tag, list, map},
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
    /// Minimum known inline byte size of this object in `eu4.exe` memory.
    ///
    /// Defaults to `1` for unsized structs, and equals [`SizedNativeObject::SIZE`]
    /// for fixed-size structs and embedded containers so `native_object!` can
    /// statically verify embedded `sub` fields fit inside sized parent structs.
    const MIN_SIZE: usize = 1;

    /// Wraps a raw address, returning `None` for null (`0`).
    fn from_addr(addr: usize) -> Option<Self>;
    /// Raw address of this native object in `eu4.exe` memory.
    fn addr(self) -> usize;

    /// Reads this object's vtable pointer (`+0x00`) through SEH-guarded [`Memory`].
    #[inline]
    fn vtable(self, m: &Memory) -> Result<usize> {
        m.ptr(self.addr())
    }

    /// Reads the function pointer at byte offset `slot` in this object's vtable.
    #[inline]
    fn vslot(self, m: &Memory, slot: usize) -> Result<usize> {
        m.vslot(self.addr(), slot)
    }

    /// Reads this object's vtable pointer (`+0x00`) without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable polymorphic game object.
    #[inline(always)]
    unsafe fn vtable_raw(self) -> usize {
        unsafe { core::ptr::read_unaligned(self.addr() as *const usize) }
    }

    /// Reads the function pointer at byte offset `slot` in this object's vtable
    /// without SEH overhead, returning `None` if the vtable pointer or slot
    /// entry is null (or overflows).
    ///
    /// # Safety
    /// `self` must point to a live, readable polymorphic game object whose
    /// vtable (when non-null) has a valid entry at `slot`.
    #[inline(always)]
    unsafe fn vslot_raw(self, slot: usize) -> Option<usize> {
        let vtable = unsafe { self.vtable_raw() };
        if vtable == 0 {
            return None;
        }
        let slot_addr = vtable.checked_add(slot)?;
        let method = unsafe { core::ptr::read_unaligned(slot_addr as *const usize) };
        (method != 0).then_some(method)
    }
}

/// Marker trait for a [`NativeObject`] whose total inline byte size in
/// `eu4.exe` memory is known (declared via `native_object! { pub struct Foo (size = 0x...) { ... } }`,
/// or a fixed-size embedded container handle).
///
/// Used as the element stride by [`StructVec<T>`].
pub trait SizedNativeObject: NativeObject {
    /// Total size in bytes of one inline element in `eu4.exe` memory.
    const SIZE: usize;
}

/// A value readable from a native game object field, both through SEH-guarded
/// [`Memory`] and via direct hot-path dereference.
///
/// # Safety
/// Implementors MUST guarantee that [`Self::read_raw`]:
/// 1. Reads strictly within `addr..addr + Self::SIZE` without dereferencing any
///    pointers stored inside those bytes.
/// 2. Supports 1-byte alignment (e.g. via [`core::ptr::read_unaligned`]).
/// 3. Accepts any arbitrary bit pattern in those `Self::SIZE` bytes without
///    producing an invalid Rust value (e.g. `bool` converts `u8 != 0`).
/// 4. Does not assume `addr` lies in live game memory (safe bulk readers such
///    as [`ValVec::read`] and [`InlineArray::read_all`] copy bytes into a local
///    buffer first and invoke `read_raw` on that buffer).
pub unsafe trait NativeValue: Sized {
    /// Size in bytes of this value in `eu4.exe` memory (used as element stride
    /// by [`ValVec`] and [`InlineArray`]).
    const SIZE: usize;

    /// Reads a value at `addr` through SEH-guarded [`Memory`].
    fn read_mem(m: &Memory, addr: usize) -> Result<Self>;

    /// Reads a value directly from `addr` without SEH overhead.
    ///
    /// # Safety
    /// `addr..addr + Self::SIZE` must be valid for reads of arbitrary bytes.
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

// SAFETY: reads 1 byte via `read_unaligned`, accepts any bit pattern, no pointer dereference.
unsafe impl NativeValue for u8 {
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

// SAFETY: reads 1 byte via `read_unaligned` and normalizes `!= 0`, accepts any bit pattern.
unsafe impl NativeValue for bool {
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

// SAFETY: reads 2 bytes via `read_unaligned`, accepts any bit pattern, no pointer dereference.
unsafe impl NativeValue for i16 {
    const SIZE: usize = 2;

    #[inline]
    fn read_mem(m: &Memory, addr: usize) -> Result<Self> {
        Ok(m.u16(addr)? as i16)
    }

    #[inline(always)]
    unsafe fn read_raw(addr: usize) -> Self {
        unsafe { std::ptr::read_unaligned(addr as *const i16) }
    }
}

impl NativeWrite for i16 {
    #[inline]
    fn write_mem(m: &Memory, addr: usize, value: Self) -> Result<()> {
        m.write_in_process(addr, &value.to_le_bytes())
    }

    #[inline(always)]
    unsafe fn write_raw(addr: usize, value: Self) {
        unsafe { std::ptr::write_unaligned(addr as *mut i16, value) }
    }
}

// SAFETY: reads 2 bytes via `read_unaligned`, accepts any bit pattern, no pointer dereference.
unsafe impl NativeValue for u16 {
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

// SAFETY: reads 4 bytes via `read_unaligned`, accepts any bit pattern, no pointer dereference.
unsafe impl NativeValue for u32 {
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

// SAFETY: reads 4 bytes via `read_unaligned`, accepts any bit pattern, no pointer dereference.
unsafe impl NativeValue for i32 {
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

// SAFETY: reads 8 bytes via `read_unaligned`, accepts any bit pattern, no pointer dereference.
unsafe impl NativeValue for u64 {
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

// SAFETY: reads 8 bytes via `read_unaligned`, accepts any bit pattern, no pointer dereference.
unsafe impl NativeValue for i64 {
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

// SAFETY: reads `size_of::<usize>()` bytes via `read_unaligned`, accepts any bit pattern.
unsafe impl NativeValue for usize {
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

// SAFETY: reads 4 bytes via `read_unaligned` and converts via `f32::from_bits`, accepts any bit pattern.
unsafe impl NativeValue for f32 {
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

// SAFETY: reads 8 bytes via `read_unaligned` and converts via `f64::from_bits`, accepts any bit pattern.
unsafe impl NativeValue for f64 {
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

// SAFETY: reads 8 bytes via `read_unaligned`, `Tag` wraps `u64` and accepts any bit pattern.
unsafe impl NativeValue for Tag {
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

// SAFETY: reads `size_of::<usize>()` bytes via `read_unaligned` and converts `0` to `None`, never dereferencing the address.
unsafe impl<T: NativeObject> NativeValue for Option<T> {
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
fn read_ptr_vec_slots<T: NativeObject>(m: &Memory, vec_addr: usize, most: usize) -> Result<Vec<Option<T>>> {
    Ok(containers::pointers(m, vec_addr, most)?.into_iter().map(T::from_addr).collect())
}

/// Reads non-null elements of a `std::vector<T*>` through SEH-guarded [`Memory`].
fn read_ptr_vec<T: NativeObject>(m: &Memory, vec_addr: usize, most: usize) -> Result<Vec<T>> {
    Ok(containers::pointers(m, vec_addr, most)?.into_iter().filter_map(T::from_addr).collect())
}

/// Reads a Clausewitz `CArray<T*>` (`data` at `+8`, `count: i32` at `+0x14`)
/// through SEH-guarded [`Memory`], preserving slot indices as `Option<T>`.
fn read_carray_slots<T: NativeObject>(m: &Memory, array_addr: usize, most: usize) -> Result<Vec<Option<T>>> {
    Ok(containers::array(m, array_addr, most)?.into_iter().map(T::from_addr).collect())
}

/// Reads non-null elements of a Clausewitz `CArray<T*>` through SEH-guarded [`Memory`].
fn read_carray<T: NativeObject>(m: &Memory, array_addr: usize, most: usize) -> Result<Vec<T>> {
    Ok(containers::array(m, array_addr, most)?.into_iter().filter_map(T::from_addr).collect())
}

/// Returns `(base_ptr, count)` for a native `std::vector` with `stride`-byte
/// elements (`begin` at `+0`, `end` at `+8`) without SEH overhead. Returns
/// `None` when empty, unaligned to `stride`, or malformed.
///
/// # Safety
/// `vec_addr` must point to a live, readable `std::vector` header.
#[inline(always)]
unsafe fn raw_vec_bounds(vec_addr: usize, stride: usize) -> Option<(usize, usize)> {
    if stride == 0 {
        return None;
    }
    let end_addr = vec_addr.checked_add(8)?;
    let begin = unsafe { std::ptr::read_unaligned(vec_addr as *const usize) };
    let end = unsafe { std::ptr::read_unaligned(end_addr as *const usize) };
    if begin == 0 || end <= begin {
        return None;
    }
    let bytes = end - begin;
    if !bytes.is_multiple_of(stride) || bytes > isize::MAX as usize {
        return None;
    }
    Some((begin, bytes / stride))
}

/// Returns `(base_ptr, count)` for a native `std::vector<T*>` (`begin` at `+0`,
/// `end` at `+8`) without SEH overhead. Returns `None` when empty or malformed.
///
/// # Safety
/// `vec_addr` must point to a live, readable `std::vector<T*>` header.
#[inline(always)]
unsafe fn raw_ptr_vec_bounds(vec_addr: usize) -> Option<(usize, usize)> {
    unsafe { raw_vec_bounds(vec_addr, std::mem::size_of::<usize>()) }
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
unsafe fn raw_carray_bounds(array_addr: usize) -> Option<(usize, usize)> {
    let data_addr = array_addr.checked_add(containers::ARRAY_DATA)?;
    let count_addr = array_addr.checked_add(containers::ARRAY_COUNT)?;
    let data = unsafe { std::ptr::read_unaligned(data_addr as *const usize) };
    let count = unsafe { std::ptr::read_unaligned(count_addr as *const i32) };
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
    if !data.is_multiple_of(std::mem::align_of::<Option<T>>()) || bytes > isize::MAX as usize || data.checked_add(bytes).is_none() {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(data as *const Option<T>, count) }
}

macro_rules! impl_typed_container_handle {
    ($name:ident < $param:ident $(: $bound:path)? $(, const $c:ident : usize)? >, size = $size:expr) => {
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
        unsafe impl<$param $(: $bound)? $(, const $c: usize)?> NativeObject for $name<$param $(, $c)?> {
            const MIN_SIZE: usize = $size;

            #[inline(always)]
            fn from_addr(addr: usize) -> Option<Self> {
                Self::from_addr(addr)
            }

            #[inline(always)]
            fn addr(self) -> usize {
                self.0.get()
            }
        }

        impl<$param $(: $bound)? $(, const $c: usize)?> SizedNativeObject for $name<$param $(, $c)?> {
            const SIZE: usize = $size;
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
impl_typed_container_handle!(PtrVec<T>, size = 0x18);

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

    /// Writes `end` pointer through SEH-guarded [`Memory`].
    #[inline]
    pub fn set_end(self, m: &Memory, end: usize) -> Result<()> {
        let end_addr = self.addr().checked_add(8).ok_or_else(|| "PtrVec end address overflow".to_string())?;
        m.write(end_addr, &end.to_le_bytes())
    }

    /// Reads `(begin, end)` through SEH-guarded [`Memory`].
    #[inline]
    pub fn bounds(self, m: &Memory) -> Result<(usize, usize)> {
        Ok((self.begin(m)?, self.end(m)?))
    }

    /// Returns the number of pointer slots bounded by `most`.
    #[inline]
    pub fn len(self, m: &Memory, most: usize) -> Result<usize> {
        let (begin, end) = self.bounds(m)?;
        containers::span(begin, end, std::mem::size_of::<usize>(), most)
    }

    /// Reads the slot at `index`, returning `Ok(None)` when out of bounds or null.
    #[inline]
    pub fn get(self, m: &Memory, index: usize, most: usize) -> Result<Option<T>> {
        let (begin, end) = self.bounds(m)?;
        let count = containers::span(begin, end, std::mem::size_of::<usize>(), most)?;
        if index >= count {
            return Ok(None);
        }
        let addr = index
            .checked_mul(std::mem::size_of::<usize>())
            .and_then(|off| begin.checked_add(off))
            .ok_or_else(|| "PtrVec element address overflow".to_string())?;
        Ok(T::from_addr(m.ptr(addr)?))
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

    /// Reads the slot at `index` directly without SEH overhead, returning `None`
    /// when out of bounds or null.
    ///
    /// # Safety
    /// `self` must point to a live `std::vector<T*>` whose backing buffer is readable.
    #[inline(always)]
    pub unsafe fn get_raw(self, index: usize) -> Option<T> {
        let (begin, count) = unsafe { self.raw_bounds() }?;
        if index >= count {
            return None;
        }
        let addr = index.checked_mul(std::mem::size_of::<usize>()).and_then(|off| begin.checked_add(off))?;
        T::from_addr(unsafe { std::ptr::read_unaligned(addr as *const usize) })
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
impl_typed_container_handle!(ValVec<V>, size = 0x18);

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

    /// Writes `end` pointer through SEH-guarded [`Memory`].
    #[inline]
    pub fn set_end(self, m: &Memory, end: usize) -> Result<()> {
        let end_addr = self.addr().checked_add(8).ok_or_else(|| "ValVec end address overflow".to_string())?;
        m.write(end_addr, &end.to_le_bytes())
    }

    /// Reads `capacity` pointer (`+0x10`) through SEH-guarded [`Memory`].
    #[inline]
    pub fn capacity(self, m: &Memory) -> Result<usize> {
        let cap_addr = self.addr().checked_add(16).ok_or_else(|| "ValVec capacity address overflow".to_string())?;
        m.ptr(cap_addr)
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

    /// Reads all elements through a single SEH-guarded copy, bounded by `most`.
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<V>> {
        const { assert!(V::SIZE > 0) };
        let (begin, end) = self.bounds(m)?;
        let count = containers::span(begin, end, V::SIZE, most)?;
        if count == 0 {
            return Ok(Vec::new());
        }
        let total = count.checked_mul(V::SIZE).ok_or_else(|| "ValVec byte length overflow".to_string())?;
        let bytes = m.bytes(begin, total)?;
        let base = bytes.as_ptr() as usize;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            // SAFETY: `bytes` owns `count * V::SIZE` readable bytes copied from game memory.
            out.push(unsafe { V::read_raw(base + i * V::SIZE) });
        }
        Ok(out)
    }

    /// Returns `(begin, count)` without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `std::vector<V>` header.
    #[inline(always)]
    pub unsafe fn raw_bounds(self) -> Option<(usize, usize)> {
        const { assert!(V::SIZE > 0) };
        unsafe { raw_vec_bounds(self.addr(), V::SIZE) }
    }

    /// Reads element `index` directly without SEH overhead, returning `None` if out of bounds.
    ///
    /// # Safety
    /// `self` must point to a live `std::vector<V>` whose backing buffer is readable.
    #[inline(always)]
    pub unsafe fn get_raw(self, index: usize) -> Option<V> {
        const { assert!(V::SIZE > 0) };
        let (begin, count) = unsafe { self.raw_bounds() }?;
        if index >= count {
            return None;
        }
        let addr = index.checked_mul(V::SIZE).and_then(|off| begin.checked_add(off))?;
        Some(unsafe { V::read_raw(addr) })
    }
}

/// Strongly typed handle to an embedded `std::vector<Struct>` whose inline
/// elements each occupy `T::SIZE` bytes and are accessed as typed handle `T`.
#[repr(transparent)]
pub struct StructVec<T>(NonZeroUsize, PhantomData<fn() -> T>);
impl_typed_container_handle!(StructVec<T>, size = 0x18);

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

    /// Returns `(begin, count)` without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `std::vector<T>` header.
    #[inline(always)]
    pub unsafe fn raw_bounds(self) -> Option<(usize, usize)> {
        const { assert!(T::SIZE > 0) };
        unsafe { raw_vec_bounds(self.addr(), T::SIZE) }
    }

    /// Returns the typed handle for element `index` without SEH overhead, or
    /// `None` if out of bounds.
    ///
    /// # Safety
    /// `self` must point to a live, readable `std::vector<T>` header.
    #[inline(always)]
    pub unsafe fn get_raw(self, index: usize) -> Option<T> {
        const { assert!(T::SIZE > 0) };
        let (begin, count) = unsafe { self.raw_bounds() }?;
        if index >= count {
            return None;
        }
        let addr = index.checked_mul(T::SIZE).and_then(|off| begin.checked_add(off))?;
        T::from_addr(addr)
    }
}

/// Strongly typed handle to an embedded Clausewitz `CArray<T*>` (`data` at
/// `+0x08`, `count: i32` at `+0x14`).
#[repr(transparent)]
pub struct PtrCArray<T>(NonZeroUsize, PhantomData<fn() -> T>);
impl_typed_container_handle!(PtrCArray<T>, size = 0x18);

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

    /// Returns the bounded element count (`usize`), rejecting negative counts or counts above `most`.
    #[inline]
    pub fn len(self, m: &Memory, most: usize) -> Result<usize> {
        containers::bounded(self.count(m)?, most)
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
    ///
    /// Returns an error if `count > 0` (so `index < count`) while `data == 0`,
    /// matching [`Self::slots`] and [`Self::read`].
    #[inline]
    pub fn get(self, m: &Memory, index: usize, most: usize) -> Result<Option<T>> {
        let count = containers::bounded(self.count(m)?, most)?;
        if index >= count {
            return Ok(None);
        }
        let data = self.data(m)?;
        if data == 0 {
            return Err(format!("PtrCArray at {:#x} has null data pointer for count {count}", self.addr()));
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

    /// Reads the slot at `index` directly without SEH overhead, returning `None`
    /// when out of bounds or null.
    ///
    /// # Safety
    /// `self` must point to a live `CArray<T*>` whose backing buffer is readable.
    #[inline(always)]
    pub unsafe fn get_raw(self, index: usize) -> Option<T> {
        let (data, count) = unsafe { self.raw_bounds() }?;
        if index >= count {
            return None;
        }
        let addr = index.checked_mul(std::mem::size_of::<usize>()).and_then(|off| data.checked_add(off))?;
        T::from_addr(unsafe { std::ptr::read_unaligned(addr as *const usize) })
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
impl_typed_container_handle!(InlineArray<V: NativeValue, const N: usize>, size = N * V::SIZE);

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

    /// Reads all `N` elements through a single SEH-guarded copy into a fixed-size array.
    #[inline]
    pub fn read_array(self, m: &Memory) -> Result<[V; N]> {
        const { assert!(V::SIZE > 0) };
        let total = N.checked_mul(V::SIZE).ok_or_else(|| "InlineArray byte length overflow".to_string())?;
        if total == 0 {
            // SAFETY: N == 0, `[V; 0]` is zero-sized and trivially inhabited.
            return Ok(std::array::from_fn(|_| unreachable!()));
        }
        let bytes = m.bytes(self.addr(), total)?;
        let base = bytes.as_ptr() as usize;
        // SAFETY: `bytes` owns `N * V::SIZE` readable bytes copied from game memory.
        Ok(std::array::from_fn(|i| unsafe { V::read_raw(base + i * V::SIZE) }))
    }

    /// Reads all `N` elements directly without SEH overhead.
    ///
    /// # Safety
    /// `self.addr()..self.addr() + N * V::SIZE` must be valid for reads.
    #[inline(always)]
    pub unsafe fn read_array_raw(self) -> [V; N] {
        const { assert!(V::SIZE > 0) };
        std::array::from_fn(|i| unsafe { V::read_raw(self.addr() + i * V::SIZE) })
    }

    /// Reads all `N` elements through a single SEH-guarded copy.
    #[inline]
    pub fn read_all(self, m: &Memory) -> Result<Vec<V>> {
        const { assert!(V::SIZE > 0) };
        if N == 0 {
            return Ok(Vec::new());
        }
        let total = N.checked_mul(V::SIZE).ok_or_else(|| "InlineArray byte length overflow".to_string())?;
        let bytes = m.bytes(self.addr(), total)?;
        let base = bytes.as_ptr() as usize;
        let mut out = Vec::with_capacity(N);
        for i in 0..N {
            // SAFETY: `bytes` owns `N * V::SIZE` readable bytes copied from game memory.
            out.push(unsafe { V::read_raw(base + i * V::SIZE) });
        }
        Ok(out)
    }
}

impl<V: NativeWrite, const N: usize> InlineArray<V, N> {
    /// Writes element `index` through SEH-guarded [`Memory`], rejecting `index >= N`.
    #[inline]
    pub fn set(self, m: &Memory, index: usize, value: V) -> Result<()> {
        const { assert!(V::SIZE > 0) };
        if index >= N {
            return Err(format!("inline array index {index} out of bounds (len {N})"));
        }
        let addr = index.checked_mul(V::SIZE).and_then(|off| self.addr().checked_add(off)).ok_or_else(|| "InlineArray element address overflow".to_string())?;
        V::write_mem(m, addr, value)
    }

    /// Writes all `N` elements through SEH-guarded [`Memory`].
    #[inline]
    pub fn write_array(self, m: &Memory, values: [V; N]) -> Result<()> {
        for (i, value) in values.into_iter().enumerate() {
            self.set(m, i, value)?;
        }
        Ok(())
    }
}

/// Strongly typed handle to a Clausewitz doubly linked list (`objects::list`)
/// whose node item (`+0`) stores a pointer `T*`.
#[repr(transparent)]
pub struct PtrList<T>(NonZeroUsize, PhantomData<fn() -> T>);
impl_typed_container_handle!(PtrList<T>, size = list::SIZE);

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

    /// Walks the list and returns all non-null, non-removed element handles, bounded by `most`.
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<T>> {
        Ok(containers::nodes(m, self.addr(), most)?.into_iter().filter_map(|n| T::from_addr(n.item)).collect())
    }
}

/// Strongly typed handle to a Clausewitz doubly linked list (`objects::list`)
/// whose node item (`+0`) stores an inline value `V` (such as `Tag`).
#[repr(transparent)]
pub struct ValList<V>(NonZeroUsize, PhantomData<fn() -> V>);
impl_typed_container_handle!(ValList<V>, size = list::SIZE);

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

    /// Walks the list and reads every non-removed inline value, bounded by `most`.
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<V>> {
        const { assert!(V::SIZE > 0 && V::SIZE <= list::PREVIOUS) };
        let mut out = Vec::new();
        for node in containers::chain(m, self.head(m)?, list::NEXT, most)? {
            let removed_addr = node.checked_add(list::REMOVED).ok_or_else(|| "ValList removed flag address overflow".to_string())?;
            if m.u8(removed_addr)? != 0 {
                continue;
            }
            let item_addr = node.checked_add(list::ITEM).ok_or_else(|| "ValList item address overflow".to_string())?;
            out.push(V::read_mem(m, item_addr)?);
        }
        Ok(out)
    }
}

/// Strongly typed handle to an embedded MSVC `std::string` (`0x20` bytes:
/// 16-byte inline/pointer union, `size` at `+0x10`, `capacity` at `+0x18`).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeString(NonZeroUsize);

// SAFETY: `#[repr(transparent)]` around `NonZeroUsize`.
unsafe impl NativeObject for NativeString {
    const MIN_SIZE: usize = game_string::OBJECT;

    #[inline(always)]
    fn from_addr(addr: usize) -> Option<Self> {
        Self::from_addr(addr)
    }

    #[inline(always)]
    fn addr(self) -> usize {
        self.0.get()
    }
}

impl SizedNativeObject for NativeString {
    const SIZE: usize = game_string::OBJECT;
}

impl NativeString {
    /// Wraps a known non-null embedded `std::string` address.
    #[inline(always)]
    pub const fn new(addr: NonZeroUsize) -> Self {
        Self(addr)
    }

    /// Wraps a raw `std::string` address, returning `None` for null (`0`).
    #[inline(always)]
    pub const fn from_addr(addr: usize) -> Option<Self> {
        match NonZeroUsize::new(addr) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    /// Raw address of this embedded `std::string` in `eu4.exe` memory.
    #[inline(always)]
    pub const fn addr(self) -> usize {
        self.0.get()
    }

    /// Reads the byte length (`_Mysize` at `+0x10`) through SEH-guarded [`Memory`].
    #[inline]
    pub fn len(self, m: &Memory) -> Result<usize> {
        let addr = self.addr().checked_add(game_string::SIZE).ok_or_else(|| "NativeString len address overflow".to_string())?;
        m.ptr(addr)
    }

    /// Reads the raw game-text bytes through SEH-guarded [`Memory`].
    #[inline]
    pub fn read(self, m: &Memory) -> Result<Vec<u8>> {
        game_string::read(m, self.addr())
    }

    /// Reads the content key as UTF-8 through SEH-guarded [`Memory`].
    #[inline]
    pub fn key(self, m: &Memory) -> Result<String> {
        game_string::key(m, self.addr())
    }

    /// Reads player-visible plain text (color codes stripped) through SEH-guarded [`Memory`].
    #[inline]
    pub fn shown(self, m: &Memory) -> Result<String> {
        game_string::shown(m, self.addr())
    }

    /// Returns the address of the backing NUL-terminated text bytes.
    #[inline]
    pub fn text_address(self, m: &Memory) -> Result<usize> {
        game_string::text_address(m, self.addr())
    }

    /// Zero-copy view of the string's raw bytes without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live `std::string` that stays unmutated while the returned slice is in use.
    #[inline(always)]
    pub unsafe fn raw_bytes(&self) -> &[u8] {
        unsafe { game_string::text(self.addr() as *const u8) }
    }

    /// Reads the stored byte length (`size`) without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `std::string` header.
    #[inline(always)]
    pub unsafe fn len_raw(self) -> usize {
        unsafe { ((self.addr() + game_string::SIZE) as *const usize).read_unaligned() }
    }

    /// Zero-copy view of the string's raw bytes without SEH overhead,
    /// validating `size <= capacity`, `size <= max_len`, and a non-null heap
    /// buffer before constructing the slice.
    ///
    /// # Safety
    /// `self` must point to a readable `std::string` header and any valid
    /// backing buffer must remain unmutated while the slice is in use.
    #[inline(always)]
    pub unsafe fn raw_bytes_bounded(&self, max_len: usize) -> Option<&[u8]> {
        unsafe { game_string::text_bounded(self.addr() as *const u8, max_len) }
    }
}

/// Strongly typed handle to an embedded MSVC `std::map` / `std::set` tree
/// header (`_Myhead` at `+0x00`, `_Mysize` at `+0x08`, `0x10` bytes total).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeMap(NonZeroUsize);

// SAFETY: `#[repr(transparent)]` around `NonZeroUsize`.
unsafe impl NativeObject for NativeMap {
    const MIN_SIZE: usize = 0x10;

    #[inline(always)]
    fn from_addr(addr: usize) -> Option<Self> {
        Self::from_addr(addr)
    }

    #[inline(always)]
    fn addr(self) -> usize {
        self.0.get()
    }
}

impl SizedNativeObject for NativeMap {
    const SIZE: usize = 0x10;
}

impl NativeMap {
    /// Wraps a known non-null embedded `std::map`/`std::set` header address.
    #[inline(always)]
    pub const fn new(addr: NonZeroUsize) -> Self {
        Self(addr)
    }

    /// Wraps a raw tree header address, returning `None` for null (`0`).
    #[inline(always)]
    pub const fn from_addr(addr: usize) -> Option<Self> {
        match NonZeroUsize::new(addr) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    /// Raw address of this embedded tree header in `eu4.exe` memory.
    #[inline(always)]
    pub const fn addr(self) -> usize {
        self.0.get()
    }

    /// Reads the sentinel head node pointer (`_Myhead` at `+0x00`).
    #[inline]
    pub fn head(self, m: &Memory) -> Result<usize> {
        m.ptr(self.addr())
    }

    /// Reads the stored node count (`_Mysize` at `+0x08`).
    #[inline]
    pub fn size(self, m: &Memory) -> Result<usize> {
        let addr = self.addr().checked_add(8).ok_or_else(|| "NativeMap size address overflow".to_string())?;
        Ok(m.u64(addr)? as usize)
    }

    /// Walks all live tree nodes, bounded by `most`.
    #[inline]
    pub fn nodes(self, m: &Memory, most: usize) -> Result<Vec<usize>> {
        let head = self.head(m)?;
        if head == 0 {
            return Err("NativeMap head is null".to_string());
        }
        containers::map(m, head, most)
    }

    /// Walks all live tree nodes and reads the pointer stored at `map::VALUE` (`+0x20`).
    #[inline]
    pub fn ptr_values(self, m: &Memory, most: usize) -> Result<Vec<usize>> {
        let mut out = Vec::new();
        for node in self.nodes(m, most)? {
            let val_addr = node.checked_add(map::VALUE).ok_or_else(|| "NativeMap value address overflow".to_string())?;
            out.push(m.ptr(val_addr)?);
        }
        Ok(out)
    }
}

/// Strongly typed handle to an embedded MSVC `std::set<T*>` / `std::map<T*, ...>`
/// header (`0x10` bytes) whose node `map::VALUE` (`+0x20`) stores a pointer `T*`.
#[repr(transparent)]
pub struct PtrTree<T>(NonZeroUsize, PhantomData<fn() -> T>);
impl_typed_container_handle!(PtrTree<T>, size = 0x10);

impl<T: NativeObject> PtrTree<T> {
    /// Reads the sentinel head node pointer (`_Myhead` at `+0x00`).
    #[inline]
    pub fn head(self, m: &Memory) -> Result<usize> {
        m.ptr(self.addr())
    }

    /// Reads the stored node count (`_Mysize` at `+0x08`).
    #[inline]
    pub fn size(self, m: &Memory) -> Result<usize> {
        let addr = self.addr().checked_add(8).ok_or_else(|| "PtrTree size address overflow".to_string())?;
        Ok(m.u64(addr)? as usize)
    }

    /// Walks all live tree nodes, bounded by `most`.
    #[inline]
    pub fn nodes(self, m: &Memory, most: usize) -> Result<Vec<usize>> {
        let head = self.head(m)?;
        if head == 0 {
            return Err("PtrTree head is null".to_string());
        }
        containers::map(m, head, most)
    }

    /// Walks all live tree nodes and returns all non-null element handles at `map::VALUE`.
    #[inline]
    pub fn read(self, m: &Memory, most: usize) -> Result<Vec<T>> {
        let mut out = Vec::new();
        for node in self.nodes(m, most)? {
            let val_addr = node.checked_add(map::VALUE).ok_or_else(|| "PtrTree value address overflow".to_string())?;
            if let Some(item) = T::from_addr(m.ptr(val_addr)?) {
                out.push(item);
            }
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
        assert_eq!(pvec.len(&m, 10).unwrap(), 3);
        assert_eq!(pvec.get(&m, 0, 10).unwrap(), Child::from_addr(c1.at()));
        assert_eq!(pvec.get(&m, 1, 10).unwrap(), None);
        assert_eq!(pvec.get(&m, 3, 10).unwrap(), None);
        assert_eq!(unsafe { pvec.get_raw(2) }, Child::from_addr(c2.at()));
        assert_eq!(unsafe { pvec.get_raw(3) }, None);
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
        assert_eq!(unsafe { vvec.raw_bounds() }, Some((val_buf.at(), 3)));
        assert_eq!(unsafe { vvec.get_raw(2) }, Some(-300));
        assert_eq!(unsafe { vvec.get_raw(3) }, None);

        // ValVec<i16> & NativeWrite for i16
        let i16_buf = Object::new(6);
        <i16 as NativeWrite>::write_mem(&m, i16_buf.at(), i16::MIN).unwrap();
        unsafe { <i16 as NativeWrite>::write_raw(i16_buf.at() + 2, -12) };
        <i16 as NativeWrite>::write_mem(&m, i16_buf.at() + 4, i16::MAX).unwrap();
        let i16_vec_obj = Object::new(0x18).u64(0, i16_buf.at() as u64).u64(8, (i16_buf.at() + 6) as u64);
        let i16_vec = ValVec::<i16>::from_addr(i16_vec_obj.at()).unwrap();
        assert_eq!(i16_vec.read(&m, 10).unwrap(), vec![i16::MIN, -12, i16::MAX]);
        assert_eq!(unsafe { i16_vec.get_raw(0) }, Some(i16::MIN));
        assert_eq!(unsafe { i16_vec.get_raw(2) }, Some(i16::MAX));

        // StructVec<Child>
        let sbuf = Object::new(0x20).i32(Child::VALUE, 7).i32(0x10 + Child::VALUE, 9);
        let svec_obj = Object::new(0x18).u64(0, sbuf.at() as u64).u64(8, (sbuf.at() + 0x20) as u64);
        let svec = StructVec::<Child>::from_addr(svec_obj.at()).unwrap();
        assert_eq!(svec.len(&m, 10).unwrap(), 2);
        assert_eq!(svec.get(&m, 0, 10).unwrap().unwrap().value(&m).unwrap(), 7);
        assert_eq!(svec.get(&m, 1, 10).unwrap().unwrap().value(&m).unwrap(), 9);
        assert_eq!(svec.get(&m, 2, 10).unwrap(), None);
        assert_eq!(unsafe { svec.raw_bounds() }, Some((sbuf.at(), 2)));
        assert_eq!(unsafe { svec.get_raw(1).unwrap().value_raw() }, 9);
        assert_eq!(unsafe { svec.get_raw(2) }, None);
        let all_s = svec.read(&m, 10).unwrap();
        assert_eq!(all_s.len(), 2);
        let null_begin_svec_obj = Object::new(0x18).u64(0, 0).u64(8, 0x20);
        let null_begin_svec = StructVec::<Child>::from_addr(null_begin_svec_obj.at()).unwrap();
        assert!(null_begin_svec.read(&m, 10).is_err());
        assert!(null_begin_svec.get(&m, 1, 10).is_err());

        // PtrCArray<Child>
        let carray_obj = Object::new(0x18).vector(containers::ARRAY_DATA, &[0, c1.at() as u64, c2.at() as u64]).i32(containers::ARRAY_COUNT, 3);
        let carray = PtrCArray::<Child>::from_addr(carray_obj.at()).unwrap();
        assert_eq!(carray.len(&m, 10).unwrap(), 3);
        assert_eq!(<PtrCArray<Child> as SizedNativeObject>::SIZE, 0x18);
        assert_eq!(<InlineArray<i32, 3> as SizedNativeObject>::SIZE, 12);
        assert_eq!(carray.get(&m, 0, 10).unwrap(), None);
        assert_eq!(carray.get(&m, 1, 10).unwrap(), Child::from_addr(c1.at()));
        assert_eq!(carray.get(&m, 3, 10).unwrap(), None);
        assert_eq!(unsafe { carray.get_raw(2) }, Child::from_addr(c2.at()));
        assert_eq!(unsafe { carray.get_raw(3) }, None);
        assert_eq!(carray.read(&m, 10).unwrap().len(), 2);
        assert_eq!(unsafe { carray.raw_slice() }.len(), 3);
        let empty_carray_obj = Object::new(0x18).u64(containers::ARRAY_DATA, 0).i32(containers::ARRAY_COUNT, 0);
        assert_eq!(PtrCArray::<Child>::from_addr(empty_carray_obj.at()).unwrap().get(&m, 0, 10).unwrap(), None);
        let bad_carray_obj = Object::new(0x18).u64(containers::ARRAY_DATA, 0).i32(containers::ARRAY_COUNT, 2);
        assert!(PtrCArray::<Child>::from_addr(bad_carray_obj.at()).unwrap().get(&m, 0, 10).is_err());

        // InlineArray<i32, 3>
        let inline_obj = Object::new(12).i32(0, 5).i32(4, 15).i32(8, 25);
        let arr = InlineArray::<i32, 3>::from_addr(inline_obj.at()).unwrap();
        assert_eq!(arr.get(&m, 2).unwrap(), 25);
        assert!(arr.get(&m, 3).is_err());
        assert_eq!(unsafe { arr.get_raw(1) }, Some(15));
        assert_eq!(unsafe { arr.get_raw(3) }, None);
        assert_eq!(arr.read_all(&m).unwrap(), vec![5, 15, 25]);

        // PtrList<Child> skips removed tombstone nodes
        let c_dead = Object::new(0x10).i32(Child::VALUE, 99);
        let pn3 = Object::new(list::NODE_SIZE).u64(list::ITEM, c2.at() as u64);
        let pn2 = Object::new(list::NODE_SIZE).u64(list::ITEM, c_dead.at() as u64).u64(list::NEXT, pn3.at() as u64).u8(list::REMOVED, 1);
        let pn1 = Object::new(list::NODE_SIZE).u64(list::ITEM, c1.at() as u64).u64(list::NEXT, pn2.at() as u64);
        let plist_obj = Object::new(list::SIZE).u64(list::HEAD, pn1.at() as u64).u64(list::TAIL, pn3.at() as u64).i32(list::COUNT, 2).u8(list::CHANGING, 1);
        let plist = PtrList::<Child>::from_addr(plist_obj.at()).unwrap();
        assert_eq!(plist.count(&m).unwrap(), 2);
        assert!(plist.changing(&m).unwrap());
        assert_eq!(plist.read(&m, 10).unwrap(), vec![Child::from_addr(c1.at()).unwrap(), Child::from_addr(c2.at()).unwrap()]);

        // ValList<Tag> skips removed tombstone nodes
        let t1 = Tag(0x0100_0001_0041_5246);
        let t_dead = Tag(0x0100_0003_0047_4e45);
        let t2 = Tag(0x0100_0002_0052_5554);
        let vn3 = Object::new(list::NODE_SIZE).u64(list::ITEM, t2.0);
        let vn2 = Object::new(list::NODE_SIZE).u64(list::ITEM, t_dead.0).u64(list::NEXT, vn3.at() as u64).u8(list::REMOVED, 1);
        let vn1 = Object::new(list::NODE_SIZE).u64(list::ITEM, t1.0).u64(list::NEXT, vn2.at() as u64);
        let vlist_obj = Object::new(list::SIZE).u64(list::HEAD, vn1.at() as u64).i32(list::COUNT, 2);
        let vlist = ValList::<Tag>::from_addr(vlist_obj.at()).unwrap();
        assert_eq!(vlist.read(&m, 10).unwrap(), vec![t1, t2]);

        // NativeString (inline SSO and heap-allocated)
        assert_eq!(std::mem::size_of::<NativeString>(), std::mem::size_of::<usize>());
        assert_eq!(<NativeString as SizedNativeObject>::SIZE, game_string::OBJECT);
        let str_obj = Object::new(game_string::OBJECT).string(0, "ab_splendor");
        let nstr = NativeString::from_addr(str_obj.at()).unwrap();
        assert_eq!(nstr.key(&m).unwrap(), "ab_splendor");
        assert_eq!(nstr.shown(&m).unwrap(), "ab_splendor");
        assert_eq!(unsafe { nstr.raw_bytes() }, b"ab_splendor");

        let heap_bytes = b"ab_justified_wars\0";
        let heap_str_obj = Object::new(game_string::OBJECT).u64(0, heap_bytes.as_ptr() as u64).u64(game_string::SIZE, 17).u64(game_string::CAPACITY, 31);
        let heap_nstr = NativeString::from_addr(heap_str_obj.at()).unwrap();
        assert_eq!(heap_nstr.key(&m).unwrap(), "ab_justified_wars");
        assert_eq!(unsafe { heap_nstr.raw_bytes() }, b"ab_justified_wars");
        let empty_str_obj = Object::new(game_string::OBJECT).u64(game_string::SIZE, 0).u64(game_string::CAPACITY, game_string::INLINE as u64);
        assert_eq!(unsafe { NativeString::from_addr(empty_str_obj.at()).unwrap().raw_bytes() }, b"");
        let null_heap_str_obj = Object::new(game_string::OBJECT).u64(0, 0).u64(game_string::SIZE, 10).u64(game_string::CAPACITY, 31);
        let null_heap_nstr = NativeString::from_addr(null_heap_str_obj.at()).unwrap();
        assert_eq!(unsafe { null_heap_nstr.raw_bytes() }, b"");
        assert_eq!(unsafe { null_heap_nstr.len_raw() }, 10);
        assert_eq!(unsafe { null_heap_nstr.raw_bytes_bounded(1024) }, None);
        assert_eq!(unsafe { heap_nstr.raw_bytes_bounded(1024) }, Some(&b"ab_justified_wars"[..]));
        assert_eq!(unsafe { heap_nstr.raw_bytes_bounded(8) }, None);
        let torn_str_obj = Object::new(game_string::OBJECT).u64(game_string::SIZE, 32).u64(game_string::CAPACITY, 15);
        let torn_nstr = NativeString::from_addr(torn_str_obj.at()).unwrap();
        assert_eq!(unsafe { torn_nstr.len_raw() }, 32);
        assert_eq!(unsafe { torn_nstr.raw_bytes_bounded(1024) }, None);

        // NativeMap & PtrTree<Child>
        assert_eq!(std::mem::size_of::<NativeMap>(), std::mem::size_of::<usize>());
        assert_eq!(<NativeMap as SizedNativeObject>::SIZE, 0x10);
        assert_eq!(<PtrTree<Child> as SizedNativeObject>::SIZE, 0x10);
        let tree_head = Object::map(&[c1.at() as u64, c2.at() as u64]);
        let tree_hdr = Object::new(0x10).points_to(0, tree_head).u64(8, 2);
        let nmap = NativeMap::from_addr(tree_hdr.at()).unwrap();
        assert_eq!(nmap.size(&m).unwrap(), 2);
        let mut ptrs = nmap.ptr_values(&m, 10).unwrap();
        ptrs.sort_unstable();
        let mut expected = vec![c1.at(), c2.at()];
        expected.sort_unstable();
        assert_eq!(ptrs, expected);
        let ptree = PtrTree::<Child>::from_addr(tree_hdr.at()).unwrap();
        let mut children = ptree.read(&m, 10).unwrap();
        children.sort_unstable();
        let mut expected_c = vec![Child::from_addr(c1.at()).unwrap(), Child::from_addr(c2.at()).unwrap()];
        expected_c.sort_unstable();
        assert_eq!(children, expected_c);
        let null_tree_hdr = Object::new(0x10);
        assert!(NativeMap::from_addr(null_tree_hdr.at()).unwrap().nodes(&m, 10).is_err());
        assert!(PtrTree::<Child>::from_addr(null_tree_hdr.at()).unwrap().nodes(&m, 10).is_err());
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
