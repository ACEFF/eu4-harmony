; The entry every observer's stub jumps to, the observer's slot pushed onto
; the stack above the return address (native.cpp). It spills the four argument
; registers into their home space, which the caller's stack arguments follow,
; and hands eu4h_observe the slot and that run of words, the return address
; before them. The game's code is compiled as a whole, and a caller may keep a
; value in a volatile register across a call of a function it knows leaves
; that register alone: the integer registers the original's caller could see
; are as they were when it returns, but for rax, its result. The unwind data
; counts the slot with the frame, so exceptions in the original pass through.
EXTERN eu4h_observe:PROC
EXTERN eu4h_resolve_stub:PROC
EXTERN eu4h_jump_stubs:QWORD

.data
ALIGN 16
stub_cache QWORD 1024 DUP(0)

.code
PUBLIC eu4h_clear_stub_cache
eu4h_clear_stub_cache PROC
    lea rcx, stub_cache
    xor edx, edx
clear_loop:
    mov qword ptr [rcx + rdx * 8], 0
    inc edx
    cmp edx, 1024
    jb clear_loop
    ret
eu4h_clear_stub_cache ENDP

; Slow-path helper for eu4h_call_rust: preserves target pointer in rax and
; argument registers (rdx, r8, r9, xmm0..xmm3; arg1 rcx is already saved in
; [eu4h_call_rust_rsp + 58h]) while resolving `ret_into_stub` in rcx and
; caching (rel32 << 32) | code32. Returns code32 in ecx (1-based index into
; eu4h_jump_stubs, or 0ffffffffh for a called stub).
eu4h_resolve_helper PROC FRAME
    sub rsp, 88h
    .allocstack 88h
    .endprolog
    mov [rsp + 20h], rax
    mov [rsp + 28h], rdx
    mov [rsp + 30h], r8
    mov [rsp + 38h], r9
    movdqa [rsp + 40h], xmm0
    movdqa [rsp + 50h], xmm1
    movdqa [rsp + 60h], xmm2
    movdqa [rsp + 70h], xmm3
    mov [rsp + 80h], rcx

    call eu4h_resolve_stub

    mov r10, [rsp + 80h]
    lea r11, stub_cache
    mov rdx, r10
    sub rdx, r11
    movsxd r8, edx
    cmp r8, rdx
    jne helper_skip_store
    mov r8d, edx
    shl r8, 32
    mov r9d, eax
    or r8, r9
    shr edx, 4
    and edx, 3ffh
    mov [r11 + rdx * 8], r8
helper_skip_store:
    mov ecx, eax
    mov rax, [rsp + 20h]
    mov rdx, [rsp + 28h]
    mov r8, [rsp + 30h]
    mov r9, [rsp + 38h]
    movdqa xmm0, [rsp + 40h]
    movdqa xmm1, [rsp + 50h]
    movdqa xmm2, [rsp + 60h]
    movdqa xmm3, [rsp + 70h]
    add rsp, 88h
    ret
eu4h_resolve_helper ENDP

; Trampoline called by `call_rust!`: rax is the Rust target, rbp holds the
; `call_rust!` frame pointer ([rbp] = game rbp, [rbp + 8] = entry rsp or
; caller return address), [rsp + 28h..48h] hold stack arguments 5..9.
; Records a machine frame so SEH and stack walkers unwind cleanly back to the
; jump site in the game (or the caller of a called stub).
PUBLIC eu4h_call_rust
eu4h_call_rust PROC FRAME
    sub rsp, 88h
    .pushframe
    .allocstack 60h
    .savereg rbp, 50h
    .endprolog

    mov [rsp + 58h], rcx
    mov r10, [rbp]
    mov [rsp + 50h], r10
    xor r10d, r10d
    mov [rsp + 68h], r10
    mov [rsp + 70h], r10
    mov [rsp + 80h], r10
    mov r10, [rbp + 8]
    mov [rsp + 60h], r10
    lea r11, [rbp + 10h]
    mov [rsp + 78h], r11

    mov r10, [rsp + 88h]
    lea r11, stub_cache
    sub r10, r11
    movsxd rcx, r10d
    cmp rcx, r10
    jne resolve_slow
    mov ecx, r10d
    shr r10d, 4
    and r10d, 3ffh
    mov r10, [r11 + r10 * 8]
    mov r11, r10
    shr r11, 32
    cmp r11d, ecx
    jne resolve_slow
    mov ecx, r10d
    test ecx, ecx
    jz resolve_slow

have_code:
    cmp ecx, 0ffffffffh
    je run_target
    mov ecx, ecx
    shl rcx, 4
    lea r10, eu4h_jump_stubs
    mov r10, [r10 + rcx]
    mov [rsp + 60h], r10
    lea r11, [rbp + 8]
    mov [rsp + 78h], r11

run_target:
    mov r10, [rsp + 0b0h]
    mov [rsp + 20h], r10
    mov r10, [rsp + 0b8h]
    mov [rsp + 28h], r10
    mov r10, [rsp + 0c0h]
    mov [rsp + 30h], r10
    mov r10, [rsp + 0c8h]
    mov [rsp + 38h], r10
    mov r10, [rsp + 0d0h]
    mov [rsp + 40h], r10
    mov rcx, [rsp + 58h]
    call rax
    ; Prevent Windows RtlVirtualUnwind and the sampler from treating the return
    ; site as inside the epilog (which would bypass UWOP_PUSH_MACHFRAME).
    nop
    add rsp, 88h
    ret

resolve_slow:
    mov rcx, [rsp + 88h]
    call eu4h_resolve_helper
    jmp have_code
eu4h_call_rust ENDP

; Trampoline called by `call_rust!(called, ...)` from a `Point::replace` naked
; stub. Always unwinds to the stub's own caller (`[rbp + 8]` / `rbp + 10h`)
; without consulting `eu4h_jump_stubs`, so code layout near a `Point::jump`
; stub can never misclassify a replaced function as a jump point.
PUBLIC eu4h_call_rust_called
eu4h_call_rust_called PROC FRAME
    sub rsp, 88h
    .pushframe
    .allocstack 60h
    .savereg rbp, 50h
    .endprolog

    mov [rsp + 58h], rcx
    mov r10, [rbp]
    mov [rsp + 50h], r10
    xor r10d, r10d
    mov [rsp + 68h], r10
    mov [rsp + 70h], r10
    mov [rsp + 80h], r10
    mov r10, [rbp + 8]
    mov [rsp + 60h], r10
    lea r11, [rbp + 10h]
    mov [rsp + 78h], r11

    mov r10, [rsp + 0b0h]
    mov [rsp + 20h], r10
    mov r10, [rsp + 0b8h]
    mov [rsp + 28h], r10
    mov r10, [rsp + 0c0h]
    mov [rsp + 30h], r10
    mov r10, [rsp + 0c8h]
    mov [rsp + 38h], r10
    mov r10, [rsp + 0d0h]
    mov [rsp + 40h], r10
    mov rcx, [rsp + 58h]
    call rax
    nop
    add rsp, 88h
    ret
eu4h_call_rust_called ENDP

; Shared trampoline called by `mid_hook!` naked stubs.
;
; Entry contract (established by the generated stub):
;   - `[rbp + 08h]` = entry `game_rsp`
;   - `[rbp + 00h]` = entry `game_rbp`
;   - `[rbp - 08h]` = entry `game_rflags`
;   - `[rbp - 10h]` = entry `game_rax`
;   - `rax`         = `&MidHookMeta { handler (+0x00), jump_site (+0x08) }`
;   - `rsp % 16 == 8` (`[rsp]` = `ret_into_stub` pushed by `call`)
;
; Stack layout after `sub rsp, 1f8h` (`rsp % 16 == 0`):
;   - `[rsp + 000h .. 020h]`  32B shadow space for the Rust handler call
;   - `[rsp + 020h .. 1b0h]` 400B `MidContext` (16-byte aligned; xmm0..xmm15 at +0b0h)
;   - `[rsp + 1b0h .. 1c0h]`  16B padding
;   - `[rsp + 1c0h .. 1c8h]`   8B `.savereg rbp, 1c0h` (`game_rbp`)
;   - `[rsp + 1c8h .. 1d0h]`   8B padding
;   - `[rsp + 1d0h .. 1f8h]`  40B `.pushframe` machine frame (`RIP, CS, EFLAGS, RSP, SS`)
;   - `[rsp + 1f8h]`           8B `ret_into_stub`
;
; Returns `exit_idx` in `eax` through a standard Win64 epilog (`add rsp, 1f8h; ret`)
; with `ctx.rax`, `ctx.rflags`, and `ctx.rbp` written back to `[rbp - 10h]`,
; `[rbp - 08h]`, and `[rbp]`, and all other GPRs plus `xmm0..xmm15` restored.
PUBLIC eu4h_mid_hook_dispatch
eu4h_mid_hook_dispatch PROC FRAME
    sub rsp, 1f8h
    .pushframe
    .allocstack 1d0h
    .savereg rbp, 1c0h
    .endprolog

    ; 1. Spill r10/r11 first, then populate `.savereg rbp`, `.pushframe`, and
    ;    `_pad` immediately to minimize the uninitialized unwind window.
    mov [rsp + 20h + 50h], r10
    mov [rsp + 20h + 58h], r11
    mov r10, [rbp]
    mov [rsp + 1c0h], r10           ; .savereg rbp slot
    mov [rsp + 20h + 30h], r10      ; ctx.rbp
    mov r10, [rax + 08h]            ; meta.jump_site
    test r10, r10
    jnz mid_have_jump_site
    mov r10, [rsp + 1f8h]           ; unit-test fallback: ret_into_stub
mid_have_jump_site:
    mov [rsp + 1d0h], r10           ; machine frame RIP
    xor r10d, r10d
    mov [rsp + 1d8h], r10           ; machine frame CS = 0
    mov [rsp + 1f0h], r10           ; machine frame SS = 0
    mov [rsp + 20h + 88h], r10      ; ctx._pad = 0 (avoid uninit Copy UB)
    mov r10, [rbp - 08h]
    mov [rsp + 1e0h], r10           ; machine frame EFLAGS
    mov [rsp + 20h + 80h], r10      ; ctx.rflags
    lea r11, [rbp + 08h]
    mov [rsp + 1e8h], r11           ; machine frame RSP = game_rsp
    mov [rsp + 20h + 38h], r11      ; ctx.rsp

    ; 2. Save remaining live registers into `MidContext` at `[rsp + 20h]`.
    mov r10, [rbp - 10h]
    mov [rsp + 20h + 00h], r10      ; ctx.rax
    mov [rsp + 20h + 08h], rbx
    mov [rsp + 20h + 10h], rcx
    mov [rsp + 20h + 18h], rdx
    mov [rsp + 20h + 20h], rsi
    mov [rsp + 20h + 28h], rdi
    mov [rsp + 20h + 40h], r8
    mov [rsp + 20h + 48h], r9
    mov [rsp + 20h + 60h], r12
    mov [rsp + 20h + 68h], r13
    mov [rsp + 20h + 70h], r14
    mov [rsp + 20h + 78h], r15
    movdqa xmmword ptr [rsp + 20h + 90h], xmm0
    movdqa xmmword ptr [rsp + 20h + 0a0h], xmm1
    movdqa xmmword ptr [rsp + 20h + 0b0h], xmm2
    movdqa xmmword ptr [rsp + 20h + 0c0h], xmm3
    movdqa xmmword ptr [rsp + 20h + 0d0h], xmm4
    movdqa xmmword ptr [rsp + 20h + 0e0h], xmm5
    movdqa xmmword ptr [rsp + 20h + 0f0h], xmm6
    movdqa xmmword ptr [rsp + 20h + 100h], xmm7
    movdqa xmmword ptr [rsp + 20h + 110h], xmm8
    movdqa xmmword ptr [rsp + 20h + 120h], xmm9
    movdqa xmmword ptr [rsp + 20h + 130h], xmm10
    movdqa xmmword ptr [rsp + 20h + 140h], xmm11
    movdqa xmmword ptr [rsp + 20h + 150h], xmm12
    movdqa xmmword ptr [rsp + 20h + 160h], xmm13
    movdqa xmmword ptr [rsp + 20h + 170h], xmm14
    movdqa xmmword ptr [rsp + 20h + 180h], xmm15

    ; 3. Invoke Rust `handler(&mut MidContext) -> u32` (returned in `eax`).
    mov r10, [rax + 00h]
    lea rcx, [rsp + 20h]
    call r10
    ; Prevent Windows RtlVirtualUnwind and the sampler from treating the return
    ; site as inside the epilog (which would bypass UWOP_PUSH_MACHFRAME).
    nop

    ; 4. Write back `MidContext` while keeping `eax` (`exit_idx`) and `rbp` intact.
    mov r10, [rsp + 20h + 00h]
    mov [rbp - 10h], r10
    mov r10, [rsp + 20h + 80h]
    mov [rbp - 08h], r10
    mov r10, [rsp + 20h + 30h]
    mov [rbp], r10

    mov rbx, [rsp + 20h + 08h]
    mov rcx, [rsp + 20h + 10h]
    mov rdx, [rsp + 20h + 18h]
    mov rsi, [rsp + 20h + 20h]
    mov rdi, [rsp + 20h + 28h]
    mov r8,  [rsp + 20h + 40h]
    mov r9,  [rsp + 20h + 48h]
    mov r10, [rsp + 20h + 50h]
    mov r11, [rsp + 20h + 58h]
    mov r12, [rsp + 20h + 60h]
    mov r13, [rsp + 20h + 68h]
    mov r14, [rsp + 20h + 70h]
    mov r15, [rsp + 20h + 78h]
    movdqa xmm0, xmmword ptr [rsp + 20h + 90h]
    movdqa xmm1, xmmword ptr [rsp + 20h + 0a0h]
    movdqa xmm2, xmmword ptr [rsp + 20h + 0b0h]
    movdqa xmm3, xmmword ptr [rsp + 20h + 0c0h]
    movdqa xmm4, xmmword ptr [rsp + 20h + 0d0h]
    movdqa xmm5, xmmword ptr [rsp + 20h + 0e0h]
    movdqa xmm6, xmmword ptr [rsp + 20h + 0f0h]
    movdqa xmm7, xmmword ptr [rsp + 20h + 100h]
    movdqa xmm8, xmmword ptr [rsp + 20h + 110h]
    movdqa xmm9, xmmword ptr [rsp + 20h + 120h]
    movdqa xmm10, xmmword ptr [rsp + 20h + 130h]
    movdqa xmm11, xmmword ptr [rsp + 20h + 140h]
    movdqa xmm12, xmmword ptr [rsp + 20h + 150h]
    movdqa xmm13, xmmword ptr [rsp + 20h + 160h]
    movdqa xmm14, xmmword ptr [rsp + 20h + 170h]
    movdqa xmm15, xmmword ptr [rsp + 20h + 180h]

    ; 5. Standard Win64 epilog: return to the stub with `eax = exit_idx`.
    add rsp, 1f8h
    ret
eu4h_mid_hook_dispatch ENDP

; Shared trampoline called by `replace_hook!` naked stubs on `Point::replace`
; sites. Identical register/stack layout to `eu4h_mid_hook_dispatch`, except
; that the stub was entered via `call` (so `[rbp + 08h]` is the caller's return
; address and `rbp + 10h` is the caller's stack pointer) and `rax` holds the
; Rust handler pointer directly.
PUBLIC eu4h_replace_hook_dispatch
eu4h_replace_hook_dispatch PROC FRAME
    sub rsp, 1f8h
    .pushframe
    .allocstack 1d0h
    .savereg rbp, 1c0h
    .endprolog

    ; 1. Spill r10/r11 first, then populate `.savereg rbp`, `.pushframe`, and
    ;    `_pad` immediately to minimize the uninitialized unwind window.
    mov [rsp + 20h + 50h], r10
    mov [rsp + 20h + 58h], r11
    mov r10, [rbp]
    mov [rsp + 1c0h], r10           ; .savereg rbp slot
    mov [rsp + 20h + 30h], r10      ; ctx.rbp
    mov r10, [rbp + 08h]            ; caller return address
    mov [rsp + 1d0h], r10           ; machine frame RIP
    xor r10d, r10d
    mov [rsp + 1d8h], r10           ; machine frame CS = 0
    mov [rsp + 1f0h], r10           ; machine frame SS = 0
    mov [rsp + 20h + 88h], r10      ; ctx._pad = 0 (avoid uninit Copy UB)
    mov r10, [rbp - 08h]
    mov [rsp + 1e0h], r10           ; machine frame EFLAGS
    mov [rsp + 20h + 80h], r10      ; ctx.rflags
    lea r11, [rbp + 10h]
    mov [rsp + 1e8h], r11           ; machine frame RSP = caller_rsp
    lea r11, [rbp + 08h]
    mov [rsp + 20h + 38h], r11      ; ctx.rsp = entry_rsp (at caller ret addr)

    ; 2. Save remaining live registers into `MidContext` at `[rsp + 20h]`.
    mov r10, [rbp - 10h]
    mov [rsp + 20h + 00h], r10      ; ctx.rax
    mov [rsp + 20h + 08h], rbx
    mov [rsp + 20h + 10h], rcx
    mov [rsp + 20h + 18h], rdx
    mov [rsp + 20h + 20h], rsi
    mov [rsp + 20h + 28h], rdi
    mov [rsp + 20h + 40h], r8
    mov [rsp + 20h + 48h], r9
    mov [rsp + 20h + 60h], r12
    mov [rsp + 20h + 68h], r13
    mov [rsp + 20h + 70h], r14
    mov [rsp + 20h + 78h], r15
    movdqa xmmword ptr [rsp + 20h + 90h], xmm0
    movdqa xmmword ptr [rsp + 20h + 0a0h], xmm1
    movdqa xmmword ptr [rsp + 20h + 0b0h], xmm2
    movdqa xmmword ptr [rsp + 20h + 0c0h], xmm3
    movdqa xmmword ptr [rsp + 20h + 0d0h], xmm4
    movdqa xmmword ptr [rsp + 20h + 0e0h], xmm5
    movdqa xmmword ptr [rsp + 20h + 0f0h], xmm6
    movdqa xmmword ptr [rsp + 20h + 100h], xmm7
    movdqa xmmword ptr [rsp + 20h + 110h], xmm8
    movdqa xmmword ptr [rsp + 20h + 120h], xmm9
    movdqa xmmword ptr [rsp + 20h + 130h], xmm10
    movdqa xmmword ptr [rsp + 20h + 140h], xmm11
    movdqa xmmword ptr [rsp + 20h + 150h], xmm12
    movdqa xmmword ptr [rsp + 20h + 160h], xmm13
    movdqa xmmword ptr [rsp + 20h + 170h], xmm14
    movdqa xmmword ptr [rsp + 20h + 180h], xmm15

    ; 3. Invoke Rust `handler(&mut MidContext) -> u32` (0 = Return, 1 = Original).
    lea rcx, [rsp + 20h]
    call rax
    ; Prevent Windows RtlVirtualUnwind and the sampler from treating the return
    ; site as inside the epilog (which would bypass UWOP_PUSH_MACHFRAME).
    nop

    ; 4. Write back `MidContext` while keeping `eax` (`Replace`) and `rbp` intact.
    mov r10, [rsp + 20h + 00h]
    mov [rbp - 10h], r10
    mov r10, [rsp + 20h + 80h]
    mov [rbp - 08h], r10
    mov r10, [rsp + 20h + 30h]
    mov [rbp], r10

    mov rbx, [rsp + 20h + 08h]
    mov rcx, [rsp + 20h + 10h]
    mov rdx, [rsp + 20h + 18h]
    mov rsi, [rsp + 20h + 20h]
    mov rdi, [rsp + 20h + 28h]
    mov r8,  [rsp + 20h + 40h]
    mov r9,  [rsp + 20h + 48h]
    mov r10, [rsp + 20h + 50h]
    mov r11, [rsp + 20h + 58h]
    mov r12, [rsp + 20h + 60h]
    mov r13, [rsp + 20h + 68h]
    mov r14, [rsp + 20h + 70h]
    mov r15, [rsp + 20h + 78h]
    movdqa xmm0, xmmword ptr [rsp + 20h + 90h]
    movdqa xmm1, xmmword ptr [rsp + 20h + 0a0h]
    movdqa xmm2, xmmword ptr [rsp + 20h + 0b0h]
    movdqa xmm3, xmmword ptr [rsp + 20h + 0c0h]
    movdqa xmm4, xmmword ptr [rsp + 20h + 0d0h]
    movdqa xmm5, xmmword ptr [rsp + 20h + 0e0h]
    movdqa xmm6, xmmword ptr [rsp + 20h + 0f0h]
    movdqa xmm7, xmmword ptr [rsp + 20h + 100h]
    movdqa xmm8, xmmword ptr [rsp + 20h + 110h]
    movdqa xmm9, xmmword ptr [rsp + 20h + 120h]
    movdqa xmm10, xmmword ptr [rsp + 20h + 130h]
    movdqa xmm11, xmmword ptr [rsp + 20h + 140h]
    movdqa xmm12, xmmword ptr [rsp + 20h + 150h]
    movdqa xmm13, xmmword ptr [rsp + 20h + 160h]
    movdqa xmm14, xmmword ptr [rsp + 20h + 170h]
    movdqa xmm15, xmmword ptr [rsp + 20h + 180h]

    ; 5. Standard Win64 epilog: return to the stub with `eax = Replace`.
    add rsp, 1f8h
    ret
eu4h_replace_hook_dispatch ENDP

; Calls an observed original function (`rcx`) with up to 12 integer/stack words
; (`rdx`) and preserved floating-point argument registers `xmm0..xmm3` (`r8`,
; 16-byte aligned), writing any `xmm0` return value back to `[r8]`.
PUBLIC eu4h_invoke_original
eu4h_invoke_original PROC FRAME
    sub rsp, 68h
    .allocstack 68h
    .endprolog

    mov [rsp + 60h], r8
    mov rax, rcx
    mov r10, rdx

    mov r11, [r10 + 20h]
    mov [rsp + 20h], r11
    mov r11, [r10 + 28h]
    mov [rsp + 28h], r11
    mov r11, [r10 + 30h]
    mov [rsp + 30h], r11
    mov r11, [r10 + 38h]
    mov [rsp + 38h], r11
    mov r11, [r10 + 40h]
    mov [rsp + 40h], r11
    mov r11, [r10 + 48h]
    mov [rsp + 48h], r11
    mov r11, [r10 + 50h]
    mov [rsp + 50h], r11
    mov r11, [r10 + 58h]
    mov [rsp + 58h], r11

    movdqa xmm0, xmmword ptr [r8 + 00h]
    movdqa xmm1, xmmword ptr [r8 + 10h]
    movdqa xmm2, xmmword ptr [r8 + 20h]
    movdqa xmm3, xmmword ptr [r8 + 30h]

    mov rcx, [r10 + 00h]
    mov rdx, [r10 + 08h]
    mov r8,  [r10 + 10h]
    mov r9,  [r10 + 18h]

    call rax

    mov r10, [rsp + 60h]
    movdqa xmmword ptr [r10 + 00h], xmm0
    add rsp, 68h
    ret
eu4h_invoke_original ENDP

eu4h_observer_entry PROC FRAME
    sub rsp, 70h
    .allocstack 78h
    .endprolog
    mov [rsp + 80h], rcx
    mov [rsp + 88h], rdx
    mov [rsp + 90h], r8
    mov [rsp + 98h], r9
    mov [rsp + 20h], r10
    mov [rsp + 28h], r11
    movdqa xmmword ptr [rsp + 30h], xmm0
    movdqa xmmword ptr [rsp + 40h], xmm1
    movdqa xmmword ptr [rsp + 50h], xmm2
    movdqa xmmword ptr [rsp + 60h], xmm3
    mov rcx, [rsp + 70h]
    lea rdx, [rsp + 78h]
    lea r8,  [rsp + 30h]
    call eu4h_observe
    movdqa xmm0, xmmword ptr [rsp + 30h]
    movdqa xmm1, xmmword ptr [rsp + 40h]
    movdqa xmm2, xmmword ptr [rsp + 50h]
    movdqa xmm3, xmmword ptr [rsp + 60h]
    mov rcx, [rsp + 80h]
    mov rdx, [rsp + 88h]
    mov r8,  [rsp + 90h]
    mov r9,  [rsp + 98h]
    mov r10, [rsp + 20h]
    mov r11, [rsp + 28h]
    add rsp, 78h
    ret
eu4h_observer_entry ENDP
END
