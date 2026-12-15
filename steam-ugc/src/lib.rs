//! Minimal dynamic wrapper over Steamworks' flat C `ISteamUGC` (`v016`) API
//! loaded at runtime from the game folder's `steam_api64.dll`.
//!
//! Loading the game's own `steam_api64.dll` via `LoadLibraryW` keeps Valve's
//! proprietary binaries out of the repository and reuses the running desktop
//! Steam client's login session without displacing it.
use std::{
    ffi::{c_char, c_void, CString, OsStr},
    mem::MaybeUninit,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    System::LibraryLoader::{GetProcAddress, LoadLibraryW},
};

pub mod publish;

pub use publish::{
    create_and_upload, inspect_item, sync_page, upload_existing, workshop_item_url, ConsoleObserver, CreateReport, CreateRequest, ItemStatus, LocalizedText,
    PageSpec, PublishObserver, SyncPageReport, SyncPageRequest, UgcClient, UploadReport, UploadRequest,
};

pub type Result<T> = std::result::Result<T, String>;

/// Steam's `k_cchPublishedDocumentTitleMax` is 129 bytes including the NUL terminator.
pub const STEAM_TITLE_MAX_BYTES: usize = 128;

/// Steam's `k_cchPublishedDocumentDescriptionMax` (UTF-8 bytes with CRLF line endings).
pub const STEAM_DESCRIPTION_MAX_BYTES: usize = 8000;

/// Steam's `ISteamUGC` per-file size limit for cover and additional preview images.
pub const STEAM_PREVIEW_MAX_BYTES: u64 = 1024 * 1024;

/// Steam Workshop legal agreement URL shown whenever Steam flags a pending acceptance.
pub const LEGAL_AGREEMENT_URL: &str = "https://steamcommunity.com/sharedfiles/workshoplegalagreement";

type HSteamPipe = i32;
type HSteamUser = i32;
type SteamApiCall = u64;
type UgcQueryHandle = u64;
type UgcUpdateHandle = u64;

const INVALID_CALL: SteamApiCall = 0;
const INVALID_QUERY: UgcQueryHandle = u64::MAX;
const INVALID_UPDATE: UgcUpdateHandle = 0;

const ERESULT_OK: i32 = 1;
const WORKSHOP_FILE_TYPE_COMMUNITY: i32 = 0;

const CALLBACK_STEAM_API_CALL_COMPLETED: i32 = 703;
const CALLBACK_UGC_QUERY_COMPLETED: i32 = 3401;
const CALLBACK_CREATE_ITEM_RESULT: i32 = 3403;
const CALLBACK_SUBMIT_ITEM_UPDATE_RESULT: i32 = 3404;
const CALLBACK_ADD_UGC_DEPENDENCY_RESULT: i32 = 3412;
const CALLBACK_REMOVE_UGC_DEPENDENCY_RESULT: i32 = 3413;

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
const CREATE_TIMEOUT: Duration = Duration::from_secs(60);
const DEPENDENCY_TIMEOUT: Duration = Duration::from_secs(60);
const SUBMIT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// `CallbackMsg_t` from Steamworks' manual-dispatch C ABI (Windows x64 pack 8).
#[repr(C)]
#[derive(Clone, Copy)]
struct CallbackMsg {
    steam_user: HSteamUser,
    callback: i32,
    param: *mut u8,
    param_size: i32,
}

/// `SteamAPICallCompleted_t` (`k_iCallback = 703`).
#[repr(C)]
#[derive(Clone, Copy)]
struct SteamApiCallCompleted {
    async_call: SteamApiCall,
    callback: i32,
    param_size: u32,
}

/// `SteamUGCQueryCompleted_t` (`k_iCallback = 3401`).
#[repr(C)]
#[derive(Clone, Copy)]
struct UgcQueryCompleted {
    handle: UgcQueryHandle,
    result: i32,
    num_results_returned: u32,
    total_matching_results: u32,
    cached_data: bool,
    next_cursor: [u8; 256],
}

/// `CreateItemResult_t` (`k_iCallback = 3403`).
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateItemResult {
    result: i32,
    published_file_id: u64,
    needs_legal_agreement: bool,
}

/// `SubmitItemUpdateResult_t` (`k_iCallback = 3404`).
#[repr(C)]
#[derive(Clone, Copy)]
struct SubmitItemUpdateResult {
    result: i32,
    needs_legal_agreement: bool,
    published_file_id: u64,
}

/// `AddUGCDependencyResult_t` (`3412`) and `RemoveUGCDependencyResult_t` (`3413`).
#[repr(C)]
#[derive(Clone, Copy)]
struct DependencyResult {
    result: i32,
    published_file_id: u64,
    child_published_file_id: u64,
}

/// `SteamParamStringArray_t`.
#[repr(C)]
struct SteamParamStringArray {
    strings: *const *const c_char,
    num_strings: i32,
}

/// `SteamUGCDetails_t` for `STEAMUGC_INTERFACE_VERSION016` (9,776 bytes on
/// Windows x64, pack 8).
#[repr(C)]
struct RawSteamUgcDetails {
    published_file_id: u64,
    result: i32,
    file_type: i32,
    creator_app_id: u32,
    consumer_app_id: u32,
    title: [u8; 129],
    description: [u8; 8000],
    steam_id_owner: u64,
    time_created: u32,
    time_updated: u32,
    time_added_to_user_list: u32,
    visibility: i32,
    banned: bool,
    accepted_for_use: bool,
    tags_truncated: bool,
    tags: [u8; 1025],
    file: u64,
    preview_file: u64,
    file_name: [u8; 260],
    file_size: i32,
    preview_file_size: i32,
    url: [u8; 256],
    votes_up: u32,
    votes_down: u32,
    score: f32,
    num_children: u32,
}

/// Workshop item visibility (`ERemoteStoragePublishedFileVisibility`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Visibility {
    Public = 0,
    FriendsOnly = 1,
    Private = 2,
    Unlisted = 3,
}

impl Visibility {
    /// Parses a CLI `--visibility` value (`public`, `friends`, `private`, `unlisted`).
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "public" => Ok(Self::Public),
            "friends" | "friends-only" | "friends_only" => Ok(Self::FriendsOnly),
            "private" => Ok(Self::Private),
            "unlisted" => Ok(Self::Unlisted),
            _ => Err(format!("unknown visibility {value:?}: expected \"public\", \"friends\", \"private\", or \"unlisted\"")),
        }
    }

    fn from_raw(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Public),
            1 => Some(Self::FriendsOnly),
            2 => Some(Self::Private),
            3 => Some(Self::Unlisted),
            _ => None,
        }
    }

    pub fn label(raw: i32) -> String {
        match Self::from_raw(raw) {
            Some(Self::Public) => "Public".into(),
            Some(Self::FriendsOnly) => "Friends-only".into(),
            Some(Self::Private) => "Private".into(),
            Some(Self::Unlisted) => "Unlisted".into(),
            None => format!("Unknown({raw})"),
        }
    }
}

/// Additional preview kind (`EItemPreviewType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    YouTubeVideo,
    Other(i32),
}

impl PreviewKind {
    fn from_raw(value: i32) -> Self {
        match value {
            0 => Self::Image,
            1 => Self::YouTubeVideo,
            other => Self::Other(other),
        }
    }

    pub fn is_image(self) -> bool {
        matches!(self, Self::Image)
    }
}

/// One additional preview entry returned by a Workshop item query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdditionalPreview {
    pub index: u32,
    pub kind: PreviewKind,
    pub url_or_video_id: String,
    pub original_file_name: String,
}

/// Metadata queried for one existing Workshop item.
#[derive(Clone, Debug)]
pub struct ItemDetails {
    pub published_file_id: u64,
    pub title: String,
    pub description: String,
    pub owner_steam_id: u64,
    pub visibility_raw: i32,
    pub time_created: u32,
    pub time_updated: u32,
    pub tags: Vec<String>,
    pub additional_previews: Vec<AdditionalPreview>,
    pub required_items: Vec<u64>,
}

/// Result of `CreateItem`.
#[derive(Clone, Copy, Debug)]
pub struct CreateOutcome {
    pub published_file_id: u64,
    pub needs_legal_agreement: bool,
}

/// Result of `SubmitItemUpdate`.
#[derive(Clone, Copy, Debug)]
pub struct SubmitOutcome {
    pub needs_legal_agreement: bool,
}

/// Progress snapshot from `GetItemUpdateProgress`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateProgress {
    pub stage: UpdateStage,
    pub processed: u64,
    pub total: u64,
}

/// Stage reported by `EItemUpdateStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateStage {
    Invalid,
    PreparingConfig,
    PreparingContent,
    UploadingContent,
    UploadingPreviewFile,
    CommittingChanges,
    Unknown(i32),
}

impl UpdateStage {
    fn from_raw(value: i32) -> Self {
        match value {
            0 => Self::Invalid,
            1 => Self::PreparingConfig,
            2 => Self::PreparingContent,
            3 => Self::UploadingContent,
            4 => Self::UploadingPreviewFile,
            5 => Self::CommittingChanges,
            other => Self::Unknown(other),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Invalid => "Starting",
            Self::PreparingConfig => "Preparing config",
            Self::PreparingContent => "Preparing content",
            Self::UploadingContent => "Uploading content",
            Self::UploadingPreviewFile => "Uploading preview",
            Self::CommittingChanges => "Committing changes",
            Self::Unknown(_) => "Working",
        }
    }
}

/// One mutation against an item's additional previews inside an update handle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewOp {
    Update { index: u32, path: PathBuf },
    Add { path: PathBuf },
    Remove { index: u32 },
}

/// Plans idempotent mutations to make the item's additional image previews
/// match `desired` in order while leaving non-image previews (such as YouTube
/// videos) untouched. Removes existing image previews in descending index order
/// and re-adds `desired` instead of calling `ISteamUGC::UpdateItemPreviewFile`,
/// which leaves broken preview image URLs on Steam's backend.
pub fn plan_preview_ops(existing: &[AdditionalPreview], desired: &[PathBuf]) -> Vec<PreviewOp> {
    let image_indices: Vec<u32> = existing.iter().filter(|p| p.kind.is_image()).map(|p| p.index).collect();
    let mut ops = Vec::with_capacity(image_indices.len() + desired.len());
    for &index in image_indices.iter().rev() {
        ops.push(PreviewOp::Remove { index });
    }
    for path in desired {
        ops.push(PreviewOp::Add { path: path.clone() });
    }
    ops
}

/// Plans `(to_add, to_remove)` mutations to make a Workshop item's required
/// items match `desired` (deduplicated, preserving order).
pub fn plan_dependency_ops(existing: &[u64], desired: &[u64]) -> (Vec<u64>, Vec<u64>) {
    let mut desired_unique = Vec::new();
    for &id in desired {
        if id != 0 && !desired_unique.contains(&id) {
            desired_unique.push(id);
        }
    }
    let to_add: Vec<u64> = desired_unique.iter().copied().filter(|id| !existing.contains(id)).collect();
    let mut to_remove = Vec::new();
    for &id in existing {
        if !desired_unique.contains(&id) && !to_remove.contains(&id) {
            to_remove.push(id);
        }
    }
    (to_add, to_remove)
}

/// Fields to set inside one `StartItemUpdate` / `SubmitItemUpdate` transaction.
/// Omitted (`None` / empty) fields are left untouched on Steam.
#[derive(Default, Debug)]
pub struct ItemUpdate<'a> {
    pub language: Option<&'a str>,
    pub title: Option<&'a str>,
    pub description: Option<&'a str>,
    pub visibility: Option<Visibility>,
    pub tags: Option<&'a [String]>,
    pub content_dir: Option<&'a Path>,
    pub preview_file: Option<&'a Path>,
    pub preview_ops: &'a [PreviewOp],
    pub change_note: Option<&'a str>,
}

struct Api {
    init: unsafe extern "C" fn() -> bool,
    is_steam_running: unsafe extern "C" fn() -> bool,
    shutdown: unsafe extern "C" fn(),
    get_hsteam_pipe: unsafe extern "C" fn() -> HSteamPipe,
    manual_dispatch_init: unsafe extern "C" fn(),
    manual_dispatch_run_frame: unsafe extern "C" fn(HSteamPipe),
    manual_dispatch_get_next_callback: unsafe extern "C" fn(HSteamPipe, *mut CallbackMsg) -> bool,
    manual_dispatch_get_api_call_result: unsafe extern "C" fn(HSteamPipe, SteamApiCall, *mut c_void, i32, i32, *mut bool) -> bool,
    manual_dispatch_free_last_callback: unsafe extern "C" fn(HSteamPipe),
    steam_ugc_v016: unsafe extern "C" fn() -> *mut c_void,
    steam_user_v021: unsafe extern "C" fn() -> *mut c_void,
    user_get_steam_id: unsafe extern "C" fn(*mut c_void) -> u64,
    ugc_create_item: unsafe extern "C" fn(*mut c_void, u32, i32) -> SteamApiCall,
    ugc_start_item_update: unsafe extern "C" fn(*mut c_void, u32, u64) -> UgcUpdateHandle,
    ugc_set_item_title: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *const c_char) -> bool,
    ugc_set_item_description: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *const c_char) -> bool,
    ugc_set_item_update_language: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *const c_char) -> bool,
    ugc_set_item_visibility: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, i32) -> bool,
    // STEAMUGC_INTERFACE_VERSION016 takes 3 arguments (no bAllowAdminTags yet).
    ugc_set_item_tags: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *const SteamParamStringArray) -> bool,
    ugc_set_item_content: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *const c_char) -> bool,
    ugc_set_item_preview: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *const c_char) -> bool,
    ugc_add_item_preview_file: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *const c_char, i32) -> bool,
    ugc_update_item_preview_file: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, u32, *const c_char) -> bool,
    ugc_remove_item_preview: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, u32) -> bool,
    ugc_submit_item_update: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *const c_char) -> SteamApiCall,
    ugc_get_item_update_progress: unsafe extern "C" fn(*mut c_void, UgcUpdateHandle, *mut u64, *mut u64) -> i32,
    ugc_add_dependency: unsafe extern "C" fn(*mut c_void, u64, u64) -> SteamApiCall,
    ugc_remove_dependency: unsafe extern "C" fn(*mut c_void, u64, u64) -> SteamApiCall,
    ugc_create_query_details: unsafe extern "C" fn(*mut c_void, *const u64, u32) -> UgcQueryHandle,
    ugc_set_return_additional_previews: unsafe extern "C" fn(*mut c_void, UgcQueryHandle, bool) -> bool,
    ugc_set_return_children: unsafe extern "C" fn(*mut c_void, UgcQueryHandle, bool) -> bool,
    ugc_set_return_long_description: unsafe extern "C" fn(*mut c_void, UgcQueryHandle, bool) -> bool,
    ugc_set_language: unsafe extern "C" fn(*mut c_void, UgcQueryHandle, *const c_char) -> bool,
    ugc_send_query: unsafe extern "C" fn(*mut c_void, UgcQueryHandle) -> SteamApiCall,
    ugc_get_query_result: unsafe extern "C" fn(*mut c_void, UgcQueryHandle, u32, *mut RawSteamUgcDetails) -> bool,
    ugc_get_query_children: unsafe extern "C" fn(*mut c_void, UgcQueryHandle, u32, *mut u64, u32) -> bool,
    ugc_get_query_num_additional_previews: unsafe extern "C" fn(*mut c_void, UgcQueryHandle, u32) -> u32,
    ugc_get_query_additional_preview: unsafe extern "C" fn(*mut c_void, UgcQueryHandle, u32, u32, *mut c_char, u32, *mut c_char, u32, *mut i32) -> bool,
    ugc_release_query: unsafe extern "C" fn(*mut c_void, UgcQueryHandle) -> bool,
}

/// Active connection to the running desktop Steam client through the game
/// folder's `steam_api64.dll`. Shuts down SteamAPI and unloads the DLL on drop.
pub struct SteamUgc {
    module: HMODULE,
    initialized: bool,
    api: Api,
    pipe: HSteamPipe,
    ugc: *mut c_void,
    user: *mut c_void,
}

impl Drop for SteamUgc {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: SteamAPI_Init succeeded and has not yet been shut down.
            unsafe { (self.api.shutdown)() };
        }
        if !self.module.is_null() {
            // SAFETY: module was returned by LoadLibraryW and is freed once.
            unsafe { FreeLibrary(self.module) };
        }
    }
}

impl SteamUgc {
    /// Loads `<game_dir>\steam_api64.dll` and attaches to the running Steam
    /// client under `app_id` (`SteamAppId` / `SteamGameId` in this process).
    pub fn connect(game_dir: &Path, app_id: u32) -> Result<Self> {
        let dll = game_dir.join("steam_api64.dll");
        if !dll.is_file() {
            return Err(format!("{} not found; check --game-dir or EU4_GAME_DIR", dll.display()));
        }
        let wide = wide_nul(dll.as_os_str());
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 path.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            let err = std::io::Error::last_os_error();
            return Err(format!("cannot load {}: {err}", dll.display()));
        }

        let api = match load_api(module) {
            Ok(api) => api,
            Err(e) => {
                // SAFETY: `module` was just loaded by LoadLibraryW.
                unsafe { FreeLibrary(module) };
                return Err(format!("{} is missing expected Steamworks exports: {e}", dll.display()));
            }
        };

        let app_id_str = app_id.to_string();
        std::env::set_var("SteamAppId", &app_id_str);
        std::env::set_var("SteamGameId", &app_id_str);

        // SAFETY: flat C entry points resolved from steam_api64.dll.
        let running = unsafe { (api.is_steam_running)() };
        if !running {
            // SAFETY: `module` was loaded above and SteamAPI was not initialized.
            unsafe { FreeLibrary(module) };
            return Err("Steam is not running: start the desktop Steam client and sign in, then retry".into());
        }

        // SAFETY: SteamAppId is set and Steam is running.
        if !unsafe { (api.init)() } {
            // SAFETY: SteamAPI_Init failed, so only unload the library.
            unsafe { FreeLibrary(module) };
            return Err(format!("SteamAPI_Init failed for AppID {app_id}: make sure the desktop Steam client is signed in to an account that owns EU4"));
        }

        // SAFETY: SteamAPI_Init succeeded; set up manual dispatch and interfaces.
        unsafe { (api.manual_dispatch_init)() };
        let pipe = unsafe { (api.get_hsteam_pipe)() };
        let ugc = unsafe { (api.steam_ugc_v016)() };
        let user = unsafe { (api.steam_user_v021)() };

        let client = Self { module, initialized: true, api, pipe, ugc, user };
        if client.pipe == 0 || client.ugc.is_null() || client.user.is_null() {
            return Err("SteamAPI initialized, but ISteamUGC v016 or ISteamUser v021 interface is unavailable".into());
        }
        Ok(client)
    }

    /// 64-bit SteamID of the account currently signed in to the desktop client.
    pub fn steam_id(&self) -> u64 {
        // SAFETY: `self.user` is a valid ISteamUser v021 interface pointer.
        unsafe { (self.api.user_get_steam_id)(self.user) }
    }

    /// Queries metadata, additional previews, and required items for one Workshop item.
    pub fn query_item(&self, published_file_id: u64, language: Option<&str>) -> Result<ItemDetails> {
        // SAFETY: `published_file_id` lives for the call and count is 1.
        let query = unsafe { (self.api.ugc_create_query_details)(self.ugc, &published_file_id, 1) };
        if query == INVALID_QUERY {
            return Err(format!("Steam refused to create a details query for Workshop item {published_file_id}"));
        }
        struct QueryGuard<'a>(&'a SteamUgc, UgcQueryHandle);
        impl Drop for QueryGuard<'_> {
            fn drop(&mut self) {
                // SAFETY: `self.1` is a valid query handle released once.
                unsafe { (self.0.api.ugc_release_query)(self.0.ugc, self.1) };
            }
        }
        let _guard = QueryGuard(self, query);

        // SAFETY: `query` is a valid query handle owned by this function.
        unsafe {
            (self.api.ugc_set_return_additional_previews)(self.ugc, query, true);
            (self.api.ugc_set_return_children)(self.ugc, query, true);
            (self.api.ugc_set_return_long_description)(self.ugc, query, true);
        }
        if let Some(lang) = language {
            let api_lang = normalize_steam_language(lang)?;
            let c_lang = to_cstring(api_lang, "language")?;
            // SAFETY: `query` and `c_lang` are valid.
            unsafe { (self.api.ugc_set_language)(self.ugc, query, c_lang.as_ptr()) };
        }

        // SAFETY: `query` is configured and ready to send.
        let call = unsafe { (self.api.ugc_send_query)(self.ugc, query) };
        if call == INVALID_CALL {
            return Err(format!("Steam refused to send the details query for Workshop item {published_file_id}"));
        }
        let completed: UgcQueryCompleted = self.wait_call_result(call, CALLBACK_UGC_QUERY_COMPLETED, QUERY_TIMEOUT, || {})?;
        if completed.result != ERESULT_OK {
            return Err(format!("querying Workshop item {published_file_id} failed: {}", format_eresult(completed.result)));
        }
        if completed.num_results_returned == 0 {
            return Err(format!("Workshop item {published_file_id} was not returned by Steam"));
        }

        let mut raw = MaybeUninit::<RawSteamUgcDetails>::zeroed();
        // SAFETY: `raw` is zero-initialized and sized for ISteamUGC v016's SteamUGCDetails_t.
        let ok = unsafe { (self.api.ugc_get_query_result)(self.ugc, query, 0, raw.as_mut_ptr()) };
        if !ok {
            return Err(format!("failed to read query details for Workshop item {published_file_id}"));
        }
        // SAFETY: `GetQueryUGCResult` returned true and populated `raw`.
        let raw = unsafe { raw.assume_init() };
        if raw.result != ERESULT_OK {
            return Err(format!("Workshop item {published_file_id} returned {}", format_eresult(raw.result)));
        }

        let mut required_items = Vec::new();
        if raw.num_children > 0 {
            let mut buf = vec![0u64; raw.num_children as usize];
            // SAFETY: `buf` has length `raw.num_children` and `query` holds result index 0.
            if unsafe { (self.api.ugc_get_query_children)(self.ugc, query, 0, buf.as_mut_ptr(), raw.num_children) } {
                required_items = buf.into_iter().filter(|&id| id != 0).collect();
            }
        }

        // SAFETY: `query` is still live and holds result index 0.
        let preview_count = unsafe { (self.api.ugc_get_query_num_additional_previews)(self.ugc, query, 0) };
        let mut additional_previews = Vec::with_capacity(preview_count as usize);
        for index in 0..preview_count {
            let mut url = [0u8; 512];
            let mut file_name = [0u8; 260];
            let mut kind_raw = 0i32;
            // SAFETY: output buffers and sizes match their allocations.
            let got = unsafe {
                (self.api.ugc_get_query_additional_preview)(
                    self.ugc,
                    query,
                    0,
                    index,
                    url.as_mut_ptr().cast::<c_char>(),
                    url.len() as u32,
                    file_name.as_mut_ptr().cast::<c_char>(),
                    file_name.len() as u32,
                    &mut kind_raw,
                )
            };
            if got {
                additional_previews.push(AdditionalPreview {
                    index,
                    kind: PreviewKind::from_raw(kind_raw),
                    url_or_video_id: read_c_bytes(&url),
                    original_file_name: read_c_bytes(&file_name),
                });
            }
        }

        let tags_raw = read_c_bytes(&raw.tags);
        let tags = tags_raw.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();

        Ok(ItemDetails {
            published_file_id: raw.published_file_id,
            title: read_c_bytes(&raw.title),
            description: read_c_bytes(&raw.description),
            owner_steam_id: raw.steam_id_owner,
            visibility_raw: raw.visibility,
            time_created: raw.time_created,
            time_updated: raw.time_updated,
            tags,
            additional_previews,
            required_items,
        })
    }

    /// Creates a new community Workshop item under `app_id` and returns its ID.
    pub fn create_item(&self, app_id: u32) -> Result<CreateOutcome> {
        // SAFETY: `self.ugc` is a valid ISteamUGC v016 interface pointer.
        let call = unsafe { (self.api.ugc_create_item)(self.ugc, app_id, WORKSHOP_FILE_TYPE_COMMUNITY) };
        if call == INVALID_CALL {
            return Err("Steam refused to start CreateItem".into());
        }
        let outcome: CreateItemResult = self.wait_call_result(call, CALLBACK_CREATE_ITEM_RESULT, CREATE_TIMEOUT, || {})?;
        if outcome.result != ERESULT_OK {
            return Err(format!("CreateItem failed: {}", format_eresult(outcome.result)));
        }
        if outcome.published_file_id == 0 {
            return Err("Steam returned published_file_id 0 from CreateItem".into());
        }
        Ok(CreateOutcome { published_file_id: outcome.published_file_id, needs_legal_agreement: outcome.needs_legal_agreement })
    }

    /// Adds `child_id` as a required Workshop item of `parent_id`.
    pub fn add_dependency(&self, parent_id: u64, child_id: u64) -> Result<()> {
        // SAFETY: `self.ugc` is a valid ISteamUGC v016 interface pointer.
        let call = unsafe { (self.api.ugc_add_dependency)(self.ugc, parent_id, child_id) };
        if call == INVALID_CALL {
            return Err(format!("Steam refused AddDependency({parent_id} -> {child_id})"));
        }
        let outcome: DependencyResult = self.wait_call_result(call, CALLBACK_ADD_UGC_DEPENDENCY_RESULT, DEPENDENCY_TIMEOUT, || {})?;
        if outcome.result != ERESULT_OK {
            return Err(format!("AddDependency({parent_id} -> {child_id}) failed: {}", format_eresult(outcome.result)));
        }
        Ok(())
    }

    /// Removes `child_id` from the required Workshop items of `parent_id`.
    pub fn remove_dependency(&self, parent_id: u64, child_id: u64) -> Result<()> {
        // SAFETY: `self.ugc` is a valid ISteamUGC v016 interface pointer.
        let call = unsafe { (self.api.ugc_remove_dependency)(self.ugc, parent_id, child_id) };
        if call == INVALID_CALL {
            return Err(format!("Steam refused RemoveDependency({parent_id} -> {child_id})"));
        }
        let outcome: DependencyResult = self.wait_call_result(call, CALLBACK_REMOVE_UGC_DEPENDENCY_RESULT, DEPENDENCY_TIMEOUT, || {})?;
        if outcome.result != ERESULT_OK {
            return Err(format!("RemoveDependency({parent_id} -> {child_id}) failed: {}", format_eresult(outcome.result)));
        }
        Ok(())
    }

    /// Applies `update` to `published_file_id` and waits until Steam commits it.
    pub fn update_item(
        &self,
        app_id: u32,
        published_file_id: u64,
        update: &ItemUpdate<'_>,
        mut on_progress: impl FnMut(UpdateProgress),
    ) -> Result<SubmitOutcome> {
        // SAFETY: `self.ugc` is a valid ISteamUGC v016 interface pointer.
        let handle = unsafe { (self.api.ugc_start_item_update)(self.ugc, app_id, published_file_id) };
        if handle == INVALID_UPDATE {
            return Err(format!("StartItemUpdate returned invalid handle for Workshop item {published_file_id}"));
        }

        if let Some(lang) = update.language {
            let api_lang = normalize_steam_language(lang)?;
            let c = to_cstring(api_lang, "language")?;
            // SAFETY: `handle` and `c` are valid.
            if !unsafe { (self.api.ugc_set_item_update_language)(self.ugc, handle, c.as_ptr()) } {
                return Err(format!("SetItemUpdateLanguage({api_lang:?}) failed"));
            }
        }
        if let Some(title) = update.title {
            let c = to_cstring(title, "title")?;
            // SAFETY: `handle` and `c` are valid.
            if !unsafe { (self.api.ugc_set_item_title)(self.ugc, handle, c.as_ptr()) } {
                return Err(format!("SetItemTitle({title:?}) failed"));
            }
        }
        if let Some(description) = update.description {
            let c = to_cstring(description, "description")?;
            // SAFETY: `handle` and `c` are valid.
            if !unsafe { (self.api.ugc_set_item_description)(self.ugc, handle, c.as_ptr()) } {
                return Err("SetItemDescription failed (Steam enforces an 8,000-byte UTF-8 limit)".into());
            }
        }
        if let Some(visibility) = update.visibility {
            // SAFETY: `handle` is valid.
            if !unsafe { (self.api.ugc_set_item_visibility)(self.ugc, handle, visibility as i32) } {
                return Err(format!("SetItemVisibility({visibility:?}) failed"));
            }
        }
        if let Some(tags) = update.tags {
            let c_tags: Vec<CString> = tags.iter().map(|t| to_cstring(t, "tag")).collect::<Result<_>>()?;
            let ptrs: Vec<*const c_char> = c_tags.iter().map(|s| s.as_ptr()).collect();
            let array = SteamParamStringArray {
                strings: if ptrs.is_empty() { ptr::null() } else { ptrs.as_ptr() },
                num_strings: i32::try_from(ptrs.len()).map_err(|_| "too many Workshop tags")?,
            };
            // SAFETY: `ptrs` and `c_tags` stay alive across the call.
            if !unsafe { (self.api.ugc_set_item_tags)(self.ugc, handle, &array) } {
                return Err(format!("SetItemTags({tags:?}) failed"));
            }
        }
        if let Some(dir) = update.content_dir {
            let c = path_to_cstring(dir, "content folder")?;
            // SAFETY: `handle` and `c` are valid.
            if !unsafe { (self.api.ugc_set_item_content)(self.ugc, handle, c.as_ptr()) } {
                return Err(format!("SetItemContent({}) failed", dir.display()));
            }
        }
        if let Some(preview) = update.preview_file {
            check_preview_size(preview)?;
            let c = path_to_cstring(preview, "preview file")?;
            // SAFETY: `handle` and `c` are valid.
            if !unsafe { (self.api.ugc_set_item_preview)(self.ugc, handle, c.as_ptr()) } {
                return Err(format!("SetItemPreview({}) failed", preview.display()));
            }
        }
        for op in update.preview_ops {
            match op {
                PreviewOp::Update { index, path } => {
                    check_preview_size(path)?;
                    let c = path_to_cstring(path, "additional preview file")?;
                    // SAFETY: `handle` and `c` are valid.
                    if !unsafe { (self.api.ugc_update_item_preview_file)(self.ugc, handle, *index, c.as_ptr()) } {
                        return Err(format!("UpdateItemPreviewFile(index={index}, {}) failed", path.display()));
                    }
                }
                PreviewOp::Add { path } => {
                    check_preview_size(path)?;
                    let c = path_to_cstring(path, "additional preview file")?;
                    // SAFETY: `handle` and `c` are valid; 0 = k_EItemPreviewType_Image.
                    if !unsafe { (self.api.ugc_add_item_preview_file)(self.ugc, handle, c.as_ptr(), 0) } {
                        return Err(format!("AddItemPreviewFile({}) failed", path.display()));
                    }
                }
                PreviewOp::Remove { index } => {
                    // SAFETY: `handle` is valid.
                    if !unsafe { (self.api.ugc_remove_item_preview)(self.ugc, handle, *index) } {
                        return Err(format!("RemoveItemPreview(index={index}) failed"));
                    }
                }
            }
        }

        let note_cstr = update.change_note.map(|n| to_cstring(n, "change note")).transpose()?;
        let note_ptr = note_cstr.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        // SAFETY: `handle` is valid and `note_ptr` is either null or NUL-terminated.
        let call = unsafe { (self.api.ugc_submit_item_update)(self.ugc, handle, note_ptr) };
        if call == INVALID_CALL {
            return Err(format!("SubmitItemUpdate returned invalid call handle for Workshop item {published_file_id}"));
        }

        let mut last: Option<UpdateProgress> = None;
        let outcome: SubmitItemUpdateResult = self.wait_call_result(call, CALLBACK_SUBMIT_ITEM_UPDATE_RESULT, SUBMIT_TIMEOUT, || {
            let mut processed = 0u64;
            let mut total = 0u64;
            // SAFETY: `handle` is still active until SubmitItemUpdateResult completes.
            let stage = UpdateStage::from_raw(unsafe { (self.api.ugc_get_item_update_progress)(self.ugc, handle, &mut processed, &mut total) });
            let snapshot = UpdateProgress { stage, processed, total };
            if last != Some(snapshot) {
                last = Some(snapshot);
                on_progress(snapshot);
            }
        })?;
        if outcome.result != ERESULT_OK {
            return Err(format!("SubmitItemUpdate for {published_file_id} failed: {}", format_eresult(outcome.result)));
        }
        Ok(SubmitOutcome { needs_legal_agreement: outcome.needs_legal_agreement })
    }

    fn wait_call_result<T: Copy>(&self, call: SteamApiCall, expected_callback: i32, timeout: Duration, mut on_tick: impl FnMut()) -> Result<T> {
        let deadline = Instant::now() + timeout;
        loop {
            // SAFETY: `self.pipe` is valid for this live SteamAPI session.
            unsafe { (self.api.manual_dispatch_run_frame)(self.pipe) };
            let mut msg = MaybeUninit::<CallbackMsg>::zeroed();
            // SAFETY: `msg` is valid storage for CallbackMsg_t.
            while unsafe { (self.api.manual_dispatch_get_next_callback)(self.pipe, msg.as_mut_ptr()) } {
                // SAFETY: GetNextCallback returned true and initialized `msg`.
                let msg = unsafe { msg.assume_init_ref() };
                let result = self.inspect_callback::<T>(msg, call, expected_callback);
                // SAFETY: every GetNextCallback returning true must be paired with FreeLastCallback.
                unsafe { (self.api.manual_dispatch_free_last_callback)(self.pipe) };
                if let Some(done) = result {
                    return done;
                }
            }
            on_tick();
            if Instant::now() >= deadline {
                return Err(format!("timed out waiting for Steam callback {expected_callback} after {} s", timeout.as_secs()));
            }
            sleep(POLL_INTERVAL);
        }
    }

    fn inspect_callback<T: Copy>(&self, msg: &CallbackMsg, call: SteamApiCall, expected_callback: i32) -> Option<Result<T>> {
        if msg.callback != CALLBACK_STEAM_API_CALL_COMPLETED {
            return None;
        }
        if msg.param.is_null() || (msg.param_size as usize) < size_of::<SteamApiCallCompleted>() {
            return None;
        }
        // SAFETY: `msg.param` points to SteamAPICallCompleted_t owned by Steam until FreeLastCallback.
        let completed = unsafe { ptr::read_unaligned(msg.param.cast::<SteamApiCallCompleted>()) };
        if completed.async_call != call {
            return None;
        }
        if completed.callback != expected_callback {
            return Some(Err(format!("Steam returned unexpected callback {} (expected {expected_callback})", completed.callback)));
        }
        if (completed.param_size as usize) != size_of::<T>() {
            return Some(Err(format!(
                "Steam callback {expected_callback} payload size mismatch: got {} bytes, expected {}",
                completed.param_size,
                size_of::<T>()
            )));
        }
        let mut out = MaybeUninit::<T>::zeroed();
        let mut io_failed = false;
        // SAFETY: `out` has exact size `size_of::<T>()` matching `completed.param_size`.
        let ok = unsafe {
            (self.api.manual_dispatch_get_api_call_result)(
                self.pipe,
                call,
                out.as_mut_ptr().cast::<c_void>(),
                size_of::<T>() as i32,
                expected_callback,
                &mut io_failed,
            )
        };
        if !ok || io_failed {
            return Some(Err(format!("Steam API call {expected_callback} failed with an I/O error")));
        }
        // SAFETY: GetAPICallResult succeeded and filled `out`.
        Some(Ok(unsafe { out.assume_init() }))
    }
}

impl UgcClient for SteamUgc {
    fn steam_id(&self) -> u64 {
        SteamUgc::steam_id(self)
    }

    fn query_item(&self, published_file_id: u64, language: Option<&str>) -> Result<ItemDetails> {
        SteamUgc::query_item(self, published_file_id, language)
    }

    fn create_item(&self, app_id: u32) -> Result<CreateOutcome> {
        SteamUgc::create_item(self, app_id)
    }

    fn add_dependency(&self, parent_id: u64, child_id: u64) -> Result<()> {
        SteamUgc::add_dependency(self, parent_id, child_id)
    }

    fn remove_dependency(&self, parent_id: u64, child_id: u64) -> Result<()> {
        SteamUgc::remove_dependency(self, parent_id, child_id)
    }

    fn update_item(&self, app_id: u32, published_file_id: u64, update: &ItemUpdate<'_>, on_progress: &mut dyn FnMut(UpdateProgress)) -> Result<SubmitOutcome> {
        SteamUgc::update_item(self, app_id, published_file_id, update, on_progress)
    }
}

/// Prints concise, deduplicated stage and percentage progress during uploads.
pub struct ProgressPrinter {
    last_stage: Option<UpdateStage>,
    last_pct: Option<u64>,
}

impl Default for ProgressPrinter {
    fn default() -> Self {
        Self::new()
    }
}

impl ProgressPrinter {
    pub fn new() -> Self {
        Self { last_stage: None, last_pct: None }
    }

    pub fn report(&mut self, progress: UpdateProgress) {
        if matches!(progress.stage, UpdateStage::Invalid) {
            return;
        }
        let pct = progress.processed.saturating_mul(100).checked_div(progress.total).map(|p| p.min(100));
        let stage_changed = self.last_stage != Some(progress.stage);
        let pct_changed = pct.is_some() && pct != self.last_pct;
        if stage_changed || pct_changed {
            self.last_stage = Some(progress.stage);
            self.last_pct = pct;
            match pct {
                Some(p) => println!("  {}: {p}% ({} / {} bytes)", progress.stage.label(), progress.processed, progress.total),
                None => println!("  {}...", progress.stage.label()),
            }
        }
    }
}

/// Formats one additional preview entry for terminal status output.
pub fn format_preview_line(preview: &AdditionalPreview) -> String {
    let kind = match preview.kind {
        PreviewKind::Image => "image".to_string(),
        PreviewKind::YouTubeVideo => "youtube".to_string(),
        PreviewKind::Other(code) => format!("other({code})"),
    };
    if !preview.original_file_name.is_empty() {
        format!("{kind}: {}", preview.original_file_name)
    } else if !preview.url_or_video_id.is_empty() {
        format!("{kind}: {}", preview.url_or_video_id)
    } else {
        kind
    }
}

/// Formats a Unix timestamp in seconds as `YYYY-MM-DD HH:MM:SS UTC` using
/// Howard Hinnant's civil-from-days formula.
pub fn format_unix_utc(secs: u32) -> String {
    let s = u64::from(secs);
    let days = (s / 86_400) as i64;
    let rem = s % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Normalizes a Workshop description and checks Steam's 8,000-byte CRLF limit.
pub fn normalize_description(raw: &str, name: &str) -> Result<String> {
    let normalized = raw.trim_end().replace("\r\n", "\n");
    let crlf_bytes = normalized.len() + normalized.bytes().filter(|&b| b == b'\n').count();
    if crlf_bytes > STEAM_DESCRIPTION_MAX_BYTES {
        return Err(format!("{name} is {crlf_bytes} UTF-8 bytes with CRLF (limit {STEAM_DESCRIPTION_MAX_BYTES})"));
    }
    Ok(normalized)
}

/// Parses `tags={ "Gameplay" "Utilities" ... }` from a Paradox `descriptor.mod`.
/// Returns an empty list when no `tags` block is present.
pub fn parse_descriptor_tags(descriptor: &str) -> Result<Vec<String>> {
    let mut in_tags = false;
    let mut tags = Vec::new();
    for raw in descriptor.lines() {
        let line = raw.split('#').next().unwrap_or("");
        let mut rest = if in_tags {
            line
        } else if let Some((_, after)) = line.split_once("tags") {
            let trimmed = after.trim_start();
            let Some(after_eq) = trimmed.strip_prefix('=') else { continue };
            let Some(after_brace) = after_eq.trim_start().strip_prefix('{') else { continue };
            in_tags = true;
            after_brace
        } else {
            continue;
        };
        let mut closed = false;
        if let Some((before_close, _)) = rest.split_once('}') {
            rest = before_close;
            closed = true;
        }
        while let Some((_, after_open)) = rest.split_once('"') {
            let Some((tag, tail)) = after_open.split_once('"') else {
                return Err("unterminated quote in descriptor.mod `tags`".into());
            };
            let tag = tag.trim();
            if !tag.is_empty() {
                tags.push(tag.to_string());
            }
            rest = tail;
        }
        if closed {
            break;
        }
    }
    Ok(tags)
}

/// Resolves one C function pointer export from `module`.
///
/// # Safety
/// `T` must be the exact `unsafe extern "C" fn(...)` signature exported as `name`.
unsafe fn resolve_fn<T: Copy>(module: HMODULE, name: &'static str) -> Result<T> {
    const { assert!(size_of::<T>() == size_of::<unsafe extern "system" fn() -> isize>()) };
    let cname = CString::new(name).map_err(|_| format!("invalid export name {name:?}"))?;
    // SAFETY: `module` is a loaded HMODULE and `cname` is NUL-terminated ASCII.
    let proc = unsafe { GetProcAddress(module, cname.as_ptr().cast()) };
    match proc {
        Some(f) => {
            // SAFETY: caller guarantees `T` matches the exported function signature and size is asserted above.
            Ok(unsafe { std::mem::transmute_copy(&f) })
        }
        None => Err(format!("export {name}")),
    }
}

fn load_api(module: HMODULE) -> Result<Api> {
    macro_rules! sym {
        ($name:literal) => {
            // SAFETY: every field in `Api` declares the exact flat C signature verified against EU4's steam_api64.dll.
            unsafe { resolve_fn(module, $name)? }
        };
    }

    Ok(Api {
        init: sym!("SteamAPI_Init"),
        is_steam_running: sym!("SteamAPI_IsSteamRunning"),
        shutdown: sym!("SteamAPI_Shutdown"),
        get_hsteam_pipe: sym!("SteamAPI_GetHSteamPipe"),
        manual_dispatch_init: sym!("SteamAPI_ManualDispatch_Init"),
        manual_dispatch_run_frame: sym!("SteamAPI_ManualDispatch_RunFrame"),
        manual_dispatch_get_next_callback: sym!("SteamAPI_ManualDispatch_GetNextCallback"),
        manual_dispatch_get_api_call_result: sym!("SteamAPI_ManualDispatch_GetAPICallResult"),
        manual_dispatch_free_last_callback: sym!("SteamAPI_ManualDispatch_FreeLastCallback"),
        steam_ugc_v016: sym!("SteamAPI_SteamUGC_v016"),
        steam_user_v021: sym!("SteamAPI_SteamUser_v021"),
        user_get_steam_id: sym!("SteamAPI_ISteamUser_GetSteamID"),
        ugc_create_item: sym!("SteamAPI_ISteamUGC_CreateItem"),
        ugc_start_item_update: sym!("SteamAPI_ISteamUGC_StartItemUpdate"),
        ugc_set_item_title: sym!("SteamAPI_ISteamUGC_SetItemTitle"),
        ugc_set_item_description: sym!("SteamAPI_ISteamUGC_SetItemDescription"),
        ugc_set_item_update_language: sym!("SteamAPI_ISteamUGC_SetItemUpdateLanguage"),
        ugc_set_item_visibility: sym!("SteamAPI_ISteamUGC_SetItemVisibility"),
        ugc_set_item_tags: sym!("SteamAPI_ISteamUGC_SetItemTags"),
        ugc_set_item_content: sym!("SteamAPI_ISteamUGC_SetItemContent"),
        ugc_set_item_preview: sym!("SteamAPI_ISteamUGC_SetItemPreview"),
        ugc_add_item_preview_file: sym!("SteamAPI_ISteamUGC_AddItemPreviewFile"),
        ugc_update_item_preview_file: sym!("SteamAPI_ISteamUGC_UpdateItemPreviewFile"),
        ugc_remove_item_preview: sym!("SteamAPI_ISteamUGC_RemoveItemPreview"),
        ugc_submit_item_update: sym!("SteamAPI_ISteamUGC_SubmitItemUpdate"),
        ugc_get_item_update_progress: sym!("SteamAPI_ISteamUGC_GetItemUpdateProgress"),
        ugc_add_dependency: sym!("SteamAPI_ISteamUGC_AddDependency"),
        ugc_remove_dependency: sym!("SteamAPI_ISteamUGC_RemoveDependency"),
        ugc_create_query_details: sym!("SteamAPI_ISteamUGC_CreateQueryUGCDetailsRequest"),
        ugc_set_return_additional_previews: sym!("SteamAPI_ISteamUGC_SetReturnAdditionalPreviews"),
        ugc_set_return_children: sym!("SteamAPI_ISteamUGC_SetReturnChildren"),
        ugc_set_return_long_description: sym!("SteamAPI_ISteamUGC_SetReturnLongDescription"),
        ugc_set_language: sym!("SteamAPI_ISteamUGC_SetLanguage"),
        ugc_send_query: sym!("SteamAPI_ISteamUGC_SendQueryUGCRequest"),
        ugc_get_query_result: sym!("SteamAPI_ISteamUGC_GetQueryUGCResult"),
        ugc_get_query_children: sym!("SteamAPI_ISteamUGC_GetQueryUGCChildren"),
        ugc_get_query_num_additional_previews: sym!("SteamAPI_ISteamUGC_GetQueryUGCNumAdditionalPreviews"),
        ugc_get_query_additional_preview: sym!("SteamAPI_ISteamUGC_GetQueryUGCAdditionalPreview"),
        ugc_release_query: sym!("SteamAPI_ISteamUGC_ReleaseQueryUGCRequest"),
    })
}

fn wide_nul(os: &OsStr) -> Vec<u16> {
    os.encode_wide().chain(std::iter::once(0)).collect()
}

fn to_cstring(text: &str, what: &str) -> Result<CString> {
    CString::new(text).map_err(|_| format!("{what} contains an interior NUL byte"))
}

/// Maps a Steam language name (or common alias such as `"korean"`) to the exact
/// Steamworks API language code accepted by `SetItemUpdateLanguage` /
/// `SetLanguage`. Unknown names are refused upfront so Steam cannot silently
/// fall back and overwrite the item's default English slot.
pub fn normalize_steam_language(lang: &str) -> Result<&'static str> {
    match lang.trim().to_ascii_lowercase().as_str() {
        "arabic" => Ok("arabic"),
        "bulgarian" => Ok("bulgarian"),
        "schinese" | "simp_chinese" | "zh-cn" => Ok("schinese"),
        "tchinese" | "trad_chinese" | "zh-tw" => Ok("tchinese"),
        "czech" => Ok("czech"),
        "danish" => Ok("danish"),
        "dutch" => Ok("dutch"),
        "english" | "en" => Ok("english"),
        "finnish" => Ok("finnish"),
        "french" | "fr" => Ok("french"),
        "german" | "de" => Ok("german"),
        "greek" => Ok("greek"),
        "hungarian" => Ok("hungarian"),
        "indonesian" => Ok("indonesian"),
        "italian" | "it" => Ok("italian"),
        "japanese" | "ja" => Ok("japanese"),
        "koreana" | "korean" | "ko" => Ok("koreana"),
        "norwegian" => Ok("norwegian"),
        "polish" | "pl" => Ok("polish"),
        "portuguese" | "pt" => Ok("portuguese"),
        "brazilian" | "pt-br" => Ok("brazilian"),
        "romanian" => Ok("romanian"),
        "russian" | "ru" => Ok("russian"),
        "spanish" | "es" => Ok("spanish"),
        "latam" => Ok("latam"),
        "swedish" => Ok("swedish"),
        "thai" => Ok("thai"),
        "turkish" | "tr" => Ok("turkish"),
        "ukrainian" | "uk" => Ok("ukrainian"),
        "vietnamese" | "vi" => Ok("vietnamese"),
        other => Err(format!("unknown Steam Workshop language {other:?} (use Steamworks API codes such as english, schinese, tchinese, japanese, koreana)")),
    }
}

fn check_preview_size(path: &Path) -> Result<()> {
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot read preview {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("preview {} is not a file", path.display()));
    }
    if meta.len() >= STEAM_PREVIEW_MAX_BYTES {
        return Err(format!(
            "preview {} is {} bytes ({:.1} KiB), which exceeds Steam's 1 MiB ({STEAM_PREVIEW_MAX_BYTES}-byte) preview limit",
            path.display(),
            meta.len(),
            meta.len() as f64 / 1024.0
        ));
    }
    Ok(())
}

fn path_to_cstring(path: &Path, what: &str) -> Result<CString> {
    let abs = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().map_err(|e| format!("cannot resolve current dir: {e}"))?.join(path) };
    let s = abs.to_str().ok_or_else(|| format!("{what} path is not valid UTF-8: {}", abs.display()))?;
    to_cstring(s, what)
}

fn read_c_bytes(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

pub fn format_eresult(code: i32) -> String {
    let name = match code {
        1 => "OK",
        2 => "Fail",
        3 => "NoConnection",
        8 => "InvalidParam",
        9 => "FileNotFound",
        10 => "Busy",
        15 => "AccessDenied",
        16 => "Timeout",
        20 => "ServiceUnavailable",
        21 => "NotLoggedOn",
        24 => "InsufficientPrivilege",
        25 => "LimitExceeded",
        29 => "DuplicateRequest",
        33 => "LockingFailed",
        44 => "RateLimitExceeded",
        _ => return format!("EResult({code})"),
    };
    format!("{name} (EResult {code})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn steamworks_v016_struct_layouts_match_windows_x64_abi() {
        assert_eq!(size_of::<CallbackMsg>(), 24);
        assert_eq!(size_of::<SteamApiCallCompleted>(), 16);
        assert_eq!(size_of::<UgcQueryCompleted>(), 280);
        assert_eq!(size_of::<CreateItemResult>(), 24);
        assert_eq!(size_of::<SubmitItemUpdateResult>(), 16);
        assert_eq!(size_of::<DependencyResult>(), 24);
        assert_eq!(size_of::<SteamParamStringArray>(), 16);
        assert_eq!(size_of::<RawSteamUgcDetails>(), 9776);
        assert_eq!(offset_of!(RawSteamUgcDetails, title), 24);
        assert_eq!(offset_of!(RawSteamUgcDetails, description), 153);
        assert_eq!(offset_of!(RawSteamUgcDetails, steam_id_owner), 8160);
        assert_eq!(offset_of!(RawSteamUgcDetails, time_created), 8168);
        assert_eq!(offset_of!(RawSteamUgcDetails, time_updated), 8172);
        assert_eq!(offset_of!(RawSteamUgcDetails, visibility), 8180);
        assert_eq!(offset_of!(RawSteamUgcDetails, tags), 8187);
        assert_eq!(offset_of!(RawSteamUgcDetails, file), 9216);
        assert_eq!(offset_of!(RawSteamUgcDetails, file_name), 9232);
        assert_eq!(offset_of!(RawSteamUgcDetails, url), 9500);
        assert_eq!(offset_of!(RawSteamUgcDetails, votes_up), 9756);
        assert_eq!(offset_of!(RawSteamUgcDetails, num_children), 9768);
    }

    #[test]
    fn preview_plan_replaces_adds_and_removes_images_without_touching_videos() {
        let p = |name: &str| PathBuf::from(name);
        let img = |index: u32| AdditionalPreview { index, kind: PreviewKind::Image, url_or_video_id: String::new(), original_file_name: String::new() };
        let vid = |index: u32| AdditionalPreview { index, kind: PreviewKind::YouTubeVideo, url_or_video_id: "abc".into(), original_file_name: String::new() };

        assert_eq!(plan_preview_ops(&[], &[p("a.png"), p("b.png")]), vec![PreviewOp::Add { path: p("a.png") }, PreviewOp::Add { path: p("b.png") }]);

        let existing = [img(0), vid(1), img(2)];
        assert_eq!(
            plan_preview_ops(&existing, &[p("1.png"), p("2.png"), p("3.png")]),
            vec![
                PreviewOp::Remove { index: 2 },
                PreviewOp::Remove { index: 0 },
                PreviewOp::Add { path: p("1.png") },
                PreviewOp::Add { path: p("2.png") },
                PreviewOp::Add { path: p("3.png") },
            ]
        );

        let existing = [img(0), vid(1), img(2), img(3)];
        assert_eq!(
            plan_preview_ops(&existing, &[p("only.png")]),
            vec![PreviewOp::Remove { index: 3 }, PreviewOp::Remove { index: 2 }, PreviewOp::Remove { index: 0 }, PreviewOp::Add { path: p("only.png") }]
        );
    }

    #[test]
    fn dependency_plan_adds_missing_removes_extra_and_deduplicates() {
        assert_eq!(plan_dependency_ops(&[10, 20], &[20, 30, 30, 0]), (vec![30], vec![10]));
        assert_eq!(plan_dependency_ops(&[10, 20], &[]), (vec![], vec![10, 20]));
        assert_eq!(plan_dependency_ops(&[], &[10, 20]), (vec![10, 20], vec![]));
    }

    #[test]
    fn parses_visibility_and_formats_utc() {
        assert_eq!(Visibility::parse("public").unwrap(), Visibility::Public);
        assert_eq!(Visibility::parse("friends").unwrap(), Visibility::FriendsOnly);
        assert_eq!(Visibility::parse("private").unwrap(), Visibility::Private);
        assert_eq!(Visibility::parse("unlisted").unwrap(), Visibility::Unlisted);
        assert!(Visibility::parse("hidden").is_err());

        assert_eq!(format_unix_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(format_unix_utc(1_796_040_000), "2026-11-30 12:00:00 UTC");

        assert_eq!(normalize_steam_language("english").unwrap(), "english");
        assert_eq!(normalize_steam_language("korean").unwrap(), "koreana");
        assert_eq!(normalize_steam_language("koreana").unwrap(), "koreana");
        assert_eq!(normalize_steam_language("schinese").unwrap(), "schinese");
        assert!(normalize_steam_language("klingon").is_err());
    }
}
