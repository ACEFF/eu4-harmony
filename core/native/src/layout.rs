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
use crate::{containers, memory::Memory, objects::campaign::Tag};
use eu4_harmony_core_base::Result;

/// Marker trait implemented by every strongly typed native game-object handle.
pub trait NativeObject: Copy + Sized {
    /// Wraps a raw address, returning `None` for null (`0`).
    fn from_addr(addr: usize) -> Option<Self>;
    /// Raw address of this native object in `eu4.exe` memory.
    fn addr(self) -> usize;
}

/// A value readable from a native game object field, both through SEH-guarded
/// [`Memory`] and via direct hot-path dereference.
pub trait NativeValue: Sized {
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
/// copying or SEH overhead. Returns an empty slice when empty or malformed.
///
/// # Safety
/// `vec_addr` must point to a live `std::vector<T*>` whose backing buffer stays
/// valid and unmutated for `'a`, and every entry must be 8-byte aligned.
#[inline(always)]
pub unsafe fn raw_ptr_vec_slice<'a, T: NativeObject>(vec_addr: usize) -> &'a [Option<T>] {
    let Some((begin, count)) = (unsafe { raw_ptr_vec_bounds(vec_addr) }) else {
        return &[];
    };
    debug_assert_eq!(std::mem::size_of::<Option<T>>(), std::mem::size_of::<usize>());
    debug_assert_eq!(std::mem::align_of::<Option<T>>(), std::mem::align_of::<usize>());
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
/// without copying or SEH overhead.
///
/// # Safety
/// `array_addr` must point to a live `CArray<T*>` whose backing buffer stays
/// valid and unmutated for `'a`.
#[inline(always)]
pub unsafe fn raw_carray_slice<'a, T: NativeObject>(array_addr: usize) -> &'a [Option<T>] {
    let Some((data, count)) = (unsafe { raw_carray_bounds(array_addr) }) else {
        return &[];
    };
    debug_assert_eq!(std::mem::size_of::<Option<T>>(), std::mem::size_of::<usize>());
    debug_assert_eq!(std::mem::align_of::<Option<T>>(), std::mem::align_of::<usize>());
    unsafe { std::slice::from_raw_parts(data as *const Option<T>, count) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::Object;
    use eu4_harmony_core_macros::native_object;

    native_object! {
        pub struct Child {
            value: i32 @ 0x08,
        }
    }

    native_object! {
        pub struct Embedded {
            flag: bool @ 0x04,
        }
    }

    native_object! {
        pub struct Parent {
            /// A mutable counter.
            mut count: i32 @ 0x10,
            child: Option<Child> @ 0x18,
            tag: Tag @ 0x20,
            sub inner: Embedded @ 0x30,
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
        assert_eq!(Parent::from_addr(0), None);

        let m = Memory { base: 0 };
        let child_obj = Object::new(0x10).i32(Child::VALUE, 77);
        let child_addr = child_obj.at();
        let parent_obj = Object::new(0x40)
            .i32(Parent::COUNT, 12)
            .points_to(Parent::CHILD, child_obj)
            .u64(Parent::TAG, 0x0100_0002_0041_5246)
            .u8(Parent::INNER + Embedded::FLAG, 1);

        let parent = Parent::from_addr(parent_obj.at()).expect("non-null parent");
        assert_eq!(parent.count(&m).unwrap(), 12);
        assert_eq!(unsafe { parent.count_raw() }, 12);
        assert_eq!(parent.tag(&m).unwrap(), Tag(0x0100_0002_0041_5246));
        assert!(parent.inner().flag(&m).unwrap());
        assert!(unsafe { parent.inner().flag_raw() });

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
