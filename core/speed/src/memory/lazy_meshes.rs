//! Lazily load `CPdxMeshType` 3D mesh assets (`0x1589060`) on first use instead
//! of parsing all ~2,000 `.mesh` files and creating all ~231 MiB of Direct3D 9
//! vertex/index buffers eagerly at startup (`0x14dc390`).
//!
//! In vanilla, `CGraphics::LoadMeshTypes` (`0x14dc390`, called once from
//! `0x14dc5d0` during the startup gfx stage) iterates every entry in
//! `[CGraphics + 0x558]` and calls `vtable + 0x40(entry, graphics)`. For
//! `CPdxMeshType` (`vtable 0x1d975d8`, type tag `0x180` at `+0x08`), that slot
//! is `0x1589060`, which reads the `.mesh` binary through PhysFS, creates the
//! D3D9 `D3DPOOL_MANAGED` main/skinning vertex buffers and 16-bit index buffer,
//! registers texture slots in `CTextureHandler` (with `load_textures` defaulting
//! to `0`), builds the skeleton/locators/collision geometry, and looks up
//! `DebugNormal` shaders.
//!
//! Across base + 123 DLCs, ~1,989 valid mesh types (~231 MiB of VB/IB payloads
//! plus CPU skeletons and sub-mesh structs) are loaded eagerly even though a
//! typical session only instantiates 15–40% of them (EU4 already culls entity
//! instantiation by camera frustum, zoom threshold, Terra Incognita, and Fog of
//! War in `0x10a7a90` -> `0x1321880` -> `0x1326fd0`).
//!
//! Deferral and trigger points (every access path into `CPdxMeshType` audited):
//! - **Startup deferral (`0x14dc3fd` in `0x14dc390`)**: skips calling
//!   `vtable + 0x40` for unloaded `CPdxMeshType` entries (recording
//!   `(mesh_type, graphics)` in a thread-safe registry) while still loading all
//!   non-mesh entries (such as `CPdxParticleType`, tag `0x181`) eagerly.
//! - **Background texture-scan barrier (`0x14dc390` exit -> `0x15d1950`)**:
//!   in vanilla, the first mesh loaded in `0x14dc390` calls `0x15d1950` to join
//!   the background `gfx/models` texture-scan task (`DAT_0x2368290`). Calling
//!   `0x15d1950` on `0x14dc390` exit preserves vanilla's exact barrier before
//!   `0x208620` databases begin.
//! - **Primary instantiation trigger (`0x153e260`, `CPdxMesh::CPdxMesh`)**:
//!   its sole caller is `CPdxMeshType::CreateInstance` (`0x158bf50`, which is
//!   guarded in `render::drawing::crossings::CROSSINGS_AT` so the simulation
//!   thread always acquires the presentation lock before entering `0x153e260`).
//!   Covers every `CPdxEntity` (`0x14fa340` and `pdx_entity.cpp` callers) and
//!   every direct mesh creation (`0x688fb0`, `0x10afa70`, `0x1321880`,
//!   `0x1326fd0`, `0x132b650`, `0x14486ea`).
//! - **Direct tree-layer lookup (`0x12e86df` in `0x12e8550`)**: `pdxmap_treelayer`
//!   stores raw `CPdxMeshType*` handles and reads `+0x48` / `+0x120` directly
//!   during drawing without calling `CreateInstance`.
//! - **Mod entity overrides (`0x153dd00` and `0x14f90ba` in `0x14f8630`)**:
//!   entities declaring `meshsettings` overrides call `0x153dd00` to copy
//!   sub-mesh materials from `+0x48`, and locators declaring a `parent` joint
//!   call `0x169e0d0` with the skeleton at `+0x40`. Neither fires in vanilla +
//!   DLCs, but both trigger on-demand loading seamlessly for mods that use them.
//! - **Reload & teardown (`0x1588b40` and `0x1588990`)**: removes the mesh type
//!   from the pending registry (waiting if another thread is mid-load) before
//!   `CPdxMeshType::Reload` reloads it directly or `~CPdxMeshType` destroys it.
//!
//! Thread safety and lock ordering: `render::drawing::crossings` observes
//! `0x158bf50` (`CPdxMeshType::CreateInstance`) upfront in `CROSSINGS_AT`,
//! seeds `*TEXTURE_MANAGER_LOCK`, `*SHADER_CACHE_LOCK`, and `*PHYSFS_LOCK` in
//! `LOCK_ORDER`, and wraps the 73 non-null D3D9 backend table slots (including
//! VB/IB creation `[0x1fd11a8]`/`[0x1fd1178]`) for `SIM_THREAD`. As a result,
//! whenever the simulation thread creates a mesh instance it already holds the
//! presentation lock before entering `0x153e260` / `ensure_loaded`. Inside
//! `DeferredRegistry`, `0x1589060` runs outside `entries` (so `entries` and
//! `load_lock` are never held simultaneously) and is serialized by `load_lock`
//! across distinct meshes so PhysFS and D3D9 backend calls inside `0x1589060`
//! never overlap across threads; a per-entry `Loading` state + `Condvar`
//! ensures a mesh type is loaded at most once.
//!
//! Known edge-case limit: `.asset` entity animation registration (`0x14efec0`)
//! reads animation durations from `[CPdxMeshType + 0xc0]` before `0x1589060`
//! runs skeleton-compatibility pruning (`0x158bb20`). Valid vanilla/DLC/mod
//! meshes are unaffected, and `0x14efec0` copies only value fields (no pointer
//! into `+0xc0`), so a mod with a malformed skeleton-incompatible animation
//! simply sees it pruned on first `CreateInstance` rather than at entity parse.
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};

/// `CPdxMeshType` vtable RVA and runtime type tag stored at `+0x08`.
const CPDX_MESH_TYPE_VTABLE: usize = 0x1d975d8;
const CPDX_MESH_TYPE_KIND: u32 = 0x180;
const MESH_TYPE_KIND_OFFSET: usize = 0x08;
const MESH_TYPE_SKELETON_OFFSET: usize = 0x40;
const MESH_TYPE_LODS_BEGIN_OFFSET: usize = 0x48;
const MESH_TYPE_LODS_END_OFFSET: usize = 0x50;
const VTABLE_LOAD_SLOT: usize = 0x40;

/// `CGraphics::LoadMeshTypes` (`0x14dc390`): walks `[CGraphics + 0x558]` at startup.
const LOAD_MESH_TYPES: usize = 0x14dc390;
/// Inside `CGraphics::LoadMeshTypes`: `mov rcx, [rsi]; mov rdx, rdi; mov rax, [rcx]; call [rax+0x40]`.
const LOAD_MESH_TYPES_CALL: usize = 0x14dc3fd;
const LOAD_MESH_TYPES_AFTER: usize = 0x14dc409;

/// `CPdxMeshType::Load(CPdxMeshType*, CGraphics*)` (`vtable + 0x40`).
const MESH_TYPE_LOAD: usize = 0x1589060;
/// Joins the background mesh-texture scan task (`DAT_0x2368290`).
const JOIN_TEX_SCAN_TASK: usize = 0x15d1950;
/// `CPdxMesh::CPdxMesh(CPdxMesh* this, CPdxMeshType* mesh_type)`: sole caller
/// is `CPdxMeshType::CreateInstance` (`0x158bf50`, which is observed in
/// `render::drawing::crossings::CROSSINGS_AT`).
const CPDX_MESH_CTOR: usize = 0x153e260;
/// `CPdxMeshType::Reload(CPdxMeshType*)` (console `reload_mesh` / `reload_all_meshes`).
const MESH_TYPE_RELOAD: usize = 0x1588b40;
/// `CPdxMeshType::~CPdxMeshType(CPdxMeshType*)`.
const MESH_TYPE_DTOR: usize = 0x1588990;
/// Copies sub-mesh default materials from `CPdxMeshType + 0x48` (used by `CPdxMesh::ctor`
/// and by `.asset` entity `meshsettings` overrides in `0x14f8630` / `0x14f9320`).
const INIT_MESH_PART_MATERIALS: usize = 0x153dd00;

/// Inside `pdxmap_treelayer` (`0x12e8550`): right after `call 0x14db870` returns a
/// tree `CPdxMeshType*` in `rax`, before storing it into `[r15 + rcx*8 + 0x50]`.
const TREE_MESH_LOOKUP: usize = 0x12e86df;
const TREE_MESH_LOOKUP_AFTER: usize = 0x12e86e8;
const TREE_ENTRY_TYPE_OFFSET: usize = 0x0a;
const TREE_LAYER_MESHES_OFFSET: usize = 0x50;

/// Inside `0x14f8630` (`.asset` entity registration): loads `[rcx + 0x40]` (`CSkeleton*`)
/// before calling `0x169e0d0` for a locator with a non-empty `parent` joint name.
const ENTITY_LOCATOR_JOINT: usize = 0x14f90ba;
const ENTITY_LOCATOR_JOINT_AFTER: usize = 0x14f90c2;

/// Inside `0x14d79f0` (`CPdxMeshType` factory): assigns vtable `0x1d975d8` and
/// zeroes skeleton (`+0x40`) and LOD vector pointers (`+0x48`, `+0x50`).
const MESH_TYPE_FACTORY_INIT: usize = 0x14d7fde;
/// Inside `0x14f8630` (`CEntityType` registration): `cmp dword ptr [rax+8], 0x180`.
const ENTITY_MESH_KIND_CHECK: usize = 0x14f8a11;

type MeshTypeLoadFn = unsafe extern "C" fn(usize, usize);
type JoinTexScanFn = unsafe extern "C" fn();

static MESH_TYPE_LOAD_FN: Function<MeshTypeLoadFn> = Function::new();
static JOIN_TEX_SCAN_FN: Function<JoinTexScanFn> = Function::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("lazy-meshes", "memory", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::keep(
            MESH_TYPE_FACTORY_INIT,
            "48 8d 0d f3 f5 8b 00 48 89 08 4c 89 60 40 4c 89 60 48 4c 89 60 50",
            "CPdxMeshType factory assigns vtable and zeroes skeleton and LOD pointers",
        )
        .uses(&[CPDX_MESH_TYPE_VTABLE, MESH_TYPE_SKELETON_OFFSET, MESH_TYPE_LODS_BEGIN_OFFSET, MESH_TYPE_LODS_END_OFFSET]),
        Point::keep(ENTITY_MESH_KIND_CHECK, "81 78 08 80 01 00 00", "CEntityType registration checks CPdxMeshType kind tag")
            .uses(&[MESH_TYPE_KIND_OFFSET, CPDX_MESH_TYPE_KIND as usize]),
        Point::keep(MESH_TYPE_LOAD, "48 89 54 24 10 48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56", "CPdxMeshType::Load parses .mesh and creates D3D9 buffers")
            .recorded(MESH_TYPE_LOAD_FN.slot()),
        Point::keep(JOIN_TEX_SCAN_TASK, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48 89 7c 24 20", "joins background mesh texture scan task")
            .recorded(JOIN_TEX_SCAN_FN.slot()),
        Point::observe(
            LOAD_MESH_TYPES,
            "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c 89 74 24 20",
            "CGraphics::LoadMeshTypes joins texture scan task on exit",
            1,
            None,
            Some(after_load_mesh_types),
        ),
        Point::mid_hook(
            LOAD_MESH_TYPES_CALL,
            "48 8b 0e 48 8b d7 48 8b 01 ff 50 40",
            "CGraphics::LoadMeshTypes defers CPdxMeshType loading",
            &LOAD_MESH_TYPES_HOOK,
        )
        .uses(&[VTABLE_LOAD_SLOT]),
        Point::keep(LOAD_MESH_TYPES_AFTER, "48 8b 46 08 48 8b f0 48 85 c0 75 db", "CGraphics::LoadMeshTypes advances bucket list"),
        Point::replace_hook(
            CPDX_MESH_CTOR,
            "48 89 5c 24 10 48 89 74 24 18 48 89 4c 24 08 55 57 41 56",
            "CPdxMesh constructor loads deferred CPdxMeshType on demand",
            &CREATE_INSTANCE_HOOK,
        ),
        Point::mid_hook(TREE_MESH_LOOKUP, "0f b6 4e 0a 49 89 44 cf 50", "tree layer loads looked-up tree mesh type on demand", &TREE_MESH_LOOKUP_HOOK)
            .uses(&[TREE_ENTRY_TYPE_OFFSET, TREE_LAYER_MESHES_OFFSET]),
        Point::keep(TREE_MESH_LOOKUP_AFTER, "83 e7 fe", "tree layer continues after storing tree mesh type"),
        Point::replace_hook(
            INIT_MESH_PART_MATERIALS,
            "41 54 41 55 48 83 ec 38 4c 8b e9 4c 8b e2 48 8b ca",
            "sub-mesh material copy loads deferred mesh on demand",
            &INIT_MESH_PART_MATERIALS_HOOK,
        ),
        Point::mid_hook(
            ENTITY_LOCATOR_JOINT,
            "4a 8d 14 20 48 8b 49 40",
            "entity locator parent joint lookup loads deferred mesh on demand",
            &ENTITY_LOCATOR_JOINT_HOOK,
        )
        .uses(&[MESH_TYPE_SKELETON_OFFSET]),
        Point::keep(ENTITY_LOCATOR_JOINT_AFTER, "e8 09 50 1a 00 89 43 60 83 f8 ff", "entity locator parent joint lookup calls 0x169e0d0"),
        Point::observe(
            MESH_TYPE_RELOAD,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48 89 7c 24 20",
            "CPdxMeshType::Reload clears pending lazy-load entry",
            1,
            Some(before_mesh_type_reload),
            None,
        ),
        Point::observe(
            MESH_TYPE_DTOR,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48 89 7c 24 20",
            "CPdxMeshType destructor clears pending lazy-load entry",
            1,
            Some(before_mesh_type_dtor),
            None,
        ),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryState {
    Pending(usize),
    Loading,
}

/// Thread-safe registry of deferred `CPdxMeshType*` instances.
///
/// Entries live in the map only while `Pending(graphics)` or `Loading`; once
/// `0x1589060` finishes (or the mesh is reloaded/destroyed), the entry is
/// removed. An atomic count mirrors `entries.len()` so the hot path after all
/// meshes are loaded (or for already-loaded meshes when empty) avoids locking.
struct DeferredRegistry {
    entries: Mutex<HashMap<usize, EntryState>>,
    loaded_cv: Condvar,
    /// Serializes `0x1589060` executions across distinct meshes so PhysFS and
    /// D3D9 backend calls never overlap across threads. Never held at the same
    /// time as `entries`.
    load_lock: Mutex<()>,
    active_count: AtomicUsize,
    deferred_total: AtomicUsize,
    loaded_total: AtomicUsize,
}

impl DeferredRegistry {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            loaded_cv: Condvar::new(),
            load_lock: Mutex::new(()),
            active_count: AtomicUsize::new(0),
            deferred_total: AtomicUsize::new(0),
            loaded_total: AtomicUsize::new(0),
        }
    }

    fn register_pending(&self, mesh_type: usize, graphics: usize) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let std::collections::hash_map::Entry::Vacant(slot) = map.entry(mesh_type) {
            slot.insert(EntryState::Pending(graphics));
            self.active_count.store(map.len(), Ordering::Release);
            self.deferred_total.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Ensures `mesh_type` is loaded before returning, invoking `loader(mesh_type, graphics)`
    /// outside the mutex if this call claims a `Pending` entry. If another thread is
    /// already loading the same `mesh_type`, waits on `loaded_cv` until it finishes.
    fn ensure_loaded_with<F: FnOnce(usize, usize)>(&self, mesh_type: usize, loader: F) -> bool {
        if mesh_type == 0 || self.active_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let graphics = {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match map.get(&mesh_type).copied() {
                    None => return false,
                    Some(EntryState::Pending(g)) => {
                        map.insert(mesh_type, EntryState::Loading);
                        break g;
                    }
                    Some(EntryState::Loading) => {
                        map = self.loaded_cv.wait(map).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        };

        struct FinishGuard<'a> {
            registry: &'a DeferredRegistry,
            mesh_type: usize,
            completed: bool,
        }
        impl Drop for FinishGuard<'_> {
            fn drop(&mut self) {
                let mut map = self.registry.entries.lock().unwrap_or_else(|e| e.into_inner());
                map.remove(&self.mesh_type);
                self.registry.active_count.store(map.len(), Ordering::Release);
                if self.completed {
                    self.registry.loaded_total.fetch_add(1, Ordering::Relaxed);
                }
                self.registry.loaded_cv.notify_all();
            }
        }

        let mut guard = FinishGuard { registry: self, mesh_type, completed: false };
        {
            // Release `_serial` before `guard` drops so `load_lock` and `entries`
            // are never held simultaneously (even on panic unwind).
            let _serial = self.load_lock.lock().unwrap_or_else(|e| e.into_inner());
            loader(mesh_type, graphics);
        }
        guard.completed = true;
        true
    }

    /// Removes `mesh_type` from the registry (waiting if another thread is
    /// currently loading it so `Reload` or `~CPdxMeshType` never races with
    /// an in-flight `0x1589060`).
    fn cancel_pending(&self, mesh_type: usize) {
        if mesh_type == 0 || self.active_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match map.get(&mesh_type).copied() {
                None => return,
                Some(EntryState::Pending(_)) => {
                    map.remove(&mesh_type);
                    self.active_count.store(map.len(), Ordering::Release);
                    return;
                }
                Some(EntryState::Loading) => {
                    map = self.loaded_cv.wait(map).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }

    fn stats(&self) -> (usize, usize, usize) {
        (self.deferred_total.load(Ordering::Relaxed), self.loaded_total.load(Ordering::Relaxed), self.active_count.load(Ordering::Relaxed))
    }
}

static REGISTRY: LazyLock<DeferredRegistry> = LazyLock::new(DeferredRegistry::new);

/// Checks whether `obj` is an unloaded `CPdxMeshType` (`vtable 0x1d975d8`,
/// type tag `0x180`, empty LOD vector, null skeleton).
unsafe fn is_unloaded_pdx_mesh_type(obj: usize) -> bool {
    if obj == 0 {
        return false;
    }
    let expected_vtable = eu4_harmony_core_native::hooked_memory().at(CPDX_MESH_TYPE_VTABLE);
    let vtable = *(obj as *const usize);
    if vtable != expected_vtable {
        return false;
    }
    let kind = *((obj + MESH_TYPE_KIND_OFFSET) as *const u32);
    if kind != CPDX_MESH_TYPE_KIND {
        return false;
    }
    let skeleton = *((obj + MESH_TYPE_SKELETON_OFFSET) as *const usize);
    let lods_begin = *((obj + MESH_TYPE_LODS_BEGIN_OFFSET) as *const usize);
    let lods_end = *((obj + MESH_TYPE_LODS_END_OFFSET) as *const usize);
    skeleton == 0 && lods_begin == lods_end
}

fn ensure_loaded(mesh_type: usize) {
    REGISTRY.ensure_loaded_with(mesh_type, |mt, graphics| unsafe {
        MESH_TYPE_LOAD_FN.get()(mt, graphics);
    });
}

fn after_load_mesh_types(_call: &mut Call) {
    unsafe { JOIN_TEX_SCAN_FN.get()() };
    let (deferred, loaded, pending) = REGISTRY.stats();
    log!("lazy-meshes: deferred {deferred} mesh types at startup (pending={pending}, loaded={loaded})");
}

fn before_mesh_type_reload(call: &mut Call) {
    REGISTRY.cancel_pending(call.arg(0));
}

fn before_mesh_type_dtor(call: &mut Call) {
    REGISTRY.cancel_pending(call.arg(0));
}

mid_hook! {
    /// Replaces `0x14dc3fd..0x14dc409` in `CGraphics::LoadMeshTypes`: defers
    /// unloaded `CPdxMeshType` entries and still calls `vtable + 0x40` eagerly
    /// for all other entries (such as `CPdxParticleType`).
    LOAD_MESH_TYPES_HOOK(ctx) -> Next = LOAD_MESH_TYPES_AFTER => {
        let obj = unsafe { *(ctx.rsi as *const usize) };
        let graphics = ctx.rdi;
        if unsafe { is_unloaded_pdx_mesh_type(obj) } {
            REGISTRY.register_pending(obj, graphics);
        } else if obj != 0 {
            unsafe {
                let vtable = *(obj as *const usize);
                let load_fn: MeshTypeLoadFn = core::mem::transmute(*((vtable + VTABLE_LOAD_SLOT) as *const usize));
                load_fn(obj, graphics);
            }
        }
        Exit::Next
    }
}

replace_hook! {
    /// Ensures `CPdxMeshType` (`rdx`) is loaded before `CPdxMesh::CPdxMesh` (`0x153e260`).
    /// Its sole caller `0x158bf50` is guarded in `render::drawing::crossings::CROSSINGS_AT`.
    CREATE_INSTANCE_HOOK(ctx) => {
        ensure_loaded(ctx.rdx);
        Replace::Original
    }
}

mid_hook! {
    /// Replaces `0x12e86df..0x12e86e8` in `pdxmap_treelayer` (`0x12e8550`):
    /// loads the looked-up tree `CPdxMeshType*` (`rax`) on demand before
    /// storing it into `[r15 + rcx*8 + 0x50]`.
    TREE_MESH_LOOKUP_HOOK(ctx) -> Next = TREE_MESH_LOOKUP_AFTER => {
        let mesh_type = ctx.rax;
        ensure_loaded(mesh_type);
        let idx = unsafe { *((ctx.rsi + TREE_ENTRY_TYPE_OFFSET) as *const u8) } as usize;
        ctx.rcx = idx;
        unsafe { *((ctx.r15 + idx * 8 + TREE_LAYER_MESHES_OFFSET) as *mut usize) = mesh_type };
        Exit::Next
    }
}

replace_hook! {
    /// Ensures `CPdxMeshType` (`rcx`) is loaded before `0x153dd00` copies
    /// sub-mesh default materials from `[rcx + 0x48]`.
    INIT_MESH_PART_MATERIALS_HOOK(ctx) => {
        ensure_loaded(ctx.rcx);
        Replace::Original
    }
}

mid_hook! {
    /// Replaces `0x14f90ba..0x14f90c2` in `0x14f8630` (`.asset` entity load):
    /// loads `CPdxMeshType` (`rcx`) on demand before reading its skeleton
    /// pointer `[rcx + 0x40]` for a locator with a non-empty `parent` joint.
    ENTITY_LOCATOR_JOINT_HOOK(ctx) -> Next = ENTITY_LOCATOR_JOINT_AFTER => {
        let mesh_type = ctx.rcx;
        ensure_loaded(mesh_type);
        ctx.rdx = ctx.rax.wrapping_add(ctx.r12);
        ctx.rcx = if mesh_type != 0 { unsafe { *((mesh_type + MESH_TYPE_SKELETON_OFFSET) as *const usize) } } else { 0 };
        Exit::Next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    #[test]
    fn deferred_mesh_loads_once_and_clears_pending() {
        let reg = DeferredRegistry::new();
        reg.register_pending(0x1000, 0x2000);
        assert_eq!(reg.stats(), (1, 0, 1));

        let mut calls = Vec::new();
        assert!(reg.ensure_loaded_with(0x1000, |m, g| calls.push((m, g))));
        assert_eq!(calls, vec![(0x1000, 0x2000)]);
        assert_eq!(reg.stats(), (1, 1, 0));

        // Second call is a no-op.
        assert!(!reg.ensure_loaded_with(0x1000, |m, g| calls.push((m, g))));
        assert_eq!(calls.len(), 1);
        // Null and unknown pointers are no-ops.
        assert!(!reg.ensure_loaded_with(0, |_, _| unreachable!()));
        assert!(!reg.ensure_loaded_with(0x9999, |_, _| unreachable!()));
    }

    #[test]
    fn concurrent_ensure_loaded_runs_loader_once_and_waits() {
        let reg = Arc::new(DeferredRegistry::new());
        reg.register_pending(0x1000, 0x2000);

        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let load_calls = Arc::new(AtomicUsize::new(0));
        let loader_done = Arc::new(AtomicUsize::new(0));

        let r1 = Arc::clone(&reg);
        let s1 = Arc::clone(&started);
        let rel1 = Arc::clone(&release);
        let c1 = Arc::clone(&load_calls);
        let d1 = Arc::clone(&loader_done);
        let t1 = thread::spawn(move || {
            let loaded = r1.ensure_loaded_with(0x1000, |_, _| {
                c1.fetch_add(1, Ordering::SeqCst);
                s1.wait();
                rel1.wait();
                d1.store(1, Ordering::Release);
            });
            assert!(loaded);
        });

        // Wait until t1 is actively inside the loader, then request the same mesh from t2.
        started.wait();
        let r2 = Arc::clone(&reg);
        let c2 = Arc::clone(&load_calls);
        let d2 = Arc::clone(&loader_done);
        let t2 = thread::spawn(move || {
            let loaded = r2.ensure_loaded_with(0x1000, |_, _| {
                c2.fetch_add(1, Ordering::SeqCst);
            });
            assert!(!loaded);
            assert_eq!(d2.load(Ordering::Acquire), 1, "waiter must not return before loader finishes");
        });

        // Give t2 a moment to park on the condvar, then let t1 finish.
        thread::yield_now();
        release.wait();
        t1.join().unwrap();
        t2.join().unwrap();
        assert_eq!(load_calls.load(Ordering::SeqCst), 1);
        assert_eq!(reg.stats(), (1, 1, 0));
    }

    #[test]
    fn cancel_pending_skips_load_and_waits_for_inflight_load() {
        let reg = Arc::new(DeferredRegistry::new());
        reg.register_pending(0x1000, 0x2000);
        reg.cancel_pending(0x1000);
        assert_eq!(reg.stats(), (1, 0, 0));
        assert!(!reg.ensure_loaded_with(0x1000, |_, _| unreachable!()));

        // Verify cancel_pending waits for an in-flight load before returning.
        reg.register_pending(0x3000, 0x2000);
        let entered = Arc::new(Barrier::new(2));
        let finish = Arc::new(Barrier::new(2));
        let done = Arc::new(AtomicUsize::new(0));

        let r1 = Arc::clone(&reg);
        let e1 = Arc::clone(&entered);
        let f1 = Arc::clone(&finish);
        let d1 = Arc::clone(&done);
        let t1 = thread::spawn(move || {
            r1.ensure_loaded_with(0x3000, |_, _| {
                e1.wait();
                f1.wait();
                d1.store(1, Ordering::Release);
            });
        });

        entered.wait();
        let r2 = Arc::clone(&reg);
        let d2 = Arc::clone(&done);
        let t2 = thread::spawn(move || {
            r2.cancel_pending(0x3000);
            assert_eq!(d2.load(Ordering::Acquire), 1, "cancel_pending must wait for in-flight load");
        });
        thread::yield_now();
        finish.wait();
        t1.join().unwrap();
        t2.join().unwrap();
        assert_eq!(reg.stats(), (2, 1, 0));
    }

    #[test]
    fn panic_during_load_releases_waiters_without_deadlock() {
        let reg = Arc::new(DeferredRegistry::new());
        reg.register_pending(0x4000, 0x2000);

        let r1 = Arc::clone(&reg);
        let res = thread::spawn(move || {
            r1.ensure_loaded_with(0x4000, |_, _| panic!("simulated failure"));
        })
        .join();
        assert!(res.is_err());
        assert_eq!(reg.stats(), (1, 0, 0));
        assert!(!reg.ensure_loaded_with(0x4000, |_, _| unreachable!()));
    }

    #[test]
    fn register_pending_does_not_overwrite_inflight_loading() {
        let reg = Arc::new(DeferredRegistry::new());
        reg.register_pending(0x5000, 0x2000);

        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let r1 = Arc::clone(&reg);
        let e1 = Arc::clone(&entered);
        let rel1 = Arc::clone(&release);
        let t1 = thread::spawn(move || {
            r1.ensure_loaded_with(0x5000, |_, _| {
                e1.wait();
                rel1.wait();
            });
        });

        entered.wait();
        reg.register_pending(0x5000, 0x9999);
        release.wait();
        t1.join().unwrap();

        assert_eq!(reg.stats(), (1, 1, 0));
        assert!(!reg.ensure_loaded_with(0x5000, |_, _| unreachable!()));
    }

    #[test]
    fn distinct_meshes_serialize_loader_calls() {
        let reg = Arc::new(DeferredRegistry::new());
        reg.register_pending(0x6000, 0x2000);
        reg.register_pending(0x7000, 0x2000);

        let active_loaders = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(2));

        let run = |mesh: usize| {
            let r = Arc::clone(&reg);
            let active = Arc::clone(&active_loaders);
            let max_c = Arc::clone(&max_concurrent);
            let s = Arc::clone(&start);
            thread::spawn(move || {
                s.wait();
                assert!(r.ensure_loaded_with(mesh, |_, _| {
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_c.fetch_max(cur, Ordering::SeqCst);
                    thread::sleep(std::time::Duration::from_millis(15));
                    active.fetch_sub(1, Ordering::SeqCst);
                }));
            })
        };

        let t1 = run(0x6000);
        let t2 = run(0x7000);
        t1.join().unwrap();
        t2.join().unwrap();

        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
        assert_eq!(reg.stats(), (2, 2, 0));
    }
}
