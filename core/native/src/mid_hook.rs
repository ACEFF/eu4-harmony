//! Declarative mid-function hooks for `Point::jump` sites.
//!
//! Each `mid_hook!` expands into a small naked stub that preserves `rbp`,
//! `rflags`, and `rax`, aligns the stack, passes a static [`MidHookMeta`]
//! pointer to `eu4h_mid_hook_dispatch` (`observer.asm`), and routes to one of
//! the declared `Resume` targets via `eax` upon return.
//!
//! Design properties:
//! - Rust callbacks receive a typed [`MidContext`] with true entry `game_rbp`,
//!   read-only entry `game_rsp`, all 16 GPRs, restricted arithmetic `RFLAGS`,
//!   and volatile `xmm0..xmm5`.
//! - `eu4h_mid_hook_dispatch` carries a static Win64 `.pdata` machine frame
//!   (`UWOP_PUSH_MACHFRAME`) populated directly from `MidHookMeta.jump_site`
//!   (written at installation by [`crate::points::Point::mid_hook`]), avoiding
//!   `stub_cache` and the fixed-size `eu4h_jump_stubs` table.
//! - Every invocation pairs its `call eu4h_mid_hook_dispatch` with a standard
//!   Win64 epilog (`add rsp, 158h; ret`), preserving CPU RSB prediction, CET
//!   shadow-stack compatibility, and clean sampling/SEH unwinding.
//! - For `Point::replace` wrappers that need to inspect registers and either
//!   return early or tail-jump to the original function with every register,
//!   XMM lane, and stack argument intact, use [`crate::replace_hook!`] with
//!   [`crate::points::Point::replace_hook`].

use crate::points::Resume;
use std::sync::atomic::{AtomicUsize, Ordering};

#[doc(hidden)]
pub use eu4_harmony_core_base::guarded as __guarded;

unsafe extern "C" {
    #[doc(hidden)]
    pub fn eu4h_mid_hook_dispatch();
    #[doc(hidden)]
    pub fn eu4h_replace_hook_dispatch();
}

/// Static metadata passed by each `mid_hook!` stub to `eu4h_mid_hook_dispatch`.
#[repr(C)]
pub struct MidHookMeta {
    /// Macro-generated Rust entry point returning the target exit index (`0..N-1`).
    pub handler: unsafe extern "C-unwind" fn(*mut MidContext) -> u32,
    /// True game address of the `Point::mid_hook` site, populated at install time.
    /// When `0` (unit tests invoking a stub directly via `call`), the trampoline
    /// falls back to `ret_into_stub` for leaf-frame unwinding back to the test
    /// caller; production hooks must always be installed via `Point::mid_hook`.
    pub jump_site: AtomicUsize,
}

/// Opaque handle emitted by `mid_hook!` and accepted only by
/// [`crate::points::Point::mid_hook`].
pub struct MidHook {
    stub: unsafe extern "C" fn(),
    resume: &'static [Resume],
    meta: &'static MidHookMeta,
}

impl MidHook {
    #[doc(hidden)]
    pub const fn __new(stub: unsafe extern "C" fn(), resume: &'static [Resume], meta: &'static MidHookMeta) -> Self {
        Self { stub, resume, meta }
    }

    pub(crate) fn stub_addr(&self) -> usize {
        self.stub as *const () as usize
    }

    pub(crate) fn resume(&self) -> &'static [Resume] {
        self.resume
    }

    pub(crate) fn meta(&self) -> &'static MidHookMeta {
        self.meta
    }
}

/// Control-flow choice returned by a [`crate::replace_hook!`] callback.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replace {
    /// Restore `MidContext` (including any return value written to `ctx.rax` /
    /// `ctx.xmm[0]`) and return directly to the game's caller.
    Return = 0,
    /// Restore `MidContext` and tail-jump into the original function trampoline
    /// with all registers, stack arguments, and caller return address intact.
    Original = 1,
}

/// Opaque handle emitted by [`crate::replace_hook!`] and accepted only by
/// [`crate::points::Point::replace_hook`].
pub struct ReplaceHook {
    stub: unsafe extern "C" fn(),
    original: &'static AtomicUsize,
}

impl ReplaceHook {
    #[doc(hidden)]
    pub const fn __new(stub: unsafe extern "C" fn(), original: &'static AtomicUsize) -> Self {
        Self { stub, original }
    }

    pub(crate) fn stub_addr(&self) -> usize {
        self.stub as *const () as usize
    }

    pub(crate) fn original_slot(&self) -> &'static AtomicUsize {
        self.original
    }

    /// Address of the original function trampoline populated by `Point::replace_hook`.
    #[inline]
    pub fn original_addr(&self) -> usize {
        self.original.load(Ordering::Acquire)
    }

    /// Returns the typed trampoline function pointer populated by
    /// [`crate::points::Point::replace_hook`], asserting that the hook was
    /// installed before use.
    ///
    /// # Safety
    /// `F` must be a function pointer matching the replaced game function's
    /// calling convention and signature.
    #[inline]
    pub unsafe fn original<F: Copy>(&self) -> F {
        assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<usize>(), "not a function pointer");
        let addr = self.original.load(Ordering::Acquire);
        assert!(addr != 0, "a replace_hook original was called before installation");
        unsafe { std::mem::transmute_copy(&addr) }
    }
}

/// Full CPU register snapshot captured at a `Point::mid_hook` or
/// `Point::replace_hook` entry and written back before resuming the game:
/// all 16 GPRs, `rflags`, and all 16 `xmm0..xmm15` vector registers.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct MidContext {
    pub rax: usize,
    pub rbx: usize,
    pub rcx: usize,
    pub rdx: usize,
    pub rsi: usize,
    pub rdi: usize,
    pub rbp: usize,
    rsp: usize,
    pub r8: usize,
    pub r9: usize,
    pub r10: usize,
    pub r11: usize,
    pub r12: usize,
    pub r13: usize,
    pub r14: usize,
    pub r15: usize,
    rflags: usize,
    _pad: usize,
    pub xmm: [[u8; 16]; 16],
}

// Lock every field offset read by `eu4h_mid_hook_dispatch` in `observer.asm`.
const _: () = {
    assert!(std::mem::size_of::<MidContext>() == 0x190);
    assert!(std::mem::offset_of!(MidHookMeta, handler) == 0x00);
    assert!(std::mem::offset_of!(MidHookMeta, jump_site) == 0x08);
    assert!(std::mem::offset_of!(MidContext, rax) == 0x00);
    assert!(std::mem::offset_of!(MidContext, rbx) == 0x08);
    assert!(std::mem::offset_of!(MidContext, rcx) == 0x10);
    assert!(std::mem::offset_of!(MidContext, rdx) == 0x18);
    assert!(std::mem::offset_of!(MidContext, rsi) == 0x20);
    assert!(std::mem::offset_of!(MidContext, rdi) == 0x28);
    assert!(std::mem::offset_of!(MidContext, rbp) == 0x30);
    assert!(std::mem::offset_of!(MidContext, rsp) == 0x38);
    assert!(std::mem::offset_of!(MidContext, r8) == 0x40);
    assert!(std::mem::offset_of!(MidContext, r9) == 0x48);
    assert!(std::mem::offset_of!(MidContext, r10) == 0x50);
    assert!(std::mem::offset_of!(MidContext, r11) == 0x58);
    assert!(std::mem::offset_of!(MidContext, r12) == 0x60);
    assert!(std::mem::offset_of!(MidContext, r13) == 0x68);
    assert!(std::mem::offset_of!(MidContext, r14) == 0x70);
    assert!(std::mem::offset_of!(MidContext, r15) == 0x78);
    assert!(std::mem::offset_of!(MidContext, rflags) == 0x80);
    assert!(std::mem::offset_of!(MidContext, xmm) == 0x90);
};

macro_rules! gpr32_accessors {
    ($($get:ident, $set:ident => $field:ident);+ $(;)?) => {
        $(
            #[inline]
            pub fn $get(&self) -> u32 {
                self.$field as u32
            }

            /// Writes the low 32 bits and zero-extends the upper 32 bits, matching
            /// x64 32-bit register writes (`mov eXX, val`).
            #[inline]
            pub fn $set(&mut self, value: u32) {
                self.$field = value as usize;
            }
        )+
    };
}

impl MidContext {
    pub const CF: usize = 1 << 0;
    pub const PF: usize = 1 << 2;
    pub const AF: usize = 1 << 4;
    pub const ZF: usize = 1 << 6;
    pub const SF: usize = 1 << 7;
    pub const OF: usize = 1 << 11;
    /// Arithmetic status flags that user-mode callbacks may safely modify
    /// (excluding control flags such as `DF` bit 10 and `TF` bit 8).
    pub const ARITH_FLAGS: usize = Self::CF | Self::PF | Self::AF | Self::ZF | Self::SF | Self::OF;

    /// True `rsp` upon entering the hooked instruction (read-only).
    #[inline]
    pub fn rsp(&self) -> usize {
        self.rsp
    }

    /// Raw `RFLAGS` snapshot (read-only).
    #[inline]
    pub fn rflags(&self) -> usize {
        self.rflags
    }

    /// Address relative to the game's original frame pointer `[game_rbp + offset]`.
    #[inline]
    pub fn frame_addr(&self, offset: isize) -> usize {
        self.rbp.wrapping_add_signed(offset)
    }

    /// Address relative to the game's original stack pointer `[game_rsp + offset]`.
    #[inline]
    pub fn stack_addr(&self, offset: isize) -> usize {
        self.rsp.wrapping_add_signed(offset)
    }

    gpr32_accessors! {
        eax, set_eax => rax;
        ebx, set_ebx => rbx;
        ecx, set_ecx => rcx;
        edx, set_edx => rdx;
        esi, set_esi => rsi;
        edi, set_edi => rdi;
        ebp, set_ebp => rbp;
        r8d, set_r8d => r8;
        r9d, set_r9d => r9;
        r10d, set_r10d => r10;
        r11d, set_r11d => r11;
        r12d, set_r12d => r12;
        r13d, set_r13d => r13;
        r14d, set_r14d => r14;
        r15d, set_r15d => r15;
    }

    #[inline]
    pub fn flag(&self, bit: usize) -> bool {
        (self.rflags & bit) != 0
    }

    /// Sets or clears arithmetic status bits (masked to [`Self::ARITH_FLAGS`]).
    #[inline]
    pub fn set_flag(&mut self, bit: usize, on: bool) {
        debug_assert!(bit != 0 && (bit & !Self::ARITH_FLAGS) == 0, "only arithmetic flags (0x08D5) may be mutated");
        let safe = bit & Self::ARITH_FLAGS;
        if on {
            self.rflags |= safe;
        } else {
            self.rflags &= !safe;
        }
    }

    #[inline]
    pub fn cf(&self) -> bool {
        self.flag(Self::CF)
    }

    #[inline]
    pub fn set_cf(&mut self, on: bool) {
        self.set_flag(Self::CF, on);
    }

    #[inline]
    pub fn pf(&self) -> bool {
        self.flag(Self::PF)
    }

    #[inline]
    pub fn set_pf(&mut self, on: bool) {
        self.set_flag(Self::PF, on);
    }

    #[inline]
    pub fn af(&self) -> bool {
        self.flag(Self::AF)
    }

    #[inline]
    pub fn set_af(&mut self, on: bool) {
        self.set_flag(Self::AF, on);
    }

    #[inline]
    pub fn zf(&self) -> bool {
        self.flag(Self::ZF)
    }

    #[inline]
    pub fn set_zf(&mut self, on: bool) {
        self.set_flag(Self::ZF, on);
    }

    #[inline]
    pub fn sf(&self) -> bool {
        self.flag(Self::SF)
    }

    #[inline]
    pub fn set_sf(&mut self, on: bool) {
        self.set_flag(Self::SF, on);
    }

    #[inline]
    pub fn of(&self) -> bool {
        self.flag(Self::OF)
    }

    #[inline]
    pub fn set_of(&mut self, on: bool) {
        self.set_flag(Self::OF, on);
    }

    /// Reads the low 32-bit `f32` lane of `xmm[idx]` (`idx` in `0..16`).
    #[inline]
    pub fn xmm_f32(&self, idx: usize) -> f32 {
        f32::from_le_bytes(self.xmm[idx][..4].try_into().unwrap())
    }

    /// Writes the low 32-bit `f32` lane of `xmm[idx]`, preserving upper lanes (`movss`).
    #[inline]
    pub fn set_xmm_f32(&mut self, idx: usize, value: f32) {
        self.xmm[idx][..4].copy_from_slice(&value.to_le_bytes());
    }

    /// Reads the low 64-bit `f64` lane of `xmm[idx]` (`idx` in `0..16`).
    #[inline]
    pub fn xmm_f64(&self, idx: usize) -> f64 {
        f64::from_le_bytes(self.xmm[idx][..8].try_into().unwrap())
    }

    /// Writes the low 64-bit `f64` lane of `xmm[idx]`, preserving upper lanes (`movsd`).
    #[inline]
    pub fn set_xmm_f64(&mut self, idx: usize, value: f64) {
        self.xmm[idx][..8].copy_from_slice(&value.to_le_bytes());
    }
}

/// Declares a typed mid-function hook static (`MidHook`) for
/// [`crate::points::Point::mid_hook`].
///
/// Supports 1 to 4 typed exits:
/// ```ignore
/// mid_hook! {
///     MY_HOOK(ctx) -> Hit = HIT_RVA, Miss = MISS_RVA => {
///         if should_hit(ctx.r13) {
///             Exit::Hit
///         } else {
///             Exit::Miss
///         }
///     }
/// }
/// ```
///
/// The body runs inside `eu4_harmony_core_base::guarded` (so panics terminate
/// cleanly via `fatal` rather than unwinding into game code). On normal
/// business early-returns (`Err`/`None`), compute before mutating `ctx` so
/// fallback exits observe unmodified registers.
#[macro_export]
macro_rules! mid_hook {
    // 1 exit
    (
        $(#[$attr:meta])*
        $vis:vis $name:ident($ctx:ident) -> $e0:ident = $r0:expr $(,)? => $body:block
    ) => {
        $crate::mid_hook!(@impl $(#[$attr])* $vis $name($ctx) [$e0] $body
            stub_body: (
                "push rbp",
                "mov rbp, rsp",
                "pushfq",
                "push rax",
                "and rsp, -16",
                "lea rax, [rip + {meta}]",
                "call {dispatch}",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e0}]",
                meta = sym __META,
                dispatch = sym $crate::mid_hook::eu4h_mid_hook_dispatch,
                e0 = sym __EXIT_0,
            )
            slots: [(__EXIT_0, $r0)]
        );
    };
    // 2 exits
    (
        $(#[$attr:meta])*
        $vis:vis $name:ident($ctx:ident) -> $e0:ident = $r0:expr, $e1:ident = $r1:expr $(,)? => $body:block
    ) => {
        $crate::mid_hook!(@impl $(#[$attr])* $vis $name($ctx) [$e0, $e1] $body
            stub_body: (
                "push rbp",
                "mov rbp, rsp",
                "pushfq",
                "push rax",
                "and rsp, -16",
                "lea rax, [rip + {meta}]",
                "call {dispatch}",
                "test eax, eax",
                "jnz 2f",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e0}]",
                "2:",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e1}]",
                meta = sym __META,
                dispatch = sym $crate::mid_hook::eu4h_mid_hook_dispatch,
                e0 = sym __EXIT_0,
                e1 = sym __EXIT_1,
            )
            slots: [(__EXIT_0, $r0), (__EXIT_1, $r1)]
        );
    };
    // 3 exits
    (
        $(#[$attr:meta])*
        $vis:vis $name:ident($ctx:ident) -> $e0:ident = $r0:expr, $e1:ident = $r1:expr, $e2:ident = $r2:expr $(,)? => $body:block
    ) => {
        $crate::mid_hook!(@impl $(#[$attr])* $vis $name($ctx) [$e0, $e1, $e2] $body
            stub_body: (
                "push rbp",
                "mov rbp, rsp",
                "pushfq",
                "push rax",
                "and rsp, -16",
                "lea rax, [rip + {meta}]",
                "call {dispatch}",
                "test eax, eax",
                "jnz 2f",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e0}]",
                "2:",
                "cmp eax, 1",
                "jne 3f",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e1}]",
                "3:",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e2}]",
                meta = sym __META,
                dispatch = sym $crate::mid_hook::eu4h_mid_hook_dispatch,
                e0 = sym __EXIT_0,
                e1 = sym __EXIT_1,
                e2 = sym __EXIT_2,
            )
            slots: [(__EXIT_0, $r0), (__EXIT_1, $r1), (__EXIT_2, $r2)]
        );
    };
    // 4 exits
    (
        $(#[$attr:meta])*
        $vis:vis $name:ident($ctx:ident) -> $e0:ident = $r0:expr, $e1:ident = $r1:expr, $e2:ident = $r2:expr, $e3:ident = $r3:expr $(,)? => $body:block
    ) => {
        $crate::mid_hook!(@impl $(#[$attr])* $vis $name($ctx) [$e0, $e1, $e2, $e3] $body
            stub_body: (
                "push rbp",
                "mov rbp, rsp",
                "pushfq",
                "push rax",
                "and rsp, -16",
                "lea rax, [rip + {meta}]",
                "call {dispatch}",
                "test eax, eax",
                "jnz 2f",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e0}]",
                "2:",
                "cmp eax, 1",
                "jne 3f",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e1}]",
                "3:",
                "cmp eax, 2",
                "jne 4f",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e2}]",
                "4:",
                "lea rsp, [rbp - 16]",
                "pop rax",
                "popfq",
                "pop rbp",
                "jmp qword ptr [rip + {e3}]",
                meta = sym __META,
                dispatch = sym $crate::mid_hook::eu4h_mid_hook_dispatch,
                e0 = sym __EXIT_0,
                e1 = sym __EXIT_1,
                e2 = sym __EXIT_2,
                e3 = sym __EXIT_3,
            )
            slots: [(__EXIT_0, $r0), (__EXIT_1, $r1), (__EXIT_2, $r2), (__EXIT_3, $r3)]
        );
    };
    (@impl
        $(#[$attr:meta])*
        $vis:vis $name:ident($ctx:ident) [$($exit:ident),+] $body:block
        stub_body: ($($asm_tokens:tt)*)
        slots: [$(($slot:ident, $slot_rva:expr)),+]
    ) => {
        $(#[$attr])*
        $vis static $name: $crate::mid_hook::MidHook = {
            #[repr(u32)]
            enum Exit {
                $($exit),+
            }

            $(static $slot: ::std::sync::atomic::AtomicUsize = ::std::sync::atomic::AtomicUsize::new(0);)+

            static __RESUME: [$crate::points::Resume; [$(::core::stringify!($slot)),+].len()] = [
                $($crate::points::Resume { rva: $slot_rva, address: &$slot }),+
            ];

            unsafe extern "C-unwind" fn __handler(raw: *mut $crate::mid_hook::MidContext) -> u32 {
                $crate::mid_hook::__guarded(::core::concat!(::core::module_path!(), "::", ::core::stringify!($name)), || -> Exit {
                    let $ctx: &mut $crate::mid_hook::MidContext = unsafe { &mut *raw };
                    $body
                }) as u32
            }

            static __META: $crate::mid_hook::MidHookMeta = $crate::mid_hook::MidHookMeta {
                handler: __handler,
                jump_site: ::std::sync::atomic::AtomicUsize::new(0),
            };

            #[unsafe(naked)]
            unsafe extern "C" fn __stub() {
                ::std::arch::naked_asm!($($asm_tokens)*);
            }

            $crate::mid_hook::MidHook::__new(__stub, &__RESUME, &__META)
        };
    };
}

/// Declares a typed `Point::replace` passthrough hook static (`ReplaceHook`)
/// for [`crate::points::Point::replace_hook`].
///
/// The body receives `ctx: &mut MidContext` (with `ctx.stack_addr(0)` pointing
/// at the caller's return address and `ctx.stack_addr(0x28)` at stack argument
/// 5) and returns [`Replace::Return`] or [`Replace::Original`]:
/// ```ignore
/// replace_hook! {
///     MY_REPLACE(ctx) => {
///         if should_skip(ctx.rcx, ctx.rdx) {
///             ctx.rax = 0;
///             return Replace::Return;
///         }
///         Replace::Original
///     }
/// }
/// ```
#[macro_export]
macro_rules! replace_hook {
    (
        $(#[$attr:meta])*
        $vis:vis $name:ident($ctx:ident) => $body:block
    ) => {
        $(#[$attr])*
        $vis static $name: $crate::mid_hook::ReplaceHook = {
            use $crate::mid_hook::Replace;

            static __ORIGINAL: ::std::sync::atomic::AtomicUsize = ::std::sync::atomic::AtomicUsize::new(0);

            unsafe extern "C-unwind" fn __handler(raw: *mut $crate::mid_hook::MidContext) -> u32 {
                $crate::mid_hook::__guarded(::core::concat!(::core::module_path!(), "::", ::core::stringify!($name)), || -> Replace {
                    let $ctx: &mut $crate::mid_hook::MidContext = unsafe { &mut *raw };
                    $body
                }) as u32
            }

            #[unsafe(naked)]
            unsafe extern "C" fn __stub() {
                ::std::arch::naked_asm!(
                    "push rbp",
                    "mov rbp, rsp",
                    "pushfq",
                    "push rax",
                    "and rsp, -16",
                    "lea rax, [rip + {handler}]",
                    "call {dispatch}",
                    "test eax, eax",
                    "jnz 2f",
                    "lea rsp, [rbp - 16]",
                    "pop rax",
                    "popfq",
                    "pop rbp",
                    "ret",
                    "2:",
                    "lea rsp, [rbp - 16]",
                    "pop rax",
                    "popfq",
                    "pop rbp",
                    "jmp qword ptr [rip + {original}]",
                    handler = sym __handler,
                    dispatch = sym $crate::mid_hook::eu4h_replace_hook_dispatch,
                    original = sym __ORIGINAL,
                );
            }

            $crate::mid_hook::ReplaceHook::__new(__stub, &__ORIGINAL)
        };
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn context_helpers_zero_extend_32bit_and_restrict_flags() {
        let mut ctx = MidContext {
            rax: 0xDEAD_BEEF_1234_5678,
            rbx: 0,
            rcx: 0,
            rdx: 0,
            rsi: 0,
            rdi: 0xFFFF_FFFF_0000_0001,
            rbp: 0x1000,
            rsp: 0x2000,
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            rflags: 0x0202,
            _pad: 0,
            xmm: [[0xAA; 16]; 16],
        };

        assert_eq!(ctx.eax(), 0x1234_5678);
        ctx.set_eax(0xCAFE_BABE);
        assert_eq!(ctx.rax, 0x0000_0000_CAFE_BABE);

        ctx.set_edi(7);
        assert_eq!(ctx.rdi, 7);
        assert_eq!(ctx.frame_addr(-0x11), 0x1000 - 0x11);
        assert_eq!(ctx.stack_addr(0x28), 0x2028);

        ctx.set_zf(true);
        ctx.set_cf(true);
        assert!(ctx.zf());
        assert!(ctx.cf());
        ctx.set_zf(false);
        assert!(!ctx.zf());
        assert_eq!(ctx.rflags() & !(MidContext::ARITH_FLAGS), 0x0202);

        ctx.set_xmm_f32(2, 1.5);
        assert_eq!(ctx.xmm_f32(2), 1.5);
        assert_eq!(&ctx.xmm[2][4..], &[0xAA; 12]);

        ctx.set_xmm_f64(4, -3.25);
        assert_eq!(ctx.xmm_f64(4), -3.25);
        assert_eq!(&ctx.xmm[4][8..], &[0xAA; 8]);
    }

    #[cfg(not(miri))]
    mod native_tests {
        use super::*;

        // --- Test 1: Full GPR + XMM0..5 + RFLAGS fidelity (single & multi exit, both alignments) ---

        #[repr(C, align(16))]
        #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
        struct Snapshot {
            gprs: [usize; 15], // rax, rbx, rcx, rdx, rsi, rdi, rbp, r8..r15
            rflags: usize,
            rsp: usize,
            _pad: usize,
            xmm: [[u8; 16]; 16],
        }

        const SNAPSHOT_ARITH_MASK: usize = MidContext::ARITH_FLAGS;

        /// Deliberately clobbers every Win64 volatile GPR, `xmm0..xmm5`, and
        /// arithmetic flags so fidelity tests prove the trampoline restores them
        /// rather than passing by accident.
        #[inline(never)]
        fn clobber_volatiles() {
            unsafe {
                std::arch::asm!(
                    "mov rax, 0xdeadbeef00000001",
                    "mov rcx, 0xdeadbeef00000002",
                    "mov rdx, 0xdeadbeef00000003",
                    "mov r8,  0xdeadbeef00000004",
                    "mov r9,  0xdeadbeef00000005",
                    "mov r10, 0xdeadbeef00000006",
                    "mov r11, 0xdeadbeef00000007",
                    "pcmpeqd xmm0, xmm0",
                    "pcmpeqd xmm1, xmm1",
                    "pcmpeqd xmm2, xmm2",
                    "pcmpeqd xmm3, xmm3",
                    "pcmpeqd xmm4, xmm4",
                    "pcmpeqd xmm5, xmm5",
                    "xor eax, eax",
                    "sub eax, 1",
                    out("rax") _,
                    out("rcx") _,
                    out("rdx") _,
                    out("r8") _,
                    out("r9") _,
                    out("r10") _,
                    out("r11") _,
                    out("xmm0") _,
                    out("xmm1") _,
                    out("xmm2") _,
                    out("xmm3") _,
                    out("xmm4") _,
                    out("xmm5") _,
                    options(nomem, nostack),
                );
            }
        }

        mid_hook! {
            NOOP_SINGLE(ctx) -> Done = 0 => {
                // Touch SSE stack alignment, copy `*ctx` (verifying initialized `_pad`),
                // and clobber all volatile registers inside the Rust handler.
                let aligned = std::hint::black_box([0u128; 1]);
                let copied = std::hint::black_box(*ctx);
                std::hint::black_box((aligned, copied.rsp()));
                clobber_volatiles();
                Exit::Done
            }
        }

        mid_hook! {
            NOOP_MULTI(ctx) -> First = 0, Second = 0 => {
                clobber_volatiles();
                if ctx.eax() == 0 {
                    return Exit::First;
                }
                Exit::Second
            }
        }

        /// Runs `stub` with known values loaded into every GPR, `xmm0..xmm5`, and
        /// arithmetic `RFLAGS`, shifting entry `rsp` by `misalign` (0 or 8) so both
        /// `rsp % 16 == 0` and `rsp % 16 == 8` entries are tested.
        /// Captures the pre-entry and post-exit snapshots into `before` and `after`.
        #[unsafe(naked)]
        unsafe extern "C" fn probe_fidelity(
            _before: *mut Snapshot,
            _after: *mut Snapshot,
            _stub: usize,
            _resume_slot: *const AtomicUsize,
            _misalign: usize,
            _rax_init: usize,
        ) {
            std::arch::naked_asm!(
                "push rbp",
                "push rbx",
                "push rsi",
                "push rdi",
                "push r12",
                "push r13",
                "push r14",
                "push r15",
                // Save arguments and caller's callee-saved xmm6..xmm15 on our private frame.
                // Layout after 8 pushes (64B) + call ret (8B) => rsp % 16 == 8.
                // Stack args at entry were [entry_rsp+0x28]=misalign, [entry_rsp+0x30]=rax_init.
                // After 8 pushes (0x40): [rsp+0x68]=misalign, [rsp+0x70]=rax_init.
                "sub rsp, 0xd8",          // 0xd8 + 0x48 = 0x120 => rsp % 16 == 0
                "mov [rsp + 0x00], rcx",  // before
                "mov [rsp + 0x08], rdx",  // after
                "mov [rsp + 0x10], r8",   // stub
                "mov [rsp + 0x18], r9",   // resume_slot
                "mov rax, [rsp + 0x140]", // misalign (0xd8 + 0x68)
                "mov [rsp + 0x20], rax",
                "mov rax, [rsp + 0x148]", // rax_init (0xd8 + 0x70)
                "mov [rsp + 0x28], rax",
                "movdqa [rsp + 0x30], xmm6",
                "movdqa [rsp + 0x40], xmm7",
                "movdqa [rsp + 0x50], xmm8",
                "movdqa [rsp + 0x60], xmm9",
                "movdqa [rsp + 0x70], xmm10",
                "movdqa [rsp + 0x80], xmm11",
                "movdqa [rsp + 0x90], xmm12",
                "movdqa [rsp + 0xa0], xmm13",
                "movdqa [rsp + 0xb0], xmm14",
                "movdqa [rsp + 0xc0], xmm15",
                // Patch resume_slot -> 2f
                "lea r10, [rip + 2f]",
                "mov [r9], r10",
                // Stash frame anchor in a known location relative to rsp, then apply misalign.
                "mov r10, rsp",
                "sub rsp, [rsp + 0x20]", // subtract 0 or 8
                "push r10",              // [rsp] = saved frame pointer; entry_rsp = rsp
                // Load sentinel values into all 15 GPRs and xmm0..xmm5.
                "mov rcx, [r10 + 0x00]", // before
                "mov rax, [r10 + 0x28]", // rax_init
                "mov rbx, 0x1111111111111111",
                "mov rdx, 0x3333333333333333",
                "mov rsi, 0x4444444444444444",
                "mov rdi, 0x5555555555555555",
                "mov rbp, 0x6666666666666666",
                "mov r8,  0x8888888888888888",
                "mov r9,  0x9999999999999999",
                "mov r11, 0xbbbbbbbbbbbbbbbb",
                "mov r12, 0xcccccccccccccccc",
                "mov r13, 0xdddddddddddddddd",
                "mov r14, 0xeeeeeeeeeeeeeeee",
                "mov r15, 0xf1f1f1f1f1f1f1f1",
                // Fill before snapshot (rcx still points to before, r10 points to frame).
                "mov [rcx + 0x00], rax",
                "mov [rcx + 0x08], rbx",
                "mov [rcx + 0x18], rdx",
                "mov [rcx + 0x20], rsi",
                "mov [rcx + 0x28], rdi",
                "mov [rcx + 0x30], rbp",
                "mov [rcx + 0x38], r8",
                "mov [rcx + 0x40], r9",
                "mov [rcx + 0x50], r11",
                "mov [rcx + 0x58], r12",
                "mov [rcx + 0x60], r13",
                "mov [rcx + 0x68], r14",
                "mov [rcx + 0x70], r15",
                "mov [rcx + 0x80], rsp",
                // Fill xmm0..xmm15 from before's own memory patterns, then store them back.
                "movdqu xmm0, [rcx + 0x90]",
                "movdqu xmm1, [rcx + 0xa0]",
                "movdqu xmm2, [rcx + 0xb0]",
                "movdqu xmm3, [rcx + 0xc0]",
                "movdqu xmm4, [rcx + 0xd0]",
                "movdqu xmm5, [rcx + 0xe0]",
                "movdqu xmm6, [rcx + 0xf0]",
                "movdqu xmm7, [rcx + 0x100]",
                "movdqu xmm8, [rcx + 0x110]",
                "movdqu xmm9, [rcx + 0x120]",
                "movdqu xmm10, [rcx + 0x130]",
                "movdqu xmm11, [rcx + 0x140]",
                "movdqu xmm12, [rcx + 0x150]",
                "movdqu xmm13, [rcx + 0x160]",
                "movdqu xmm14, [rcx + 0x170]",
                "movdqu xmm15, [rcx + 0x180]",
                // Set r10 and rcx to sentinels last, and record them + target stub via stack.
                "mov [rcx + 0x10], rcx", // record rcx sentinel = before ptr
                "mov r10, 0xaaaaaaaaaaaaaaaa",
                "mov [rcx + 0x48], r10",
                // Clear all arithmetic flags first, then set CF=1, ZF=1, OF=1 (so SF=0 explicitly)
                // and record RFLAGS in before.
                "pushfq",
                "pop r11",
                "and r11, -0x8d6", // clear ARITH_FLAGS (0x8d5)
                "or r11, 0x841",   // OF(11) | ZF(6) | CF(0)
                "mov [rcx + 0x78], r11",
                "push r11",
                "mov r11, 0xbbbbbbbbbbbbbbbb",
                "popfq",
                // Jump into stub (using saved frame ptr at [rsp] without clobbering any reg/flags).
                "push rax",
                "mov rax, [rsp + 8]",    // saved frame pointer r10
                "mov rax, [rax + 0x10]", // stub address
                "xchg rax, [rsp]",       // restore rax, put stub on top of stack
                "ret",                   // jump into stub with rsp == entry_rsp!
                "2:",
                // Arrived back from stub! Capture everything into `after` before touching regs.
                "pushfq",
                "push rax",
                "push rcx",
                "mov rcx, [rsp + 0x18]", // saved frame pointer from [entry_rsp]
                "mov rcx, [rcx + 0x08]", // after
                "pop rax",               // original post-stub rcx
                "mov [rcx + 0x10], rax",
                "pop rax", // original post-stub rax
                "mov [rcx + 0x00], rax",
                "pop rax", // original post-stub rflags
                "mov [rcx + 0x78], rax",
                "mov [rcx + 0x08], rbx",
                "mov [rcx + 0x18], rdx",
                "mov [rcx + 0x20], rsi",
                "mov [rcx + 0x28], rdi",
                "mov [rcx + 0x30], rbp",
                "mov [rcx + 0x38], r8",
                "mov [rcx + 0x40], r9",
                "mov [rcx + 0x48], r10",
                "mov [rcx + 0x50], r11",
                "mov [rcx + 0x58], r12",
                "mov [rcx + 0x60], r13",
                "mov [rcx + 0x68], r14",
                "mov [rcx + 0x70], r15",
                "mov [rcx + 0x80], rsp",
                "movdqu [rcx + 0x90], xmm0",
                "movdqu [rcx + 0xa0], xmm1",
                "movdqu [rcx + 0xb0], xmm2",
                "movdqu [rcx + 0xc0], xmm3",
                "movdqu [rcx + 0xd0], xmm4",
                "movdqu [rcx + 0xe0], xmm5",
                "movdqu [rcx + 0xf0], xmm6",
                "movdqu [rcx + 0x100], xmm7",
                "movdqu [rcx + 0x110], xmm8",
                "movdqu [rcx + 0x120], xmm9",
                "movdqu [rcx + 0x130], xmm10",
                "movdqu [rcx + 0x140], xmm11",
                "movdqu [rcx + 0x150], xmm12",
                "movdqu [rcx + 0x160], xmm13",
                "movdqu [rcx + 0x170], xmm14",
                "movdqu [rcx + 0x180], xmm15",
                // Restore stack and callee-saved registers.
                "pop rsp", // restores saved frame pointer into rsp
                "movdqa xmm6, [rsp + 0x30]",
                "movdqa xmm7, [rsp + 0x40]",
                "movdqa xmm8, [rsp + 0x50]",
                "movdqa xmm9, [rsp + 0x60]",
                "movdqa xmm10, [rsp + 0x70]",
                "movdqa xmm11, [rsp + 0x80]",
                "movdqa xmm12, [rsp + 0x90]",
                "movdqa xmm13, [rsp + 0xa0]",
                "movdqa xmm14, [rsp + 0xb0]",
                "movdqa xmm15, [rsp + 0xc0]",
                "add rsp, 0xd8",
                "pop r15",
                "pop r14",
                "pop r13",
                "pop r12",
                "pop rdi",
                "pop rsi",
                "pop rbx",
                "pop rbp",
                "ret",
            );
        }

        fn init_xmm_pattern(snap: &mut Snapshot) {
            for (i, lane) in snap.xmm.iter_mut().enumerate() {
                for (j, byte) in lane.iter_mut().enumerate() {
                    *byte = ((i as u8 + 1) << 4) | (j as u8);
                }
            }
        }

        #[test]
        fn preserves_all_registers_xmm_and_rflags_across_alignments() {
            for misalign in [0usize, 8usize] {
                let mut before = Snapshot::default();
                let mut after = Snapshot::default();
                init_xmm_pattern(&mut before);
                unsafe {
                    probe_fidelity(&raw mut before, &raw mut after, NOOP_SINGLE.stub_addr(), NOOP_SINGLE.resume()[0].address, misalign, 0x0102_0304_0506_0708);
                }
                assert_eq!(after.gprs, before.gprs, "single-exit GPR mismatch (misalign={misalign})");
                assert_eq!(after.rsp, before.rsp, "single-exit RSP mismatch (misalign={misalign})");
                assert_eq!(after.rflags & SNAPSHOT_ARITH_MASK, before.rflags & SNAPSHOT_ARITH_MASK);
                assert_eq!(after.xmm, before.xmm, "single-exit XMM mismatch (misalign={misalign})");

                // Also test multi-exit (both exit 0 and exit 1), clearing the unselected
                // exit slot each time so taking the wrong branch crashes immediately.
                for (rax_init, exit_idx) in [(0usize, 0usize), (1usize, 1usize)] {
                    NOOP_MULTI.resume()[1 - exit_idx].address.store(0, Ordering::Release);
                    let mut before = Snapshot::default();
                    let mut after = Snapshot::default();
                    init_xmm_pattern(&mut before);
                    unsafe {
                        probe_fidelity(&raw mut before, &raw mut after, NOOP_MULTI.stub_addr(), NOOP_MULTI.resume()[exit_idx].address, misalign, rax_init);
                    }
                    assert_eq!(after.gprs, before.gprs, "multi-exit[{exit_idx}] GPR mismatch (misalign={misalign})");
                    assert_eq!(after.rsp, before.rsp, "multi-exit[{exit_idx}] RSP mismatch (misalign={misalign})");
                    assert_eq!(after.rflags & SNAPSHOT_ARITH_MASK, before.rflags & SNAPSHOT_ARITH_MASK);
                    assert_eq!(after.xmm, before.xmm, "multi-exit[{exit_idx}] XMM mismatch (misalign={misalign})");
                }
            }
        }

        // --- Test 2: frame_addr(-0x11) and stack_addr(0x28) exactness ---

        static OBSERVED_FRAME_BYTE: AtomicUsize = AtomicUsize::new(0);
        static OBSERVED_STACK_WORD: AtomicUsize = AtomicUsize::new(0);

        mid_hook! {
            ADDR_PROBE(ctx) -> Done = 0 => {
                let fb = unsafe { *(ctx.frame_addr(-0x11) as *const u8) };
                let sw = unsafe { *(ctx.stack_addr(0x28) as *const usize) };
                OBSERVED_FRAME_BYTE.store(usize::from(fb), Ordering::Relaxed);
                OBSERVED_STACK_WORD.store(sw, Ordering::Relaxed);
                Exit::Done
            }
        }

        #[unsafe(naked)]
        unsafe extern "C" fn probe_addresses(_stub: usize, _resume_slot: *const AtomicUsize, _misalign: usize) {
            std::arch::naked_asm!(
                "push rbp",
                "mov rbp, rsp",
                "sub rsp, 0x80",
                // Place sentinel byte at [game_rbp - 0x11].
                "mov byte ptr [rbp - 0x11], 0x5A",
                // Patch resume -> 2f
                "lea r10, [rip + 2f]",
                "mov [rdx], r10",
                // Apply optional 8-byte misalignment.
                "sub rsp, r8",
                // Place sentinel qword at [game_rsp + 0x28].
                "mov rax, 0x13579BDF2468ACE0",
                "mov [rsp + 0x28], rax",
                "jmp rcx",
                "2:",
                "mov rsp, rbp",
                "pop rbp",
                "ret",
            );
        }

        #[test]
        fn frame_addr_and_stack_addr_read_true_game_slots() {
            for misalign in [0usize, 8usize] {
                OBSERVED_FRAME_BYTE.store(0, Ordering::Relaxed);
                OBSERVED_STACK_WORD.store(0, Ordering::Relaxed);
                unsafe {
                    probe_addresses(ADDR_PROBE.stub_addr(), ADDR_PROBE.resume()[0].address, misalign);
                }
                assert_eq!(OBSERVED_FRAME_BYTE.load(Ordering::Relaxed), 0x5A, "misalign={misalign}");
                assert_eq!(OBSERVED_STACK_WORD.load(Ordering::Relaxed), 0x1357_9BDF_2468_ACE0, "misalign={misalign}");
            }
        }

        // --- Test 3: Register writeback, 32-bit zero extension, XMM, and restricted RFLAGS ---

        mid_hook! {
            MUTATE_PROBE(ctx) -> Done = 0 => {
                // Copy `*ctx` to exercise initialized `_pad`, then test both 1->0 and 0->1 flag flips.
                let orig = *ctx;
                assert!(orig.zf() && orig.cf() && orig.of());
                assert!(!orig.sf());
                ctx.rax = 0x1122_3344_5566_7788;
                ctx.set_edi(0xABCD_EF01);
                ctx.r8 = 0x8008_1355;
                ctx.r13 = 0xCAFE_F00D_1234_5678;
                ctx.rbp = 0x0000_0000_7777_8888;
                ctx.set_xmm_f32(0, 2.25);
                ctx.set_xmm_f64(3, -12.5);
                ctx.set_xmm_f32(6, 7.5);
                ctx.set_xmm_f64(15, -42.25);
                ctx.set_zf(false);
                ctx.set_cf(false);
                ctx.set_of(false);
                ctx.set_sf(true);
                return Exit::Done;
            }
        }

        #[test]
        fn writes_back_modified_registers_zero_extended_32bit_xmm_and_flags() {
            let mut before = Snapshot::default();
            let mut after = Snapshot::default();
            init_xmm_pattern(&mut before);
            unsafe {
                probe_fidelity(&raw mut before, &raw mut after, MUTATE_PROBE.stub_addr(), MUTATE_PROBE.resume()[0].address, 8, 0x9999);
            }
            assert_eq!(after.gprs[0], 0x1122_3344_5566_7788); // rax
            assert_eq!(after.gprs[5], 0x0000_0000_ABCD_EF01); // rdi zero-extended from set_edi
            assert_eq!(after.gprs[6], 0x0000_0000_7777_8888); // rbp
            assert_eq!(after.gprs[7], 0x8008_1355); // r8
            assert_eq!(after.gprs[12], 0xCAFE_F00D_1234_5678); // r13
            assert_eq!(after.rsp, before.rsp);
            assert_eq!(f32::from_le_bytes(after.xmm[0][..4].try_into().unwrap()), 2.25);
            assert_eq!(&after.xmm[0][4..], &before.xmm[0][4..]);
            assert_eq!(f64::from_le_bytes(after.xmm[3][..8].try_into().unwrap()), -12.5);
            assert_eq!(&after.xmm[3][8..], &before.xmm[3][8..]);
            assert_eq!(f32::from_le_bytes(after.xmm[6][..4].try_into().unwrap()), 7.5);
            assert_eq!(&after.xmm[6][4..], &before.xmm[6][4..]);
            assert_eq!(f64::from_le_bytes(after.xmm[15][..8].try_into().unwrap()), -42.25);
            assert_eq!(&after.xmm[15][8..], &before.xmm[15][8..]);
            // Verify both 1->0 (ZF, CF, OF) and 0->1 (SF) transitions.
            assert_eq!(after.rflags & MidContext::ZF, 0);
            assert_eq!(after.rflags & MidContext::CF, 0);
            assert_eq!(after.rflags & MidContext::OF, 0);
            assert_ne!(after.rflags & MidContext::SF, 0);
            // Control flags (DF bit 10, TF bit 8) remain clear.
            assert_eq!(after.rflags & ((1 << 10) | (1 << 8)), 0);
        }

        // --- Test 4: Multi-exit routing (3 exits & 4 exits) ---

        mid_hook! {
            THREE_WAY(ctx) -> Zero = 0, One = 0, Two = 0 => {
                match ctx.ecx() {
                    0 => Exit::Zero,
                    1 => Exit::One,
                    _ => Exit::Two,
                }
            }
        }

        mid_hook! {
            FOUR_WAY(ctx) -> Zero = 0, One = 0, Two = 0, Three = 0 => {
                if ctx.ecx() == 2 {
                    return Exit::Two;
                }
                match ctx.ecx() {
                    0 => Exit::Zero,
                    1 => Exit::One,
                    _ => Exit::Three,
                }
            }
        }

        #[unsafe(naked)]
        unsafe extern "C" fn probe_three_way(
            _choice: u32,
            _stub: usize,
            _slot0: *const AtomicUsize,
            _slot1: *const AtomicUsize,
            _slot2: *const AtomicUsize,
        ) -> u32 {
            std::arch::naked_asm!(
                "lea r10, [rip + 2f]",
                "mov [r8], r10",
                "lea r10, [rip + 3f]",
                "mov [r9], r10",
                "mov r11, [rsp + 0x28]",
                "lea r10, [rip + 4f]",
                "mov [r11], r10",
                "jmp rdx",
                "2:",
                "mov eax, 100",
                "ret",
                "3:",
                "mov eax, 200",
                "ret",
                "4:",
                "mov eax, 300",
                "ret",
            );
        }

        #[unsafe(naked)]
        unsafe extern "C" fn probe_four_way(
            _choice: u32,
            _stub: usize,
            _slot0: *const AtomicUsize,
            _slot1: *const AtomicUsize,
            _slot2: *const AtomicUsize,
            _slot3: *const AtomicUsize,
        ) -> u32 {
            std::arch::naked_asm!(
                "lea r10, [rip + 2f]",
                "mov [r8], r10",
                "lea r10, [rip + 3f]",
                "mov [r9], r10",
                "mov r11, [rsp + 0x28]",
                "lea r10, [rip + 4f]",
                "mov [r11], r10",
                "mov r11, [rsp + 0x30]",
                "lea r10, [rip + 5f]",
                "mov [r11], r10",
                "jmp rdx",
                "2:",
                "mov eax, 10",
                "ret",
                "3:",
                "mov eax, 20",
                "ret",
                "4:",
                "mov eax, 30",
                "ret",
                "5:",
                "mov eax, 40",
                "ret",
            );
        }

        #[test]
        fn routes_multi_exit_hooks_to_selected_resume_target() {
            let r3 = THREE_WAY.resume();
            unsafe {
                assert_eq!(probe_three_way(0, THREE_WAY.stub_addr(), r3[0].address, r3[1].address, r3[2].address), 100);
                assert_eq!(probe_three_way(1, THREE_WAY.stub_addr(), r3[0].address, r3[1].address, r3[2].address), 200);
                assert_eq!(probe_three_way(9, THREE_WAY.stub_addr(), r3[0].address, r3[1].address, r3[2].address), 300);
            }
            let r4 = FOUR_WAY.resume();
            unsafe {
                assert_eq!(probe_four_way(0, FOUR_WAY.stub_addr(), r4[0].address, r4[1].address, r4[2].address, r4[3].address), 10);
                assert_eq!(probe_four_way(1, FOUR_WAY.stub_addr(), r4[0].address, r4[1].address, r4[2].address, r4[3].address), 20);
                assert_eq!(probe_four_way(2, FOUR_WAY.stub_addr(), r4[0].address, r4[1].address, r4[2].address, r4[3].address), 30);
                assert_eq!(probe_four_way(7, FOUR_WAY.stub_addr(), r4[0].address, r4[1].address, r4[2].address, r4[3].address), 40);
            }
        }

        // --- Test 5: .pdata full-chain unwind + hardware SEH across mid_hook! ---

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn RtlCaptureStackBackTrace(frames_to_skip: u32, frames_to_capture: u32, back_trace: *mut *mut std::ffi::c_void, back_trace_hash: *mut u32) -> u16;
        }

        unsafe extern "C" {
            fn eu4h_test_access_violation() -> usize;
        }

        static CAPTURED_LEN: AtomicUsize = AtomicUsize::new(0);
        static CAPTURED_FRAMES: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

        mid_hook! {
            UNWIND_PROBE(ctx) -> Done = 0 => {
                let mut raw = [std::ptr::null_mut(); 16];
                let n = unsafe { RtlCaptureStackBackTrace(0, raw.len() as u32, raw.as_mut_ptr(), std::ptr::null_mut()) } as usize;
                CAPTURED_LEN.store(n, Ordering::Relaxed);
                for (i, ptr) in raw.iter().take(n).enumerate() {
                    CAPTURED_FRAMES[i].store(*ptr as usize, Ordering::Relaxed);
                }
                if ctx.r8 == 0xFA01 {
                    unsafe { eu4h_test_access_violation() };
                }
                Exit::Done
            }
        }

        #[inline(never)]
        fn dummy_game_site() -> usize {
            std::hint::black_box(0x42)
        }

        #[unsafe(naked)]
        unsafe extern "C" fn call_stub_for_unwind(_stub: usize, _resume_slot: *const AtomicUsize, _trigger: usize) -> usize {
            std::arch::naked_asm!("lea r10, [rip + 2f]", "mov [rdx], r10", "jmp rcx", "2:", "mov eax, 77", "ret",);
        }

        #[inline(never)]
        extern "C" fn framed_mid_unwind_caller(trigger: usize) -> usize {
            let resume_slot = UNWIND_PROBE.resume()[0].address;
            std::hint::black_box(unsafe { call_stub_for_unwind(UNWIND_PROBE.stub_addr(), resume_slot, trigger) })
        }

        #[test]
        fn pdata_unwinds_chain_and_seh_across_mid_hook() {
            let m = crate::memory::Memory { base: 0 };
            let fake_site = dummy_game_site as *const () as usize;

            // Installed mode: meta.jump_site != 0 -> unwind frame reports fake_site
            // AND continues cleanly to framed_mid_unwind_caller (proving RSP/RBP restore).
            UNWIND_PROBE.meta().jump_site.store(fake_site, Ordering::Release);
            CAPTURED_LEN.store(0, Ordering::Relaxed);
            assert_eq!(m.call(framed_mid_unwind_caller as *const () as usize, &[0]).unwrap(), 77);
            let n = CAPTURED_LEN.load(Ordering::Relaxed);
            let frames: Vec<usize> = (0..n).map(|i| CAPTURED_FRAMES[i].load(Ordering::Relaxed)).collect();
            let caller = framed_mid_unwind_caller as *const () as usize;
            assert!(frames.contains(&fake_site), "expected RtlCaptureStackBackTrace to unwind to fake_site ({fake_site:#x}), got {frames:#x?}");
            assert!(
                frames.iter().any(|&ip| ip > caller && ip < caller + 0x200),
                "expected full-chain unwind to reach framed_mid_unwind_caller [{caller:#x}, +0x200), got {frames:#x?}",
            );

            // Hardware SEH access violation inside mid_hook! must unwind cleanly into Memory::call.
            let err = m.call(framed_mid_unwind_caller as *const () as usize, &[0xFA01]).unwrap_err();
            assert!(err.contains("c0000005"), "expected access violation error, got: {err}");

            // Uninstalled mode: meta.jump_site == 0 -> falls back to ret_into_stub
            // (inside the stub range) rather than an uninitialized stack slot.
            UNWIND_PROBE.meta().jump_site.store(0, Ordering::Release);
            CAPTURED_LEN.store(0, Ordering::Relaxed);
            assert_eq!(m.call(framed_mid_unwind_caller as *const () as usize, &[0]).unwrap(), 77);
            let n = CAPTURED_LEN.load(Ordering::Relaxed);
            let frames: Vec<usize> = (0..n).map(|i| CAPTURED_FRAMES[i].load(Ordering::Relaxed)).collect();
            let stub_start = UNWIND_PROBE.stub_addr();
            assert!(
                frames.iter().any(|&ip| ip > stub_start && ip < stub_start + 0x100),
                "expected fallback unwind frame inside stub [{stub_start:#x}, +0x100), got {frames:#x?}",
            );
        }

        // --- Test 6: replace_hook! early return, stack/XMM passthrough, and SEH/caller unwind ---

        static REPLACE_UNWIND_LEN: AtomicUsize = AtomicUsize::new(0);
        static REPLACE_UNWIND_FRAMES: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

        extern "C" fn original_six_args(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize) -> usize {
            a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6
        }

        extern "C" fn original_float_args(a: f64, b: f64, c: f64, d: f64) -> f64 {
            a * 1.0 + b * 2.0 + c * 3.0 + d * 4.0
        }

        replace_hook! {
            SIX_ARG_REPLACE(ctx) => {
                let mut raw = [std::ptr::null_mut(); 16];
                let n = unsafe { RtlCaptureStackBackTrace(0, raw.len() as u32, raw.as_mut_ptr(), std::ptr::null_mut()) } as usize;
                REPLACE_UNWIND_LEN.store(n, Ordering::Relaxed);
                for (i, ptr) in raw.iter().take(n).enumerate() {
                    REPLACE_UNWIND_FRAMES[i].store(*ptr as usize, Ordering::Relaxed);
                }
                clobber_volatiles();
                if ctx.rcx == 0xFA01 {
                    unsafe { eu4h_test_access_violation() };
                }
                if ctx.rcx == 0 {
                    // Read stack arg 5 (`[entry_rsp + 0x28]`) and return early using `return`.
                    let arg5 = unsafe { *(ctx.stack_addr(0x28) as *const usize) };
                    ctx.rax = arg5 * 100;
                    return Replace::Return;
                }
                Replace::Original
            }
        }

        replace_hook! {
            FLOAT_REPLACE(ctx) => {
                let a = ctx.xmm_f64(0);
                clobber_volatiles();
                if a < 0.0 {
                    ctx.set_xmm_f64(0, -a * 10.0);
                    return Replace::Return;
                }
                Replace::Original
            }
        }

        #[inline(never)]
        extern "C" fn invoke_replace_hook(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize) -> usize {
            let entry: extern "C" fn(usize, usize, usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(SIX_ARG_REPLACE.stub_addr()) };
            std::hint::black_box(entry(a, b, c, d, e, f))
        }

        #[test]
        fn replace_hook_returns_early_or_tail_jumps_with_stack_xmm_args_and_seh_unwinds() {
            SIX_ARG_REPLACE.original_slot().store(original_six_args as *const () as usize, Ordering::Release);
            FLOAT_REPLACE.original_slot().store(original_float_args as *const () as usize, Ordering::Release);

            // Early return reads stack arg 5 and writes return value in rax.
            assert_eq!(invoke_replace_hook(0, 1, 2, 3, 7, 9), 700);
            let n = REPLACE_UNWIND_LEN.load(Ordering::Relaxed);
            let frames: Vec<usize> = (0..n).map(|i| REPLACE_UNWIND_FRAMES[i].load(Ordering::Relaxed)).collect();
            let caller = invoke_replace_hook as *const () as usize;
            assert!(
                frames.iter().any(|&ip| ip > caller && ip < caller + 0x200),
                "expected unwind to reach invoke_replace_hook [{caller:#x}, +0x200), got {frames:#x?}",
            );

            // Passthrough tail-jumps to original_six_args with all 6 args (including stack args 5 & 6) intact.
            assert_eq!(invoke_replace_hook(1, 2, 3, 4, 5, 6), 1 + 4 + 9 + 16 + 25 + 36);

            // Hardware SEH access violation inside replace_hook! unwinds cleanly through Memory::call.
            let m = crate::memory::Memory { base: 0 };
            let err = m.call(invoke_replace_hook as *const () as usize, &[0xFA01, 0, 0, 0, 0, 0]).unwrap_err();
            assert!(err.contains("c0000005"), "expected access violation error, got: {err}");

            // Floating-point xmm0..xmm3 passthrough & xmm0 early return (even after clobbering xmm0..xmm5).
            let float_entry: extern "C" fn(f64, f64, f64, f64) -> f64 = unsafe { std::mem::transmute(FLOAT_REPLACE.stub_addr()) };
            assert_eq!(float_entry(1.5, 2.0, 3.0, 4.0), 1.5 + 4.0 + 9.0 + 16.0);
            assert_eq!(float_entry(-2.5, 9.0, 9.0, 9.0), 25.0);
        }
    }
}
