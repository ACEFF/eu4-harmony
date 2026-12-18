//! The game's GUI objects: elements, windows, the army panel, the main menu,
//! edit boxes and their editors, the GUI manager, and the diplomatic message
//! icons and the dialogs they open (docs/game/interface/interface-bindings.md,
//! text-input.md, questions-and-offers.md).
use super::{application, campaign, Application, BitmapFont, DiplomaticAction, Unit};
use crate::{
    layout::{InlineArray, NativeObject, NativeString, PtrList, StructVec, ValVec},
    memory::Memory,
    points::Point,
};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_macros::native_object;

/// Globals, by RVA.
pub mod globals {
    /// The GUI manager ([`super::GuiManager`]).
    pub const MANAGER: usize = 0x23494f0;
    /// A different camera suppresses the ordinary scene's input preparation.
    pub const OTHER_CAMERA: usize = 0x233ff4f;
    /// The object whose floats at [`super::GuiScale::ACROSS`] and
    /// [`super::GuiScale::DOWN`] scale GUI units to window pixels.
    pub const SCALE: usize = 0x23494b8;
}

/// Classes, by vtable RVA.
pub mod classes {
    pub const BUTTON: usize = 0x1d58218;
    /// What a window builds the button its definition names by `backGround`
    /// as: a button of its own input (`+0x48`, `0x1571570`) with a button's
    /// enable method and state.
    pub const BACKGROUND: usize = 0x1d954b0;
    pub const TEXT_BOX: usize = 0x1d8fd10;
    /// A text box's graphical node (`0x15f3b40`), which tracks truncation and
    /// hit-test geometry.
    pub const TEXT_RENDERER: usize = 0x1da1d40;
    /// A button's click signal.
    pub const SIGNAL: usize = 0x1d581f8;
    /// What a signal calls: a [`super::GuiCallback`].
    pub const CALLBACK: usize = 0x1cb80c8;
    /// A window built from a `windowType`, and the interface it keeps at
    /// [`super::GuiWindow::GUI`].
    pub const WINDOW: usize = 0x1d926b0;
    pub const WINDOW_GUI: usize = 0x1d929d0;
    pub const ARMY_PANEL: usize = 0x1d87088;
    pub const MAIN_MENU: usize = 0x1d5a8c8;
    pub const MAIN_MENU_FIRST_PAGE: usize = 0x1d5bf10;
    pub const EDIT_BOX: usize = 0x1d91358;
    /// An edit box's keyboard listener, at [`super::GuiEditBox::LISTENER`].
    pub const EDIT_BOX_LISTENER: usize = 0x1d917d8;
    pub const EDITOR: usize = 0x1d915c0;
    /// A sprite type ([`super::SpriteType`]).
    pub const SPRITE_TYPE: usize = 0x1d9cf40;
}

native_object! {
    /// GUI-units-to-window-pixels scale holder (`globals::SCALE`).
    pub struct GuiScale {
        /// Horizontal scale (`f32`, window pixels per GUI unit).
        across: f32 @ 0x4e0,
        /// Vertical scale (`f32`, window pixels per GUI unit).
        down: f32 @ 0x4e4,
    }
}

impl GuiScale {
    /// Reads the live scale singleton from [`globals::SCALE`].
    #[inline]
    pub fn current(m: &Memory) -> Result<Option<Self>> {
        Ok(Self::from_addr(m.ptr(m.at(globals::SCALE))?))
    }
}

native_object! {
    /// The GUI manager (`CGui`, at [`globals::MANAGER`]).
    pub struct GuiManager {
        /// Scene in which windows are drawn ([`GuiScene`]).
        scene: Option<GuiScene> @ 0xc0,
        /// Keyboard listener holding focus (an edit box's [`GuiEditBox::LISTENER`], or null).
        /// The game may leave it set after the box lets go, so check [`GuiEditBox::FOCUSED`] too.
        focused_listener: usize @ 0x210,
    }
}

impl GuiManager {
    /// Vtable offset of the method building a window from its definition (`functions::CREATE_WINDOW`).
    pub const CREATE_WINDOW: usize = 0x48;

    /// Reads the live GUI manager singleton from [`globals::MANAGER`].
    #[inline]
    pub fn current(m: &Memory) -> Result<Option<Self>> {
        Ok(Self::from_addr(m.ptr(m.at(globals::MANAGER))?))
    }
}

native_object! {
    /// The GUI scene (`GuiManager::SCENE`).
    pub struct GuiScene {
        /// Current frame's prepared GUI draw-order node vector (`std::vector<Node*>`).
        sub draw_list: ValVec<usize> @ 0x298,
        /// Screen width and height in GUI units (`[i32; 2]`).
        sub size: InlineArray<i32, 2> @ 0x490,
        /// Client cursor pixels to GUI units, horizontal (`f32`, `0x14debe0`).
        cursor_scale_x: f32 @ 0x4d8,
        /// Client cursor pixels to GUI units, vertical (`f32`, `0x14debe0`).
        cursor_scale_y: f32 @ 0x4dc,
        /// GUI units to scissor-clip pixels, horizontal (`f32`, `0x14dda50`).
        clip_scale_x: f32 @ 0x4e0,
        /// GUI units to scissor-clip pixels, vertical (`f32`, `0x14dda50`).
        clip_scale_y: f32 @ 0x4e4,
    }
}

impl GuiScene {
    /// Start of the first GUI scene's prepared draw/hit/owner list rebuild in
    /// `0x14dd010`, immediately after `functions::SETUP_RENDER_STATE`.
    pub const FIRST_SCENE_WALK_START: usize = 0x14dd051;
}

native_object! {
    /// One entry in [`GuiElement::ANIMATIONS`] (`0x10` bytes).
    pub struct GuiElementAnimation (size = 0x10) {
        /// Animation pointer.
        animation: usize @ 0x00,
        /// Nonzero when the element deletes the animation on teardown.
        owned: bool @ 0x08,
    }
}

native_object! {
    /// Base fields shared by GUI buttons, icons, and text boxes (`CGuiObject`).
    pub struct GuiElement {
        /// Animations attached to this element (`std::vector<GuiElementAnimation>`).
        sub animations: StructVec<GuiElementAnimation> @ 0x90,
        /// Nonzero once the element is marked dead.
        dead: bool @ 0xc4,
        /// Nonzero while the element is visible.
        visible: bool @ 0xc5,
    }
}

impl GuiElement {
    /// Vtable offset of the mouse input handler (takes [`MouseInput`]).
    pub const INPUT: usize = 0x48;
    /// Vtable offset of enable (`(element, bool)`).
    pub const ENABLE: usize = 0x80;
    /// Vtable offset of show.
    pub const SHOW: usize = 0x88;
    /// Vtable offset of hide.
    pub const HIDE: usize = 0x90;
    /// Vtable offset of resolved place (`(element, out i64)`).
    pub const PLACED: usize = 0x98;
    /// Vtable offset returning the element name (`std::string*`).
    pub const NAME: usize = 0xa0;
    /// Vtable offset setting frame index (`i32`, 1-based) or progress bar value (`0..=100`).
    pub const FRAME: usize = 0xa8;
    /// Vtable offset setting flag country index (`i32`).
    pub const INDEX: usize = 0x1b0;
    /// Vtable offset setting oriented place (`i64`, `x | (y << 32)`).
    pub const PLACE: usize = 0x288;
}

native_object! {
    /// A click signal (`classes::SIGNAL`): callbacks subscribed to a button.
    pub struct GuiSignal {
        /// Embedded doubly-linked listener list (`crate::objects::list`, `0x18` bytes).
        sub listeners: PtrList<GuiCallback> @ 0x08,
        /// Pointer immediately after the listeners list (null on every bound button signal).
        after_listeners: usize @ 0x20,
    }
}

impl GuiSignal {
    /// Vtable offset of subscribe (`(signal, callback)`).
    pub const SUBSCRIBE: usize = 0x08;
    /// Vtable offset of unsubscribe (`(signal, callback)`).
    pub const UNSUBSCRIBE: usize = 0x10;
}

native_object! {
    /// A GUI button (`classes::BUTTON`).
    pub struct GuiButton {
        /// Embedded click signal ([`GuiSignal`]).
        sub signal: GuiSignal @ 0xc8,
        /// Nonzero when the button reports right clicks.
        right_click: bool @ 0x161,
        /// Nonzero when the button reports double clicks.
        double_click: bool @ 0x162,
    }
}

impl GuiButton {
    /// Vtable offset of enabling/disabling double-click reporting.
    pub const SET_DOUBLE_CLICK: usize = 0x160;
    /// Vtable offset of enabling/disabling right-click reporting.
    pub const SET_RIGHT_CLICK: usize = 0x170;
    /// Vtable offset setting a flag button's country (`(button, &tag, 1, 0)`).
    pub const SET_COUNTRY: usize = 0x218;
}

native_object! {
    /// Mouse input event passed to [`GuiElement::INPUT`].
    pub struct MouseInput {
        /// Event kind (`u32`: [`Self::PRESSED`], [`Self::DOUBLE`], etc.).
        mut kind: u32 @ 0x14,
        /// Mouse button ID (`u32`: [`Self::RIGHT`] for right button).
        button: u32 @ 0x18,
        /// Input device ID (`u32`: [`Self::MOUSE`] for mouse).
        device: u32 @ 0x50,
    }
}

impl MouseInput {
    pub const PRESSED: u32 = 3;
    pub const DOUBLE: u32 = 5;
    /// Right mouse button.
    pub const RIGHT: u32 = 2;
    /// Mouse input device.
    pub const MOUSE: u32 = 0;
}

native_object! {
    /// Callback object invoked by a [`GuiSignal`] (`0x78` bytes, `classes::CALLBACK`).
    pub struct GuiCallback (size = 0x78) {
        /// Context pointer forwarded to callback functions.
        context: usize @ 0x08,
        /// Function pointer invoked on left click (and double click when [`Self::DOUBLE_CLICKED`] is null).
        clicked: usize @ 0x40,
        /// Function pointer invoked on right click.
        right_click: usize @ 0x48,
        /// Function pointer invoked on double click.
        double_clicked: usize @ 0x50,
    }
}

impl GuiCallback {
    /// Vtable offset of the left-click method.
    pub const CLICKED_METHOD: usize = 0x10;
    /// Vtable offset of the double-click method.
    pub const DOUBLE_CLICK_METHOD: usize = 0x58;
    /// Vtable offset of the right-click method.
    pub const RIGHT: usize = 0x68;
}

/// The game's input: an object that records SDL's events and one that the
/// characters typed are posted to, by vtable offset of their methods
/// (docs/game/interface/text-input.md §1).
pub mod events {
    pub const RECORD: usize = 0x20;
    pub const POST: usize = 0x18;
}

native_object! {
    /// One entry in [`GuiWindow::SUBWINDOWS`] (`0x28` bytes).
    pub struct SubwindowEntry (size = 0x28) {
        /// Subwindow name (`std::string`).
        sub name: NativeString @ 0x00,
        /// Subwindow pointer (`GuiWindow*`).
        window: Option<GuiWindow> @ 0x20,
    }
}

native_object! {
    /// A GUI window (`classes::WINDOW`).
    pub struct GuiWindow {
        /// Embedded `classes::WINDOW_GUI` interface.
        addr gui @ 0x30,
        /// Nonzero once killed by `WINDOW_KILL`.
        dead: bool @ 0xf4,
        /// Nonzero while the window is open.
        open: bool @ 0xf5,
        /// Background button (`backGround` in `.gui`), or null when none.
        background: Option<GuiButton> @ 0x520,
        /// Window position `[x, y]` in GUI units from screen top-left (`[i32; 2]`).
        sub position: InlineArray<i32, 2> @ 0x598,
        /// Subwindow table (`std::vector<SubwindowEntry>`).
        sub subwindows: StructVec<SubwindowEntry> @ 0x958,
    }
}

impl GuiWindow {
    /// Offset of `subwindows` vector end pointer (`Self::SUBWINDOWS + 8`).
    pub const SUBWINDOWS_END: usize = Self::SUBWINDOWS + 8;

    /// Vtable offset setting window position (`i64`, `x | (y << 32)`).
    pub const SET_POSITION: usize = 0x30;
    /// Vtable offset finding a button by NUL-terminated name.
    pub const FIND_BUTTON: usize = 0x68;
    /// Vtable offset finding a text box by NUL-terminated name.
    pub const FIND_TEXT: usize = 0x98;
    /// Vtable offset finding an edit box by NUL-terminated name.
    pub const FIND_EDIT_BOX: usize = 0xb8;
    /// Vtable offset finding an icon by NUL-terminated name.
    pub const FIND_ICON: usize = 0xc8;
    /// Vtable offset starting window teardown.
    pub const KILL: usize = 0x130;
    /// Vtable offset finding a [`GuiListBox`] by `std::string*` name.
    pub const FIND_LIST_BOX: usize = 0x1a8;
    /// Vtable offset finding a subwindow by `std::string*` name.
    pub const FIND_WINDOW: usize = 0x1c0;
}

/// A window's interface, [`classes::WINDOW_GUI`], at [`GuiWindow::GUI`]: its
/// methods that show and hide the window, by vtable offset.
pub mod window_gui {
    pub const SHOW: usize = 0x88;
    pub const HIDE: usize = 0x90;
}

native_object! {
    /// A list box inside a window.
    pub struct GuiListBox {
        /// Embedded visual element interface (`Self::ELEMENT_CLASS`).
        addr element @ 0x08,
    }
}

impl GuiListBox {
    /// Vtable RVA of the embedded visual element interface at [`Self::ELEMENT`].
    pub const ELEMENT_CLASS: usize = 0x1d90fd8;
    /// RVA of the visual interface show thunk (`sub rcx, 8; jmp ...`).
    pub const SHOW: usize = 0x1533224;
    /// RVA of the visual interface hide thunk (`sub rcx, 8; jmp ...`).
    pub const HIDE: usize = 0x153320c;

    /// Vtable offset adding a [`GuiListEntry`] row (`(list, entry, layout)`).
    pub const ADD: usize = 0x20;
    /// Vtable offset returning the first linked-list node of entries (`entry` at `+0`, `next` at `+0x10`).
    pub const ENTRIES: usize = 0x58;
    /// Vtable offset deleting every row (`(list)`).
    pub const CLEAR: usize = 0xb8;
}

native_object! {
    /// One row owned by a [`GuiListBox`] (`0x50` bytes of game heap).
    pub struct GuiListEntry (size = 0x50) {
        /// Window built for this row (`GuiWindow*`).
        window: Option<GuiWindow> @ 0x40,
    }
}

native_object! {
    /// The selected-army panel (`classes::ARMY_PANEL`).
    pub struct ArmyPanel {
        /// Embedded second interface passed to rebuild (`panel + 0x10`).
        addr interface @ 0x10,
        /// Panel window (`GuiWindow*`).
        window: Option<GuiWindow> @ 0x38,
        /// Army currently displayed (`Unit*`).
        army: Option<Unit> @ 0x40,
    }
}

impl ArmyPanel {
    /// Vtable offset returning the selected army.
    pub const SELECTED_ARMY: usize = 0x08;
}

native_object! {
    /// Main menu page 0 (`classes::MAIN_MENU_FIRST_PAGE`).
    pub struct MainMenuFirstPage {
        /// Root `mainmenu` window (`GuiWindow*`).
        window: Option<GuiWindow> @ 0x20,
    }
}

native_object! {
    /// The main menu idler (`classes::MAIN_MENU`).
    pub struct MainMenu {
        /// The application pointer, as every idler keeps it.
        application: Option<Application> @ application::idler::APPLICATION,
        /// Nonzero once the start of a game was accepted (its start command ran).
        mut launch_accepted: bool @ 0x714,
        /// Nonzero when the game will start on the main menu's next frame.
        launch: bool @ 0x715,
        /// Array of page interface pointers indexed by page number.
        pages: usize @ 0x8e8,
        /// Active page index (`u32`: [`Self::FIRST_PAGE`], [`Self::SETUP_PAGE`], etc.).
        page: u32 @ 0x900,
        /// Nonzero when entering single-player setup to continue a save.
        mut continuing: bool @ 0x910,
    }
}

impl MainMenu {
    /// Page 0 (title screen).
    pub const FIRST_PAGE: u32 = 0;
    /// Page 3 (single-player setup, [`super::GameSetup`]).
    pub const SETUP_PAGE: u32 = 3;

    /// Reads the page interface pointer at slot `page` in [`Self::PAGES`].
    #[inline]
    pub fn page_interface(self, m: &Memory, page: u32) -> Result<usize> {
        let base = self.pages(m)?;
        let addr = (page as usize).checked_mul(8).and_then(|off| base.checked_add(off)).ok_or_else(|| "main menu page address overflow".to_string())?;
        m.ptr(addr)
    }
}

native_object! {
    /// A text box (`classes::TEXT_BOX`).
    pub struct GuiTextBox {
        /// Graphical text renderer node (`GuiTextRenderer*`).
        renderer: Option<GuiTextRenderer> @ 0x118,
        /// Full un-truncated text (`std::string`).
        sub text: NativeString @ 0x170,
        /// Scrollbar element pointer (null when non-scrolling).
        scrollbar: usize @ 0x1a0,
        /// Owned animation pointer (present in [`GuiElement::ANIMATIONS`] only while playing).
        animation: usize @ 0x210,
    }
}

native_object! {
    /// A text box's graphical node (`classes::TEXT_RENDERER`).
    pub struct GuiTextRenderer {
        /// Accumulated scene transform X translation (`f32`, `0x14dd010`/`0x15f44e0`).
        world_tx: f32 @ 0xdc,
        /// Accumulated scene transform Y translation (`f32`, `0x14dd010`/`0x15f44e0`).
        world_ty: f32 @ 0xe0,
        /// Owning GUI element pointer (for a text box, its `classes::TEXT_BOX`).
        owner: Option<GuiElement> @ 0x118,
        /// Active scissor clip box `[left, top, right, bottom]` in clip pixels (`[i16; 4]`).
        sub clip_rect: InlineArray<i16, 4> @ 0x128,
        /// Nonzero when [`Self::CLIP_RECT`] clips hits and drawing.
        clip_enabled: bool @ 0x130,
        /// Oriented local position `[x, y]` (`[i32; 2]`).
        sub pos: InlineArray<i32, 2> @ 0x220,
        /// Box `maxWidth` in GUI units (`i32`).
        width: i32 @ 0x238,
        /// Box `maxHeight` in GUI units (`i32`).
        height: i32 @ 0x23c,
        /// Orientation enum (`0..=8`, `u32`, `0x152dce0`).
        orientation: u32 @ 0x240,
        /// Parent reference size `[width, height]` used by orientation resolution (`[i32; 2]`).
        sub parent_size: InlineArray<i32, 2> @ 0x24c,
        /// Nonzero when hits pass through (`alwaystransparent = yes`).
        transparent: bool @ 0x270,
        /// Set to `1` by `0x159f510` when `0x15f42c0` ellipsizes text (`...`).
        truncated: bool @ 0x281,
    }
}

native_object! {
    /// A texture's transparency hit-test mask (`std::vector<bool>`).
    pub struct TransparencyMask {
        /// Backing word vector (`std::vector<u32>`: begin@0, end@8, capacity@0x10).
        sub words: ValVec<u32> @ 0x00,
        /// Logical length in bits (`usize`).
        mut bits: usize @ 0x18,
    }
}

impl TransparencyMask {
    /// Capacity pointer offset inside [`Self::WORDS`] (`0x10`).
    pub const CAPACITY: usize = Self::WORDS + 0x10;
}

native_object! {
    /// A sprite type defined in `.gfx` files (`classes::SPRITE_TYPE`, `spritetype.cpp`).
    pub struct SpriteType {
        /// Sprite name (`GFX_...`, `std::string`).
        sub name: NativeString @ 0x10,
        /// Nonzero while its graphics group has loaded it (`group` u32 sits at `+0x40`).
        mut loaded: bool @ 0x44,
        /// Texture ID (`i32`, `-1` while unloaded).
        texture: i32 @ 0x258,
        /// Number of currently shown sprites referencing this type (`u32`).
        shown: u32 @ 0x288,
        /// Nonzero when loaded lazily on first shown sprite and unloaded on last hide.
        lazy: bool @ 0x28c,
    }
}

impl SpriteType {
    /// Vtable offset of the group unload method (`functions::SPRITE_TYPE_UNLOAD`).
    pub const UNLOAD: usize = 0x48;

    /// Reads the unload method pointer from this sprite type's vtable without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `CSpriteType`.
    #[inline(always)]
    pub unsafe fn unload_fn_raw(self) -> Option<usize> {
        unsafe { self.vslot_raw(Self::UNLOAD) }
    }
}

native_object! {
    /// Holder of pending diplomatic message icons (`InGameIdler::MESSAGE_ICON_HOLDER`).
    pub struct MessageIconHolder {
        /// Embedded doubly-linked list (`crate::objects::list`) of [`MessageIcon`] pointers.
        sub icons: PtrList<MessageIcon> @ 0x4c78,
    }
}

native_object! {
    /// A diplomatic message icon shown until clicked to open its [`GuiDialog`].
    pub struct MessageIcon {
        /// Dialog opened when clicked (null once opened).
        dialog: Option<GuiDialog> @ 0x20,
        /// Nonzero once finished and ready to be removed.
        mut done: bool @ 0x140,
    }
}

native_object! {
    /// Base dialog with agree and decline buttons.
    pub struct GuiDialog {
        /// Dialog window (`GuiWindow*`).
        window: Option<GuiWindow> @ 0x08,
        /// Nonzero once answered and closing.
        mut done: bool @ 0x114,
    }
}

impl GuiDialog {
    /// Vtable offset invoked by the agree button.
    pub const ACCEPT: usize = 0x50;
    /// Vtable offset invoked by the decline button.
    pub const DECLINE: usize = 0x58;
    /// Vtable offset answering whether the dialog is still valid to answer (`u8`).
    pub const VALID: usize = 0x60;

    /// Calls the dialog's `VALID` vtable slot, returning whether it still accepts an answer.
    #[inline]
    pub fn is_valid(self, m: &Memory) -> Result<bool> {
        Ok(m.call(self.vslot(m, Self::VALID)?, &[self.addr()])? as u8 != 0)
    }

    /// Calls the dialog's `ACCEPT` or `DECLINE` vtable slot.
    #[inline]
    pub fn answer(self, m: &Memory, accept: bool) -> Result<()> {
        let method = self.vslot(m, if accept { Self::ACCEPT } else { Self::DECLINE })?;
        m.call(method, &[self.addr()])?;
        Ok(())
    }
}

native_object! {
    /// A diplomacy offer dialog (subclass of [`GuiDialog`]).
    ///
    /// Identified by its embedded callback mark (`classes::CALLBACK`, `self`,
    /// `functions::DIPLOMACY_POPUP`); those about a diplomatic action accept
    /// with `functions::ACTION_DIALOG_ACCEPT`.
    pub struct DiplomacyDialog {
        /// Callback mark vtable (`classes::CALLBACK`).
        mark: usize @ 0x1c0,
        /// Callback mark context (equals dialog address).
        mark_context: usize @ 0x1c8,
        /// Callback mark function (`functions::DIPLOMACY_POPUP`).
        mark_function: usize @ 0x1d0,
        /// Owned copy of the diplomatic action ([`DiplomaticAction`]).
        action: Option<DiplomaticAction> @ 0x238,
    }
}

impl DiplomacyDialog {
    /// Months after [`DiplomaticAction::MADE`] during which the offer remains answerable.
    pub const ANSWER_MONTHS: usize = 2;
}

native_object! {
    /// Text editor embedded inside a [`GuiEditBox`] (`classes::EDITOR`).
    pub struct GuiEditor {
        /// Text buffer (`std::string`).
        sub text: NativeString @ 0x30,
        /// Caret byte column within its line (`u16`).
        mut column: u16 @ 0x54,
        /// Caret line index (`u16`).
        mut line: u16 @ 0x56,
        /// Inner drawing width minus border (`u16`).
        width: u16 @ 0x68,
        /// Inner drawing height minus border (`u16`).
        height: u16 @ 0x6a,
        /// Selection anchor byte column (`u16`).
        selection_column: u16 @ 0x92,
        /// Selection anchor line index (`u16`).
        selection_line: u16 @ 0x94,
        /// Font used for measuring and drawing ([`BitmapFont`]).
        font: Option<BitmapFont> @ 0x98,
        /// Cached caret pixel offset (packed `x` low16 | `y` high16).
        mut caret_offset_cache: u32 @ 0xa2,
        /// Cached selection pixel offset (packed `x` low16 | `y` high16).
        mut selection_offset_cache: u32 @ 0xa6,
        /// Cache key `(col, line)` for [`Self::CARET_OFFSET_CACHE`].
        mut caret_cache_key: u32 @ 0xaa,
        /// Cache key `(col, line)` for [`Self::SELECTION_OFFSET_CACHE`].
        mut selection_cache_key: u32 @ 0xae,
        /// Nonzero when Enter inserts a newline.
        newline_on_enter: bool @ 0xd8,
        /// Nonzero for multiline layout.
        multiline: bool @ 0xd9,
        /// Nonzero when width wrapping is disabled.
        mut no_wrap: bool @ 0xda,
        /// Maximum line count (`i32`, `-1` for unlimited).
        max_lines: i32 @ 0xdc,
        /// Nonzero when font formatting codes are parsed during width measurement.
        formatting: bool @ 0xe4,
    }
}

impl GuiEditor {
    /// Vtable offset selecting one character left.
    pub const SELECT_LEFT: usize = 0xd0;
    /// Vtable offset selecting one character right.
    pub const SELECT_RIGHT: usize = 0xe0;
    /// Vtable offset invoked after caret movement.
    pub const CARET_MOVED: usize = 0x208;
}

native_object! {
    /// Object pointed to by [`GuiEditBox::SHIFT_HOLDER`] holding the caret shift.
    pub struct EditBoxShiftHolder {
        /// `[x, y]` caret shift in GUI units (`[i32; 2]`).
        sub shift: InlineArray<i32, 2> @ 0x32604,
    }
}

native_object! {
    /// An edit box (`classes::EDIT_BOX`).
    pub struct GuiEditBox {
        /// Embedded text editor ([`GuiEditor`]).
        sub editor: GuiEditor @ 0xc8,
        /// Embedded keyboard listener interface (`classes::EDIT_BOX_LISTENER`).
        addr listener @ 0x1d0,
        /// Pointer to object holding the caret shift ([`EditBoxShiftHolder`]).
        shift_holder: Option<EditBoxShiftHolder> @ 0x1e0,
        /// Text drawing node (`CTextBoxRenderer` or standalone text node).
        text_node: usize @ 0x1e8,
        /// Caret sprite pointer.
        caret_sprite: usize @ 0x1f0,
        /// Texture name argument passed to [`Self::TEXT_NODE_SET_TEXT`] (`std::string`).
        sub texture_name: NativeString @ 0x200,
        /// Font name argument passed to [`Self::TEXT_NODE_SET_TEXT`] (`std::string`).
        sub font_name: NativeString @ 0x220,
        /// Inner horizontal caret inset (`i32`, second entry of [`Self::INSET_X`]).
        inset_x_inner: i32 @ 0x240,
        /// Inner vertical caret inset (`i32`, second entry of [`Self::INSET_Y`]).
        inset_y_inner: i32 @ 0x244,
        /// Text box X size argument passed to [`Self::TEXT_NODE_SET_TEXT`] (`i32`).
        text_size_x: i32 @ 0x258,
        /// Text box Y size argument passed to [`Self::TEXT_NODE_SET_TEXT`] (`i32`).
        text_size_y: i32 @ 0x25c,
        /// Nonzero while the edit box has keyboard focus.
        focused: bool @ 0x260,
        /// Nonzero when masking characters with `*`.
        password: bool @ 0x262,
        /// Outer horizontal caret inset (`i32`, first entry of [`Self::INSET_X`]).
        inset_x_outer: i32 @ 0x28c,
        /// Outer vertical caret inset (`i32`, first entry of [`Self::INSET_Y`]).
        inset_y_outer: i32 @ 0x290,
        /// Length field of custom mask string (`0` for ordinary boxes).
        mask_len: usize @ 0x2d0,
        /// Length field of masked-text string (`0` for ordinary boxes).
        masked_text_len: usize @ 0x2f0,
    }
}

impl GuiEditBox {
    /// Pair of horizontal caret insets summed by `UpdateCaret`.
    pub const INSET_X: [usize; 2] = [Self::INSET_X_OUTER, Self::INSET_X_INNER];
    /// Pair of vertical caret insets summed by `UpdateCaret`.
    pub const INSET_Y: [usize; 2] = [Self::INSET_Y_OUTER, Self::INSET_Y_INNER];

    /// Vtable offset releasing keyboard focus.
    pub const BLUR: usize = 0xc0;
    /// Vtable offset reading screen place `(x, y)`.
    pub const PLACE: usize = 0xd8;
    /// Vtable offset on [`Self::TEXT_NODE`] updating displayed string.
    pub const TEXT_NODE_SET_TEXT: usize = 0x1b8;
}

/// The functions the methods above are, by RVA.
pub mod functions {
    use crate::points::GameFunction;

    pub const FIND_BUTTON: GameFunction<2> = GameFunction::at(0x1548700);
    pub const FIND_TEXT: GameFunction<2> = GameFunction::at(0x1548d30);
    pub const FIND_EDIT_BOX: GameFunction<2> = GameFunction::at(0x1549070);
    pub const FIND_ICON: GameFunction<2> = GameFunction::at(0x15492e0);
    pub const ELEMENT_NAME: GameFunction<1> = GameFunction::at(0xfbf480);
    /// `(window + GuiWindow::GUI)`: reads an ordinary window's instance or
    /// definition name (`std::string*`, slot [`super::GuiElement::NAME`] on
    /// [`super::classes::WINDOW_GUI`]).
    pub const WINDOW_NAME: GameFunction<1> = GameFunction::at(0x154ad60);
    pub const CLICKED: usize = 0x836570;
    pub const DOUBLE_CLICKED: usize = 0x836590;
    pub const RIGHT_CLICK: usize = 0x836530;
    pub const SELECTED_ARMY: usize = 0x129270;
    pub const EDIT_BOX_SHOW: usize = 0x1534030;
    pub const EDIT_BOX_HIDE: usize = 0x15340a0;
    pub const EDIT_BOX_BLUR: usize = 0x15353f0;
    pub const EDIT_BOX_PLACE: usize = 0x15357a0;
    pub const EDITOR_SELECT_LEFT: usize = 0x1538560;
    pub const EDITOR_SELECT_RIGHT: usize = 0x1538670;
    pub const EDITOR_CARET_MOVED: usize = 0x1535950;
    /// What a diplomacy dialog's popup button calls, kept in its
    /// [`super::DiplomacyDialog::MARK_FUNCTION`].
    pub const DIPLOMACY_POPUP: usize = 0x1079f90;
    /// The accept method ([`super::GuiDialog::ACCEPT`]) of a diplomacy dialog
    /// about a diplomatic action: it sends the action's answer.
    pub const ACTION_DIALOG_ACCEPT: usize = 0x1066a40;
    /// Adds months to a date: `(&date, months)`.
    pub const ADD_MONTHS: GameFunction<2> = GameFunction::at(0x14c8030);
    /// Takes a listener off a signal: `(signal, wrapper)`.
    pub const UNSUBSCRIBE: GameFunction<2> = GameFunction::at(0xfbe370);
    /// Extension windows (docs/game/interface/extension-windows.md,
    /// window-elements.md): reading an interface file again
    /// `(manager, std::string* path)`, which replaces the definitions of the
    /// same names; building a window from its definition
    /// `(manager, std::string* name)`; a window's interface's show and hide;
    /// a window's place; a window's list box by name `(window, std::string*)`.
    pub const READ_DEFINITIONS: GameFunction<2> = GameFunction::at(0x14eb7d0);
    pub const CREATE_WINDOW: GameFunction<2> = GameFunction::at(0x14e9030);
    pub const WINDOW_SHOW: usize = 0x1547d90;
    pub const WINDOW_HIDE: usize = 0x1547b00;
    pub const SET_POSITION: GameFunction<2> = GameFunction::at(0x15472e0);
    pub const FIND_LIST_BOX: GameFunction<2> = GameFunction::at(0x1548420);
    /// `(window, std::string* name, report)`: its subwindow of the name, from
    /// the list it keeps at `+0x958`, or 0; with `report` set, a miss is also
    /// written in the game's error.log.
    pub const FIND_WINDOW: GameFunction<3> = GameFunction::at(0x15481a0);
    /// A button's frame, and the icons' (two classes of them).
    pub const BUTTON_FRAME: usize = 0x15aeda0;
    pub const ICON_FRAMES: [usize; 2] = [0x1585ed0, 0x1572280];
    pub const ICON_SHOWS: [usize; 2] = [0x1585e80, 0x1571d80];
    pub const ICON_HIDES: [usize; 2] = [0x1585eb0, 0x1571da0];
    /// A flag's country, and the index beside it.
    pub const SET_COUNTRY: GameFunction<2> = GameFunction::at(0x10b56b0);
    pub const SET_INDEX: GameFunction<2> = GameFunction::at(0xfaab90);
    /// A row: built `(entry, manager, std::string* window type)`, added
    /// `(list, entry, lay out)`; every row deleted `(list)`.
    pub const LIST_ENTRY: GameFunction<3> = GameFunction::at(0x152df80);
    pub const LIST_ADD: GameFunction<3> = GameFunction::at(0x152e910);
    pub const LIST_CLEAR: GameFunction<1> = GameFunction::at(0x15320f0);
    /// A button's place by its orientation, an icon's as resolved (two
    /// classes of them: an `iconType`'s first), and the place either
    /// resolved.
    pub const BUTTON_PLACE: GameFunction<2> = GameFunction::at(0x15ae930);
    pub const ICON_PLACES: [usize; 2] = [0x1585c80, 0x1571cf0];
    pub const PLACED: GameFunction<2> = GameFunction::at(0x1571dc0);
    /// Sets viewport, blend, and rasterizer state for a GUI scene pass (`0x14dcf90`).
    pub const SETUP_RENDER_STATE: GameFunction<1> = GameFunction::at(0x14dcf90);
    /// `(sprite type)`: unloads a sprite type with its group of graphics (`0x156d730`).
    pub const SPRITE_TYPE_UNLOAD: usize = 0x156d730;
}

pub fn points() -> Vec<Point> {
    use self::{functions::*, globals::*};
    vec![
        // An edit box scaling its rectangle to pixels.
        Point::keep(
            0x15352edusize,
            "48 8b 0d c4 41 e1 00 48 8d 54 24 48 66 0f 6e 44 24 40 0f 5b c0 f3 0f 59 81 e0 04 00 00 f3 0f 2c c0 66 0f 6e 44 24 44 \
             89 44 24 40 0f 5b c0 f3 0f 59 81 e4 04 00 00 48 8b cf f3 0f 2c c0 89 44 24 44",
            "GUI scale",
        )
        .uses(&[SCALE, GuiScale::ACROSS, GuiScale::DOWN]),
        // An edit box taking the keyboard stores its listener.
        Point::keep(0x153537cusize, "48 8b 05 6d 41 e1 00", "GUI manager").uses(&[MANAGER]),
        Point::keep(0x1535394usize, "48 8d 8f d0 01 00 00 48 89 88 10 02 00 00", "edit box takes the keyboard")
            .uses(&[GuiEditBox::LISTENER, GuiManager::FOCUSED_LISTENER]),
        // The army panel binding its buttons: its window, a button by name,
        // the button's signal, a subscription.
        Point::keep(
            0x144fbb5usize,
            "48 8b 4e 38 48 8b 01 48 8d 15 35 4d 93 00 ff 50 68 48 8d 88 c8 00 00 00 48 8b 01 48 8d 96 a8 08 00 00 ff 50 08",
            "army panel buttons",
        )
        .uses(&[ArmyPanel::WINDOW, GuiWindow::FIND_BUTTON, GuiButton::SIGNAL, GuiSignal::SUBSCRIBE]),
        // Unsubscribing: the listeners, and a removal deferred while the
        // signal calls them.
        Point::keep(
            UNSUBSCRIBE,
            "40 53 48 83 ec 20 48 8b d9 48 8b 49 08 48 85 c9 74 67 48 39 11 74 0f 48 8b 49 10 48 85 c9 75 f2 48 83 c4 20 5b c3 80 7b 1c 00",
            "signal listeners",
        )
        .uses(&[GuiSignal::LISTENERS, super::list::NEXT, GuiSignal::LISTENERS + super::list::CHANGING]),
        Point::keep(CLICKED, "48 8b 41 40 48 85 c0 74 07 48 8b 49 08 48 ff e0", "callback clicked").uses(&[GuiCallback::CLICKED, GuiCallback::CONTEXT]),
        // A double click falls back to the click when it has no function of
        // its own.
        Point::keep(DOUBLE_CLICKED, "48 8b 41 50 48 85 c0 74 07 48 8b 49 08 48 ff e0 48 8b 01 48 ff 60 10", "callback double click").uses(&[
            GuiCallback::DOUBLE_CLICKED,
            GuiCallback::CONTEXT,
            GuiCallback::CLICKED_METHOD,
        ]),
        Point::keep(RIGHT_CLICK, "48 8b 41 48 48 85 c0 74 07 48 8b 49 08 48 ff e0", "callback right click")
            .uses(&[GuiCallback::RIGHT_CLICK, GuiCallback::CONTEXT]),
        // A left click hands each listener the button, the click's first
        // field; a double click, which the game sends in place of a quick
        // second press, hands it the button too, when the button reports
        // double clicks.
        Point::keep(0x1594244usize, "48 8b 02 48 8b 51 08 48 8b c8 4c 8b 00 48 8b 12 41 ff 50 10", "signal click listener")
            .uses(&[GuiCallback::CLICKED_METHOD]),
        Point::keep(0x1592d2busize, "83 f8 05 75 75 80 bf 62 01 00 00 00", "button double click").uses(&[GuiButton::DOUBLE_CLICK]),
        Point::keep(0x1592d85usize, "48 8b d7 48 8d 8f c8 00 00 00 e8 bc 07 00 00", "button double click signal").uses(&[GuiButton::SIGNAL]),
        Point::keep(0x1593590usize, "48 8b 0b 48 8b d7 48 8b 5b 10 48 8b 01 ff 50 58", "signal double click listener")
            .uses(&[GuiCallback::DOUBLE_CLICK_METHOD]),
        // A window opening: its interface, then open.
        Point::keep(0x1547cdfusize, "48 8b 41 30 48 83 c1 30 b2 01 ff 90 10 02 00 00 48 8b 8b 20 05 00 00 c6 83 f5 00 00 00 01", "window open")
            .uses(&[GuiWindow::GUI, GuiWindow::OPEN]),
        Point::keep(SELECTED_ARMY, "48 8b 41 40 c3", "army panel army").uses(&[ArmyPanel::ARMY]),
        // The panel's rebuild binds its buttons again from the panel, its
        // second interface back by INTERFACE.
        Point::keep(0x1450645usize, "48 8d 4b f0 e8 b2 f4 ff ff", "army panel rebuild"),
        Point::keep(FIND_BUTTON, "49 c7 c0 ff ff ff ff 66 0f 1f 84 00 00 00 00 00", "window button by name"),
        Point::keep(FIND_TEXT, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "window text box by name"),
        Point::keep(FIND_EDIT_BOX, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 60 48 8b", "window edit box by name"),
        Point::keep(FIND_ICON, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "window icon by name"),
        Point::keep(ELEMENT_NAME, "48 8b 89 b0 00 00 00 48 8b 01 48 ff 60 40", "element name"),
        Point::keep(WINDOW_NAME, "48 8d 81 28 0a 00 00 48 83 78 18 10 48 8b d0 72 03 48 8b 10 80 3a 00 75 0e", "window name"),
        Point::keep(EDIT_BOX_SHOW, "40 53 48 83 ec 20 80 b9 00 03 00 00 00 48 8b d9 75 57 c6 81 c5 00 00 00 01", "edit box show")
            .uses(&[GuiElement::VISIBLE]),
        Point::keep(EDIT_BOX_HIDE, "40 53 48 83 ec 20 c6 81 c5 00 00 00 00 48 8b d9 48 8b 89 e8 01 00 00", "edit box hide")
            .uses(&[GuiElement::VISIBLE, GuiEditBox::TEXT_NODE]),
        Point::keep(EDIT_BOX_PLACE, "48 89 5c 24 18 57 48 83 ec 30 48 8b d9 0f 29 74", "edit box place"),
        Point::keep(EDITOR_CARET_MOVED, "40 53 48 83 ec 20 48 8d 99 38 ff ff ff 48 8b 89", "editor caret moved"),
        // Edit box.
        Point::keep(0x15333ebusize, "48 8d 05 e6 e3 85 00 49 89 86 d0 01 00 00", "edit box keyboard listener")
            .uses(&[classes::EDIT_BOX_LISTENER, GuiEditBox::LISTENER]),
        Point::keep(0x1534216usize, "48 81 c1 c8 00 00 00", "edit box editor").uses(&[GuiEditBox::EDITOR]),
        Point::keep(0x1535266usize, "c6 81 60 02 00 00 01", "edit box focus flag").uses(&[GuiEditBox::FOCUSED]),
        Point::keep(0x153427eusize, "48 8b 81 e0 01 00 00 4c 8b 98 04 26 03 00", "edit box caret shift")
            .uses(&[GuiEditBox::SHIFT_HOLDER, EditBoxShiftHolder::SHIFT]),
        Point::keep(0x15342adusize, "44 8b bf 8c 02 00 00 44 03 bf 40 02 00 00 44 03 7d 30 45 03 fb", "edit box caret x")
            .uses(&[GuiEditBox::INSET_X[0], GuiEditBox::INSET_X[1]]),
        Point::keep(0x15342c2usize, "8b 87 90 02 00 00 03 87 44 02 00 00 03 45 34", "edit box caret y")
            .uses(&[GuiEditBox::INSET_Y[0], GuiEditBox::INSET_Y[1]]),
        Point::keep(
            0x1534eccusize,
            "49 8b 8e e8 01 00 00 48 8b 01 4c 8b 90 b8 01 00 00 4d 8d 8e 20 02 00 00 4d 8d 86 00 02 00 00 c6 44 24 40 00 44 89 64 24 38 49 8b 86 40 02 00 00 48 89 44 24 30 41 8b 86 5c 02 00 00 89 44 24 28 41 8b 86 58 02 00 00 89 44 24 20 48 8d 55 d7 41 ff d2",
            "edit box text node update",
        )
        .uses(&[
            GuiEditBox::TEXT_NODE,
            GuiEditBox::TEXT_NODE_SET_TEXT,
            GuiEditBox::FONT_NAME,
            GuiEditBox::TEXTURE_NAME,
            GuiEditBox::INSET_X[1],
            GuiEditBox::TEXT_SIZE_Y,
            GuiEditBox::TEXT_SIZE_X,
        ]),
        Point::keep(0x1534e83usize, "41 80 be 62 02 00 00 00", "edit box password flag").uses(&[GuiEditBox::PASSWORD]),
        Point::keep(0x15334ebusize, "4d 89 a6 d0 02 00 00", "edit box mask length").uses(&[GuiEditBox::MASK_LEN]),
        Point::keep(0x15343c8usize, "48 83 bf f0 02 00 00 00", "edit box masked text length").uses(&[GuiEditBox::MASKED_TEXT_LEN]),
        // Editor.
        Point::keep(0x1537020usize, "48 83 c1 30", "editor text").uses(&[GuiEditor::TEXT]),
        Point::keep(0x1538e42usize, "66 3b 47 56 75 06 66 3b 47 54", "editor caret line and column").uses(&[GuiEditor::LINE, GuiEditor::COLUMN]),
        Point::keep(0x15360bcusize, "48 8b 89 98 00 00 00", "editor font").uses(&[GuiEditor::FONT]),
        Point::keep(0x153361eusize, "66 41 89 77 68 66 41 89 4f 6a", "editor inner width and height").uses(&[GuiEditor::WIDTH, GuiEditor::HEIGHT]),
        Point::keep(
            0x1536088usize,
            "0f b7 81 ac 00 00 00 66 39 41 56 75 1a 0f b7 81 aa 00 00 00 66 39 41 54 75 0d 8b 81 a2 00 00 00 89 02 e9 13 01 00 00",
            "editor caret pixel offset cache",
        )
        .uses(&[GuiEditor::CARET_CACHE_KEY, GuiEditor::CARET_CACHE_KEY + 2, GuiEditor::CARET_OFFSET_CACHE]),
        Point::keep(
            0x1535ed8usize,
            "0f b7 81 b0 00 00 00 66 39 81 94 00 00 00 75 1d 0f b7 81 ae 00 00 00 66 39 81 92 00 00 00 75 0d 8b 81 a6 00 00 00 89 02 e9 29 01 00 00",
            "editor selection anchor and pixel offset cache",
        )
        .uses(&[
            GuiEditor::SELECTION_COLUMN,
            GuiEditor::SELECTION_LINE,
            GuiEditor::SELECTION_CACHE_KEY,
            GuiEditor::SELECTION_CACHE_KEY + 2,
            GuiEditor::SELECTION_OFFSET_CACHE,
        ]),
        Point::keep(0x15367cbusize, "80 bf d8 00 00 00 00", "editor newline on enter").uses(&[GuiEditor::NEWLINE_ON_ENTER]),
        Point::keep(0x1536de4usize, "80 bf d9 00 00 00 00 75 72 66 83 7f 6a 00 76", "editor multiline and height check")
            .uses(&[GuiEditor::MULTILINE, GuiEditor::HEIGHT]),
        Point::keep(0x15374d2usize, "45 38 a5 da 00 00 00", "editor no wrap flag").uses(&[GuiEditor::NO_WRAP]),
        Point::keep(0x1536e35usize, "8b 8f dc 00 00 00 83 f9 ff 74", "editor max lines").uses(&[GuiEditor::MAX_LINES]),
        Point::keep(0x15360feusize, "44 0f b6 a6 e4 00 00 00", "editor width formatting flag").uses(&[GuiEditor::FORMATTING]),
        // Classes, where their constructors set them.
        Point::keep(0x10b55fcusize, "48 8d 05 15 2c ca 00 49 89 04 24 48 8d 05 ea 2b ca 00", "button and signal classes")
            .uses(&[classes::BUTTON, classes::SIGNAL]),
        Point::keep(0x1529d66usize, "48 8d 0d a3 5f 86 00", "text box class").uses(&[classes::TEXT_BOX]),
        Point::keep(0x80afc4usize, "48 8d 05 fd d0 4a 01", "callback class").uses(&[classes::CALLBACK]),
        Point::keep(0x1543feausize, "48 8d 05 bf e6 84 00", "window class").uses(&[classes::WINDOW]),
        Point::keep(0x1543ff4usize, "48 8d 05 d5 e9 84 00", "window interface class").uses(&[classes::WINDOW_GUI]),
        Point::keep(0x144dfceusize, "48 8d 05 b3 90 93 00", "army panel class").uses(&[classes::ARMY_PANEL]),
        Point::keep(0x10d24e3usize, "48 8d 05 de 83 c8 00", "main menu class").uses(&[classes::MAIN_MENU]),
        Point::keep(
            0x10eb695usize,
            "4d 8b e0 48 8b f1 48 89 51 08 48 8d 15 6a 08 c7 00 48 89 11 48 8d 15 20 08 c7 00 48 89 51 10 48 8d 05 25 08 c7 00 48 89 41 18 4c 89 41 20",
            "main menu first page class and window",
        )
        .uses(&[classes::MAIN_MENU_FIRST_PAGE, MainMenuFirstPage::WINDOW]),
        Point::keep(0x15333d7usize, "48 8d 05 7a df 85 00", "edit box class").uses(&[classes::EDIT_BOX]),
        Point::keep(0x15333e1usize, "48 8d 05 d8 e1 85 00", "editor class").uses(&[classes::EDITOR]),
        // Methods the framework calls or compares.
        Point::method(classes::WINDOW, GuiWindow::FIND_BUTTON, FIND_BUTTON.rva(), "window button method"),
        Point::method(classes::WINDOW, GuiWindow::FIND_TEXT, FIND_TEXT.rva(), "window text box method"),
        Point::method(classes::WINDOW, GuiWindow::FIND_EDIT_BOX, FIND_EDIT_BOX.rva(), "window edit box method"),
        Point::method(classes::WINDOW, GuiWindow::FIND_ICON, FIND_ICON.rva(), "window icon method"),
        Point::method(classes::BUTTON, GuiElement::NAME, ELEMENT_NAME.rva(), "button name method"),
        Point::method(classes::TEXT_BOX, GuiElement::NAME, ELEMENT_NAME.rva(), "text box name method"),
        Point::method(classes::EDIT_BOX, GuiElement::NAME, ELEMENT_NAME.rva(), "edit box name method"),
        Point::method(classes::WINDOW_GUI, GuiElement::NAME, WINDOW_NAME.rva(), "window name method"),
        Point::method(classes::CALLBACK, GuiCallback::CLICKED_METHOD, CLICKED, "callback clicked method"),
        Point::method(classes::CALLBACK, GuiCallback::DOUBLE_CLICK_METHOD, DOUBLE_CLICKED, "callback double click method"),
        Point::method(classes::CALLBACK, GuiCallback::RIGHT, RIGHT_CLICK, "callback right click method"),
        Point::method(classes::ARMY_PANEL, ArmyPanel::SELECTED_ARMY, SELECTED_ARMY, "army panel army method"),
        Point::method(classes::EDIT_BOX, GuiElement::SHOW, EDIT_BOX_SHOW, "edit box show method"),
        Point::method(classes::EDIT_BOX, GuiElement::HIDE, EDIT_BOX_HIDE, "edit box hide method"),
        Point::method(classes::EDIT_BOX, GuiEditBox::BLUR, EDIT_BOX_BLUR, "edit box blur method"),
        Point::method(classes::EDIT_BOX, GuiEditBox::PLACE, EDIT_BOX_PLACE, "edit box place method"),
        Point::method(classes::EDITOR, GuiEditor::SELECT_LEFT, EDITOR_SELECT_LEFT, "editor select left method"),
        Point::method(classes::EDITOR, GuiEditor::SELECT_RIGHT, EDITOR_SELECT_RIGHT, "editor select right method"),
        Point::method(classes::EDITOR, GuiEditor::CARET_MOVED, EDITOR_CARET_MOVED, "editor caret moved method"),
        // Offers (docs/game/diplomacy/questions-and-offers.md). Switching map modes
        // hides every message icon.
        Point::keep(0x8221aausize, "48 8b 9e 00 14 00 00 48 8b 9b 78 4c 00 00", "message icons")
            .uses(&[super::InGameIdler::MESSAGE_ICON_HOLDER, MessageIconHolder::ICONS]),
        // A clicked icon hands its dialog to the open dialogs and is done.
        Point::keep(0x10807a6usize, "48 8b 89 00 1e 00 00 e8 5e c5 66 ff 48 c7 43 20 00 00 00 00 c6 83 40 01 00 00 01", "message icon clicked")
            .uses(&[MessageIcon::DIALOG, MessageIcon::DONE]),
        // A dialog's update: its window, and whether it stays.
        Point::keep(0x10a090busize, "48 8b 4b 08", "dialog window").uses(&[GuiDialog::WINDOW]),
        Point::keep(0x10a0941usize, "80 bb 14 01 00 00 00 75 15 48 8b 03 48 8b cb ff 50 60", "dialog done").uses(&[GuiDialog::DONE, GuiDialog::VALID]),
        // What the decline and agree buttons call.
        Point::keep(0x10a0f40usize, "48 8b 01 ff 60 58 cc cc 48 8b 01 ff 60 50", "dialog buttons").uses(&[GuiDialog::DECLINE, GuiDialog::ACCEPT]),
        // The diplomacy dialog's constructor leaves its mark.
        Point::keep(
            0x1066368usize,
            "48 8d 05 59 1d c5 00 48 89 83 c0 01 00 00 48 89 9b c8 01 00 00 48 8d 05 0c 3c 01 00 48 89 83 d0 01 00 00",
            "diplomacy dialog",
        )
        .uses(&[classes::CALLBACK, DiplomacyDialog::MARK, DiplomacyDialog::MARK_CONTEXT, DIPLOMACY_POPUP, DiplomacyDialog::MARK_FUNCTION]),
        // Accepting one about an action: the action, answered.
        Point::keep(
            ACTION_DIALOG_ACCEPT,
            "48 89 5c 24 18 55 56 57 48 83 ec 30 48 8b f9 48 8b b1 38 02 00 00 48 89 74 24 20 8b 6e 34 89 6c 24 28 c7 46 34 02 00 00 00",
            "action dialog accept",
        )
        .uses(&[DiplomacyDialog::ACTION, DiplomaticAction::STATE]),
        // Adding months (docs/game/day/dates.md), which the offers do as it
        // does: a year for each twelve, then the rest through the months.
        Point::keep(ADD_MONTHS, "85 d2 0f 84 e4 00 00 00 48 89 74 24 20 57 48 83 ec 20 8b fa 48 89 5c 24 30 b8 ab aa aa 2a", "adding months"),
        // A dialog's description: its text box, by name, and the text.
        Point::keep(0x10a286fusize, "48 8b 01 48 8b da 48 8d 15 84 31 bc 00 ff 90 98 00 00 00 48 8b f0 48 8d b8 70 01 00 00", "dialog description")
            .uses(&[GuiWindow::FIND_TEXT, GuiTextBox::TEXT]),
        // The main menu (docs/game/interface/main-menu.md). The continue box: single
        // player, then the setup shown and found among the pages.
        Point::keep(0x10ef62eusize, "c6 80 10 09 00 00 01 48 8b 05 3c 08 25 01 44 89 b0 7c 74 00 00 c7 80 b4 23 00 00 01 00 00 00", "continue box mode")
            .uses(&[MainMenu::CONTINUING, campaign::globals::WORLD, super::World::MULTIPLAYER, super::World::SETUP]),
        Point::keep(0x10ef66eusize, "48 8b 80 e8 08 00 00 48 8b 48 18 4c 8d 61 d8", "continue box setup page")
            .uses(&[MainMenu::PAGES, MainMenu::SETUP_PAGE as usize * 8]),
        // `-start_tag`: the main menu's frame shows the setup.
        Point::keep(0x10d3a68usize, "41 80 be 30 07 00 00 00 74 0f 41 c6 86 30 07 00 00 00 ba 03 00 00 00", "start tag setup page")
            .uses(&[MainMenu::SETUP_PAGE as usize]),
        // A start: accepted, at the next frame, through the idler switch.
        Point::keep(0x10dc29eusize, "c6 83 14 07 00 00 01", "main menu start accepted").uses(&[MainMenu::LAUNCH_ACCEPTED]),
        Point::keep(0x10da695usize, "80 bf 15 07 00 00 00", "main menu start").uses(&[MainMenu::LAUNCH]),
        Point::keep(0x10daed7usize, "48 8b 8f 30 03 00 00 e8 4d 76 3e 00", "main menu switches idler").uses(&[MainMenu::APPLICATION]),
        // Extension windows (docs/game/interface/extension-windows.md,
        // window-elements.md): their definitions read, a window built in the
        // scene, shown, hidden and placed.
        Point::keep(READ_DEFINITIONS, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55 48 8d ac 24 f0 f7 ff ff", "reading an interface file"),
        Point::keep(CREATE_WINDOW, "48 89 5c 24 10 57 48 83 ec 40 48 8b f9 48 8b da 48 81 c1 c8 00 00 00", "building a window"),
        Point::keep(0x14e9099usize, "48 8b 97 c0 00 00 00", "window scene").uses(&[GuiManager::SCENE]),
        Point::keep(0x14e90b2usize, "4c 8b 8a 90 04 00 00", "scene size").uses(&[GuiScene::SIZE]),
        // Show/hide entry bytes are owned by window_ordering's observers.
        Point::keep(SET_POSITION, "48 83 ec 28 4c 8b 99 30 0a 00 00 4c 8b c2 48 89 91 98 05 00 00", "window position").uses(&[GuiWindow::POSITION]),
        Point::keep(FIND_LIST_BOX, "48 83 ec 28 48 83 7a 18 10 48 8b 01", "window list box by name"),
        Point::keep(FIND_WINDOW, "48 89 5c 24 10 48 89 74 24 18 55 57 41 54 41 56 41 57 48 8d 6c 24 d0", "window subwindow by name"),
        // Hiding a window's subwindows walks its subwindow vector of 0x28-byte entries.
        Point::keep(
            0x154857ausize,
            "48 8b 99 58 09 00 00 48 8b f9 48 3b 9f 58 09 00 00 72 20 48 3b 9f 60 09 00 00 73 17 48 8b 4b 20 48 83 c1 30 48 8b 01 ff 90 90 00 00 00 48 83 c3 28 eb d7",
            "window hide subwindows",
        )
        .uses(&[GuiWindow::SUBWINDOWS, GuiWindow::SUBWINDOWS_END, SubwindowEntry::WINDOW, GuiWindow::GUI, window_gui::HIDE, SubwindowEntry::SIZE]),
        Point::method(classes::WINDOW, GuiWindow::SET_POSITION, SET_POSITION.rva(), "window position method"),
        Point::method(classes::WINDOW, GuiWindow::FIND_LIST_BOX, FIND_LIST_BOX.rva(), "window list box method"),
        Point::method(classes::WINDOW, GuiWindow::FIND_WINDOW, FIND_WINDOW.rva(), "window subwindow method"),
        Point::keep(0x1570eaausize, "48 8d 05 ff 45 82 00 48 89 07", "window background constructor's vtable").uses(&[classes::BACKGROUND]),
        Point::method(classes::BACKGROUND, GuiElement::ENABLE, 0xfaab30, "window background enable method"),
        // The root's show takes its background and marks itself open.
        Point::keep(0x1547cefusize, "48 8b 8b 20 05 00 00 c6 83 f5 00 00 00 01", "window background").uses(&[GuiWindow::BACKGROUND, GuiWindow::OPEN]),
        Point::method(classes::WINDOW_GUI, window_gui::SHOW, WINDOW_SHOW, "window show method"),
        Point::method(classes::WINDOW_GUI, window_gui::HIDE, WINDOW_HIDE, "window hide method"),
        // A native window takes wheel input even when its background is
        // disabled; lists consume it first (extension-windows.md).
        Point::method(classes::WINDOW_GUI, GuiElement::INPUT, 0x1546a50, "window mouse input method"),
        Point::keep(0x1544060usize, "66 41 c7 86 38 01 00 00 01 01", "window wheel input enabled"),
        Point::keep(
            0x1546a5ausize,
            "83 7a 50 00 48 8b fa 48 8b d9 75 2b 83 7a 18 04 75 25 80 b9 08 01 00 00 00 74 1c 66 0f 6e 4a 1c 48 83 c1 d0 0f 5b c9 e8 8a db 05 00 0f b7 83 a8 00 00 00 66 09 47 54",
            "window consumes wheel input",
        ),
        Point::method(GuiListBox::ELEMENT_CLASS, GuiElement::INPUT, 0x1531e00, "list mouse input method"),
        // Their elements: frames, icons shown and hidden, flags.
        Point::keep(BUTTON_FRAME, "89 91 70 02 00 00 48 8b 89 90 02 00 00 0f bf d2 48 8b 01 48 ff a0 a8 00", "button frame"),
        Point::keep(ICON_FRAMES[0], "48 8b 89 68 01 00 00 48 8b 01 48 ff a0 a8 00 00 00", "icon frame"),
        Point::keep(ICON_FRAMES[1], "40 53 48 83 ec 20 89 91 e4 01 00 00 48 8b d9", "icon box frame"),
        Point::keep(ICON_SHOWS[0], "80 b9 e1 01 00 00 00 75 1f c6 81 c5 00 00 00 01", "icon show"),
        Point::keep(ICON_SHOWS[1], "c6 81 c5 00 00 00 01 48 8b 89 68 01 00 00", "icon box show"),
        Point::keep(ICON_HIDES[0], "c6 81 c5 00 00 00 00 c7 81 94 01 00 00 00 00 00", "icon hide"),
        Point::keep(ICON_HIDES[1], "c6 81 c5 00 00 00 00 48 8b 89 68 01 00 00", "icon box hide"),
        Point::keep(SET_COUNTRY, "48 85 d2 74 5f 48 89 74 24 18 41 56 48 83 ec 30 48 8b 01 48 8b f2", "flag country"),
        Point::keep(SET_INDEX, "89 91 38 01 00 00 c3", "flag index"),
        Point::method(classes::BUTTON, GuiElement::FRAME, BUTTON_FRAME, "button frame method"),
        Point::method(classes::BUTTON, GuiButton::SET_COUNTRY, SET_COUNTRY.rva(), "button country method"),
        Point::method(classes::BUTTON, GuiElement::INDEX, SET_INDEX.rva(), "button index method"),
        // Lists: a row built from its window type, added, every row deleted.
        Point::keep(LIST_ENTRY, "48 89 5c 24 10 48 89 74 24 18 48 89 4c 24 08 57 48 83 ec 20 49 8b f0", "list row"),
        Point::keep(0x152e00eusize, "ff 50 48 90 48 89 43 40", "list row window").uses(&[GuiManager::CREATE_WINDOW, GuiListEntry::WINDOW]),
        Point::keep(LIST_ADD, "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57 48 83 ec 40 45 0f b6 e0", "list add"),
        Point::keep(LIST_CLEAR, "48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 20 48 8b f1 33 ed 89 a9 88 02", "list clear"),
        // The panel button strip's places.
        Point::keep(BUTTON_PLACE, "48 89 54 24 10 53 48 83 ec 20 8b 91 30 02 00 00 4c 8d 81 34 02 00 00", "button place"),
        Point::keep(ICON_PLACES[0], "48 89 54 24 10 53 48 83 ec 20 80 b9 e3 01 00 00 00 48 8b d9 48 89 91 98", "icon place"),
        Point::keep(ICON_PLACES[1], "48 83 ec 28 48 89 91 78 01 00 00 48 8b 89 68 01 00 00", "icon box place"),
        Point::keep(PLACED, "48 8b 81 78 01 00 00 48 89 02 48 8b c2 c3", "element place"),
        Point::method(classes::BUTTON, GuiElement::PLACE, BUTTON_PLACE.rva(), "button place method"),
        Point::method(classes::BUTTON, GuiElement::PLACED, PLACED.rva(), "button placed method"),
        // Read-only text box truncation flag, hit geometry, and scene draw-order lookup.
        Point::keep(0x15f3ba5usize, "48 8d 05 94 e1 7a 00 48 89 07", "text renderer class").uses(&[classes::TEXT_RENDERER]),
        Point::keep(0x152b3f9usize, "48 8b 89 a0 01 00 00 48 85 c9 0f 84 db 02 00 00 4c 8b 87 18 01 00 00", "text box scrollbar and renderer")
            .uses(&[GuiTextBox::SCROLLBAR, GuiTextBox::RENDERER]),
        Point::keep(0x15f4309usize, "4c 8d b7 81 02 00 00 41 c6 06 00", "text renderer truncated flag").uses(&[GuiTextRenderer::TRUNCATED]),
        Point::keep(
            0x14dec10usize,
            "66 41 0f 6e 48 04 0f 5b c9 f3 0f 59 89 dc 04 00 00 66 41 0f 6e 00 0f 5b c0 f3 0f 59 81 d8 04 00 00 f3 0f 11 45 30 f3 0f 11 4d 34 0f 57 c9 f3 0f 7f 4d c8 48 89 7d d8 48 8d 91 98 02 00 00",
            "scene cursor scale and draw list",
        )
        .uses(&[GuiScene::CURSOR_SCALE_Y, GuiScene::CURSOR_SCALE_X, GuiScene::DRAW_LIST]),
        Point::keep(
            0x14dec94usize,
            "48 8b 82 18 01 00 00 48 85 c0 74 16 80 b8 c5 00 00 00 00 74 0d 80 b8 c4 00 00 00 00",
            "scene hit node owner visible and dead flags",
        )
        .uses(&[GuiTextRenderer::OWNER, GuiElement::VISIBLE, GuiElement::DEAD]),
        Point::keep(
            0x14ddac4usize,
            "80 bb 30 01 00 00 00 0f 84 80 00 00 00 49 8b 04 24 48 89 84 24 88 00 00 00 0f bf 83 28 01 00 00 f3 0f 10 94 24 88 00 00 00 f3 41 0f 59 97 e0 04 00 00 f3 0f 10 8c 24 8c 00 00 00 f3 41 0f 59 8f e4 04 00 00",
            "scene node scissor clip test",
        )
        .uses(&[GuiTextRenderer::CLIP_ENABLED, GuiTextRenderer::CLIP_RECT, GuiScene::CLIP_SCALE_X, GuiScene::CLIP_SCALE_Y]),
        Point::keep(
            0x15f44efusize,
            "8b 91 40 02 00 00 4c 8d 89 20 02 00 00 4c 8d 81 4c 02 00 00",
            "text renderer hit orientation position and parent size",
        )
        .uses(&[GuiTextRenderer::ORIENTATION, GuiTextRenderer::POS, GuiTextRenderer::PARENT_SIZE]),
        Point::keep(0x15f4519usize, "f3 44 0f 2c 9f e0 00 00 00", "text renderer hit world y").uses(&[GuiTextRenderer::WORLD_TY]),
        Point::keep(0x15f4530usize, "f3 0f 2c 97 dc 00 00 00", "text renderer hit world x").uses(&[GuiTextRenderer::WORLD_TX]),
        Point::keep(
            0x15f4552usize,
            "8b 8f 38 02 00 00 03 ca 41 3b c8 7e 5e 41 0f b7 d1 3b f2 7d 56 8b 8f 3c 02 00 00",
            "text renderer hit width and height",
        )
        .uses(&[GuiTextRenderer::WIDTH, GuiTextRenderer::HEIGHT]),
        Point::keep(0x15f45a1usize, "80 bf 70 02 00 00 00", "text renderer alwaystransparent flag").uses(&[GuiTextRenderer::TRANSPARENT]),
    ]
}
