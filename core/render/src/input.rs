//! Input, for remote control only (ADR remote-clients-give-the-players-input):
//! mouse and keyboard input at screen positions, given to the game as the
//! player's own.
//!
//! An input taken ([`take`]) is checked and queued, and its frames planned
//! ([`plan`]); at each frame the main thread presents ([`presenting`]), the
//! next frame's steps are handed to the game's window procedure as the
//! messages Windows sends for a real mouse and keyboard ([`window`]), so
//! they go through the framework UI first and then to SDL, which the game
//! reads at the start of its next frame. Inputs are handed over one after
//! another, in the order they were taken; [`handled`] says when an input's
//! last frame has run.
//!
//! The game reads where the cursor is once a frame (`CURSOR_AT`): from
//! Windows' own cursor while its window has the focus, from SDL otherwise
//! (docs/game/interface/input.md). The framework answers it with the cursor input
//! left, the virtual cursor, until the player's own mouse moves over the
//! game; while the virtual cursor holds, the messages Windows sends for a
//! cursor that did not move, and for leaving the window, do not reach the
//! game.
pub mod plan;
mod window;

use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_remote::{Code, Error};
use plan::{Held, Step};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub use eu4_harmony_remote::input::{Button, Direction, Key};

/// The game's cursor position, as its input device reads it once a frame
/// (rcx the point it writes, in pixels of the window's client area; dl and
/// r8b whether the window is full screen or borderless): Windows' cursor while
/// the window has the focus (`[0x1fd10c5]`), SDL's otherwise.
const CURSOR_AT: usize = 0x14e5e50;

type CursorAt = unsafe extern "C" fn(*mut [i32; 2], u8, u8) -> *mut [i32; 2];

static ORIGINAL_CURSOR_AT: Function<CursorAt> = Function::new();

/// Whether the game reads Windows' cursor rather than SDL's: set by the
/// event pump as the window is shown or gains the focus, and as a button is
/// pressed (docs/game/interface/input.md).
const WINDOWS_CURSOR: usize = 0x1fd10c5;

pub fn points() -> Vec<Point> {
    vec![
        Point::replace(CURSOR_AT, "48 89 5c 24 10 55 56 57 48 83 ec 40", "cursor position", cursor_at as CursorAt, &ORIGINAL_CURSOR_AT),
        // movzx eax, byte ptr [Windows' cursor]: the camera's input step.
        Point::keep(0x109e9d8, "0f b6 05 e6 26 f3 00", "whether the cursor is Windows'").uses(&[WINDOWS_CURSOR]),
    ]
}

/// Lock-free mirror of `STATE.cursor.is_some()` so real player mouse messages
/// (`WM_MOUSEMOVE` at 500–1000 Hz) and per-frame `0x14e5e50` queries never
/// lock [`STATE`] when no remote-control virtual cursor is active.
static VIRTUAL_CURSOR_ACTIVE: AtomicBool = AtomicBool::new(false);

fn held_virtual_cursor() -> Option<ClientCursor> {
    if !eu4_harmony_core_base::is_hidden() && !VIRTUAL_CURSOR_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    // No player's mouse moves a hidden game's cursor: remote control
    // holds it from the start.
    if eu4_harmony_core_base::is_hidden() && !VIRTUAL_CURSOR_ACTIVE.load(Ordering::Acquire) {
        hold(None);
    }
    state().cursor
}

#[called_by_game]
unsafe extern "C" fn cursor_at(out: *mut [i32; 2], full_screen: u8, borderless: u8) -> *mut [i32; 2] {
    match eu4_harmony_core_base::guarded("virtual cursor", held_virtual_cursor) {
        Some(at) => {
            *out = at.xy();
            out
        }
        None => ORIGINAL_CURSOR_AT.get()(out, full_screen, borderless),
    }
}

/// A cursor position in Win32 window client-area pixels (`ScreenToClient`,
/// `WM_MOUSEMOVE` `lParam`, or remote control's virtual cursor).
///
/// Kept distinct from [`GameCursor`], [`GuiPos`], and [`DesktopCursor`] so
/// client-area coordinates cannot be silently compared against desktop-screen,
/// GUI logical, or `0x14e5e50` coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientCursor([i32; 2]);

impl ClientCursor {
    pub const fn new(x: i32, y: i32) -> Self {
        Self([x, y])
    }

    pub const fn from_raw(xy: [i32; 2]) -> Self {
        Self(xy)
    }

    /// Unpacks signed 16-bit Win32 client coordinates from a mouse message `lParam`.
    pub const fn from_lparam(lparam: isize) -> Self {
        let x = (lparam & 0xffff) as u16 as i16 as i32;
        let y = ((lparam >> 16) & 0xffff) as u16 as i16 as i32;
        Self([x, y])
    }

    pub const fn xy(self) -> [i32; 2] {
        self.0
    }

    pub const fn manhattan_distance(self, other: Self) -> i32 {
        self.0[0].saturating_sub(other.0[0]).saturating_abs().saturating_add(self.0[1].saturating_sub(other.0[1]).saturating_abs())
    }
}

/// A cursor position in Win32 desktop pixels (`GetCursorPos`, `ClientToScreen`),
/// which may be signed on multi-monitor desktops.
///
/// Kept distinct from [`ClientCursor`], [`GameCursor`], and frame-relative
/// [`Position`] ("screen position" in GLOSSARY.md) so desktop coordinates
/// cannot be compared with window client-area or frame coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DesktopCursor([i32; 2]);

impl DesktopCursor {
    const fn new(x: i32, y: i32) -> Self {
        Self([x, y])
    }

    const fn xy(self) -> [i32; 2] {
        self.0
    }
}

/// A position in GUI logical units (after scaling by the game's `to_gui`
/// factors, as tooltip placement and GUI hit testing use).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuiPos([i32; 2]);

impl GuiPos {
    pub const fn new(x: i32, y: i32) -> Self {
        Self([x, y])
    }

    pub const fn from_raw(xy: [i32; 2]) -> Self {
        Self(xy)
    }

    pub const fn xy(self) -> [i32; 2] {
        self.0
    }
}

/// Frame or screenshot dimensions in pixels.
///
/// Kept distinct from [`Position`] (`(u32, u32)`) so widths/heights cannot be
/// swapped with coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSize {
    pub width: u32,
    pub height: u32,
}

impl FrameSize {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn scaled(self, scale: u32) -> Self {
        Self { width: super::screenshot::png::scaled(self.width, scale), height: super::screenshot::png::scaled(self.height, scale) }
    }
}

/// A cursor position in the game's own `0x14e5e50` coordinate space, matching
/// what tooltip placement (`0x1415390`) and GUI input preparation (`0x14e9a70`)
/// read.
///
/// In windowed mode (`fullScreen=no`, `borderless=no`), `0x14e5e50` omits
/// Windows' padded border, so its returned coordinates differ from
/// [`ClientCursor`] by a constant offset; when unfocused it falls back to
/// `SDL_GetMouseState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameCursor([i32; 2]);

impl GameCursor {
    pub const fn from_raw(xy: [i32; 2]) -> Self {
        Self(xy)
    }

    pub const fn xy(self) -> [i32; 2] {
        self.0
    }

    /// Scales into GUI units using the game's `cvttss2si` truncation
    /// (`0x141578b..0x14157b2` and `0x14e9ad6..0x14e9b16`).
    pub fn to_gui(self, scale: [f32; 2]) -> GuiPos {
        GuiPos([(self.0[0] as f32 * scale[0]) as i32, (self.0[1] as f32 * scale[1]) as i32])
    }
}

/// The cursor in the window's client area (`ScreenToClient`), or the virtual
/// cursor remote control holds: matches Win32 `WM_MOUSEMOVE` `lParam`
/// coordinates for L1/L2 input pacing.
pub fn client_cursor_now() -> Option<ClientCursor> {
    let cursor = if VIRTUAL_CURSOR_ACTIVE.load(Ordering::Acquire) { state().cursor } else { None };
    cursor.or_else(window::client_cursor)
}

/// Resolves the cursor in the game's own `0x14e5e50` coordinate space:
/// - when remote control holds a virtual cursor, returns it without touching
///   game memory or Win32 window state;
/// - reads whether the game uses Windows' cursor (`windows_cursor`), failing
///   closed (`None`) if the flag cannot be read;
/// - when `windows_cursor` is true, requires the game's window to be active on
///   this thread so `0x14e5e50`'s `GetWindowRect(GetActiveWindow())` cannot
///   read an uninitialized rect mid-day after `WM_KILLFOCUS` before SDL pumps
///   `FOCUS_LOST`;
/// - otherwise calls the game's `0x14e5e50` directly (which uses
///   `SDL_GetMouseState` while unfocused or computes the game's exact windowed
///   border offset while focused).
fn resolve_game_cursor(
    virtual_cursor: Option<ClientCursor>,
    windows_cursor: impl FnOnce() -> Option<bool>,
    window_active: impl FnOnce() -> bool,
    read_native: impl FnOnce() -> Option<GameCursor>,
) -> Option<GameCursor> {
    if let Some(at) = virtual_cursor {
        // Sound bridge: the `cursor_at` hook on `0x14e5e50` literally returns
        // the held virtual `ClientCursor` verbatim as the game's cursor.
        return Some(GameCursor::from_raw(at.xy()));
    }
    if windows_cursor()? && !window_active() {
        return None;
    }
    read_native()
}

/// The cursor as the game itself reads it (`0x14e5e50`), in the same
/// coordinate space that tooltip placement (`0x1415390`) and GUI hit-list
/// preparation (`0x14e9a70`) use. Must be called on the OS main thread.
pub fn game_cursor(m: &eu4_harmony_core_native::memory::Memory) -> Option<GameCursor> {
    let virtual_cursor = held_virtual_cursor();
    resolve_game_cursor(
        virtual_cursor,
        || m.u8(m.at(WINDOWS_CURSOR)).ok().map(|v| v != 0),
        window::is_active,
        || {
            if ORIGINAL_CURSOR_AT.address() == 0 {
                // Unhooked fallback (before hooks are installed or in tests).
                return window::client_cursor().map(|c| GameCursor::from_raw(c.xy()));
            }
            let mut out = [0i32; 2];
            unsafe { ORIGINAL_CURSOR_AT.get()(&mut out, 0, 0) };
            Some(GameCursor::from_raw(out))
        },
    )
}

/// A screen position: pixels of the frame from its top left corner.
pub type Position = (u32, u32);

/// One input, its positions in pixels of the frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Click {
        at: Position,
        button: Button,
        count: u32,
        modifiers: Vec<Key>,
    },
    Move {
        at: Position,
        modifiers: Vec<Key>,
    },
    Drag {
        from: Position,
        to: Position,
        button: Button,
        modifiers: Vec<Key>,
    },
    Scroll {
        at: Position,
        direction: Direction,
        amount: u32,
        modifiers: Vec<Key>,
    },
    /// Keys pressed together, `repeat` times.
    Keys {
        keys: Vec<Key>,
        repeat: u32,
    },
    Type(String),
    MouseDown {
        at: Position,
        button: Button,
    },
    MouseUp {
        at: Position,
        button: Button,
    },
    KeyDown(Key),
    KeyUp(Key),
}

impl Action {
    fn positions(&mut self) -> Vec<&mut Position> {
        match self {
            Action::Click { at, .. } | Action::Move { at, .. } | Action::Scroll { at, .. } | Action::MouseDown { at, .. } | Action::MouseUp { at, .. } => {
                vec![at]
            }
            Action::Drag { from, to, .. } => vec![from, to],
            Action::Keys { .. } | Action::Type(_) | Action::KeyDown(_) | Action::KeyUp(_) => vec![],
        }
    }

    fn modifiers(&self) -> &[Key] {
        match self {
            Action::Click { modifiers, .. } | Action::Move { modifiers, .. } | Action::Drag { modifiers, .. } | Action::Scroll { modifiers, .. } => modifiers,
            _ => &[],
        }
    }
}

/// An input taken, by its number: inputs are numbered in the order they are
/// taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Taken(pub u64);

/// Where the cursor is and what remote control holds down.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    /// The cursor's screen position; None off the frame.
    pub at: Option<Position>,
    pub buttons: Vec<Button>,
    pub keys: Vec<Key>,
}

/// An input queued: its frames still to hand over.
struct Queued {
    number: u64,
    frames: VecDeque<Vec<Step>>,
    /// The frame's size when it was taken, or `None` for an input without
    /// positions (which survives frame size changes).
    frame: Option<FrameSize>,
    /// What the game had been handed as held before its first frame was,
    /// once it was.
    before: Option<Held>,
}

struct State {
    /// The size of the frame presented last; None before the first.
    frame: Option<FrameSize>,
    /// Frames presented.
    presents: u64,
    queue: VecDeque<Queued>,
    /// What is held once everything queued is handed over.
    planned: Held,
    /// What the game has been handed as held.
    held: Held,
    next: u64,
    /// The last input whose frames are all handed over, and the present that
    /// handed over its last.
    finished: Option<(u64, u64)>,
    /// The virtual cursor, in pixels of the window's client area.
    cursor: Option<ClientCursor>,
    /// Where Windows' cursor was, on the desktop, when the virtual cursor last
    /// moved: a mouse message that finds it elsewhere is the player's.
    real_at: Option<DesktopCursor>,
}

impl State {
    const fn new() -> Self {
        State {
            frame: None,
            presents: 0,
            queue: VecDeque::new(),
            planned: Held { buttons: Vec::new(), keys: Vec::new() },
            held: Held { buttons: Vec::new(), keys: Vec::new() },
            next: 0,
            finished: None,
            cursor: None,
            real_at: None,
        }
    }

    /// A frame `size` pixels large is about to be presented: the steps of
    /// the input first in line to hand over now, each with what is held
    /// before and after it.
    ///
    /// An input taken for a frame of another size is dropped, as its
    /// positions no longer mean what they meant. What it was handed over
    /// already and would have let go of later, a modifier or a button held
    /// down, is let go of in its place, one frame each, as at a session's
    /// beginning: else it would stay held, and its client was told it
    /// was taken.
    fn present(&mut self, size: FrameSize) -> Vec<(Step, Held, Held)> {
        if size.is_empty() {
            return Vec::new();
        }
        self.presents += 1;
        self.frame = Some(size);
        let Some(q) = self.queue.front_mut() else { return Vec::new() };
        let number = q.number;
        if let Some(prev) = q.frame.filter(|&prev| prev != size) {
            let before = q.before.clone().unwrap_or_else(|| self.held.clone());
            let left = Held {
                buttons: self.held.buttons.iter().copied().filter(|b| !before.buttons.contains(b)).collect(),
                keys: self.held.keys.iter().copied().filter(|k| !before.keys.contains(k)).collect(),
            };
            log!(
                "input #{number}: dropped, the frame changed from {}x{} to {}x{} before it was handed over; letting go of {} it held",
                prev.width,
                prev.height,
                size.width,
                size.height,
                left.buttons.len() + left.keys.len()
            );
            q.frames = left.release().into();
            q.frame = None;
            // What it would have held is not held: plan again from what the game has.
            self.planned = self.held.clone();
            for step in self.queue.iter().flat_map(|q| q.frames.iter().flatten()) {
                self.planned.apply(step);
            }
        }
        let Some(q) = self.queue.front_mut() else { return Vec::new() };
        q.before.get_or_insert_with(|| self.held.clone());
        let steps = q.frames.pop_front().unwrap_or_default();
        if q.frames.is_empty() {
            self.queue.pop_front();
            self.finished = Some((number, self.presents));
        }
        let mut given = Vec::new();
        for step in steps {
            let before = self.held.clone();
            self.held.apply(&step);
            given.push((step, before, self.held.clone()));
        }
        given
    }
}

static STATE: Mutex<State> = Mutex::new(State::new());

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A position in a screenshot at `scale` percent as one in the frame, `frame`
/// pixels large: the middle of the pixels the screenshot's pixel stands for.
fn scale_up((x, y): Position, frame: FrameSize, scale: u32) -> Position {
    use super::screenshot::png::scaled;
    let up = |v: u32, side: u32| ((2 * v as u64 + 1) * side as u64 / (2 * scaled(side, scale) as u64)).min((side as u64).saturating_sub(1)) as u32;
    (up(x, frame.width), up(y, frame.height))
}

/// Takes an input: checks it against the frame presented last and queues it.
/// `action`'s positions are in a screenshot at `scale` percent of the frame.
pub fn take(from_remote: bool, mut action: Action, scale: u32) -> Result<Taken, Error> {
    if !from_remote {
        return Err(Error::new(Code::Unavailable, "only remote control gives input"));
    }
    super::screenshot::check_scale(scale)?;
    match &action {
        Action::Click { count, .. } => checks::count(*count)?,
        Action::Scroll { amount, .. } => checks::amount(*amount)?,
        Action::Keys { repeat, .. } => checks::repeat(*repeat)?,
        Action::Type(text) => checks::text(text)?,
        _ => {}
    }
    checks::modifiers(action.modifiers().iter().map(|k| (k.name, k.modifier())))?;
    let mut guard = state();
    let s = &mut *guard;
    let positions = action.positions();
    let frame = if positions.is_empty() {
        None
    } else {
        match s.frame {
            Some(frame) if !frame.is_empty() => Some(frame),
            _ => return Err(Error::new(Code::NotReady, "the game has not presented a frame yet")),
        }
    };
    if let Some(frame) = frame {
        let image = frame.scaled(scale);
        for at in positions {
            checks::position(at.0, at.1, image, scale)?;
            *at = scale_up(*at, frame, scale);
        }
    }
    let frames: VecDeque<Vec<Step>> = plan::frames(&action, &s.planned).into();
    frames.iter().flatten().for_each(|step| s.planned.apply(step));
    s.next += 1;
    s.queue.push_back(Queued { number: s.next, frames, frame, before: None });
    Ok(Taken(s.next))
}

/// Whether every input up to `taken` has been handed to the game and a frame
/// has run since the last of it.
pub fn handled(taken: Taken) -> bool {
    let s = state();
    s.finished.is_some_and(|(number, at)| number >= taken.0 && s.presents > at)
}

/// Where the game takes the cursor to be, and what remote control holds.
pub fn cursor(from_remote: bool) -> Result<Cursor, Error> {
    if !from_remote {
        return Err(Error::new(Code::Unavailable, "only remote control gives input"));
    }
    let s = state();
    let at = s.frame.and_then(|frame| window::cursor(s.cursor, frame));
    Ok(Cursor { at, buttons: s.held.buttons.clone(), keys: s.held.keys.clone() })
}

/// Which modifier keys remote control is currently holding down for the game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldModifiers {
    pub shift: bool,
    pub ctrl: bool,
}

/// Whether remote control has handed the game shift and ctrl as held: for
/// what reads the modifiers as a click comes (`ui::modifiers`), since the
/// keys given reach the window procedure without passing through the
/// message queue whose keys `GetKeyState` follows. A modifier is pressed a
/// frame before the click it modifies and let go a frame after it.
pub fn modifiers_held() -> HeldModifiers {
    let s = state();
    HeldModifiers { shift: s.held.key("shift"), ctrl: s.held.key("ctrl") }
}

/// Just before the main thread presents a frame `size` pixels large: hands
/// the game the next frame's steps of the input first in line.
pub fn presenting(size: FrameSize) {
    let (given, cursor) = {
        let mut s = state();
        let given = s.present(size);
        (given, s.cursor)
    };
    // Outside the lock: the window procedure the messages go through must not
    // find it held.
    let mut moved: Option<window::MovedCursor> = None;
    for (step, before, after) in &given {
        if let Some(m) = window::give(step, before, after, size, moved.map_or(cursor, |m| Some(m.client))) {
            moved = Some(m);
        }
    }
    if let Some(moved) = moved {
        let mut s = state();
        s.cursor = Some(moved.client);
        s.real_at = moved.desktop;
        VIRTUAL_CURSOR_ACTIVE.store(true, Ordering::Release);
    }
}

/// Remote control holds the cursor at `at`, in pixels of the window's client
/// area; with none, where it holds it already, or else in the middle of the
/// window, where it does not scroll the map. For a
/// hidden game, whose cursor no player's mouse moves (`crate::hidden`).
pub fn hold(at: Option<ClientCursor>) {
    let mut s = state();
    let Some(at) = at.or(s.cursor).or_else(|| window::middle(s.frame)) else { return };
    s.cursor = Some(at);
    s.real_at = window::real_cursor();
    VIRTUAL_CURSOR_ACTIVE.store(true, Ordering::Release);
}

/// A session begins: remote control lets go of everything it holds.
pub fn session_began() {
    let mut s = state();
    if s.planned == Held::default() {
        return;
    }
    let release = s.planned.release();
    s.planned = Held::default();
    s.next += 1;
    let number = s.next;
    log!("input: a session began; letting go of {} held", release.len());
    s.queue.push_back(Queued { number, frames: release.into(), frame: None, before: None });
}

/// A message Windows sends the game's window, not one input gave: whether
/// the game is to be kept from it. While the virtual cursor holds, a
/// mouse message with Windows' cursor where it was, and leaving the window,
/// are kept from the game; the player's mouse moving, or a button or the
/// wheel, hands the cursor back to the player.
pub fn real(message: u32) -> bool {
    if !VIRTUAL_CURSOR_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    const WM_MOUSELEAVE: u32 = 0x02a3;
    let mut s = state();
    if s.cursor.is_none() {
        VIRTUAL_CURSOR_ACTIVE.store(false, Ordering::Release);
        return false;
    }
    match message {
        WM_MOUSELEAVE => true,
        WM_MOUSEMOVE if window::real_cursor() == s.real_at => true,
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_MOUSEWHEEL | 0x020e => {
            log!("input: the player's mouse moved over the game; the cursor is the player's again");
            s.cursor = None;
            s.real_at = None;
            VIRTUAL_CURSOR_ACTIVE.store(false, Ordering::Release);
            false
        }
        _ => false,
    }
}

/// The refusals the framework words itself of input at screen positions.
pub mod checks {
    use eu4_harmony_remote::{Code, Error};

    /// Refuses a position off an image `size` pixels large: the frame,
    /// or a screenshot of it at `scale` percent.
    pub fn position(x: u32, y: u32, size: super::FrameSize, scale: u32) -> Result<(), Error> {
        if x >= size.width || y >= size.height {
            let image = if scale == 100 { "the frame".to_string() } else { format!("a screenshot at scale {scale}") };
            return Err(Error::new(Code::InvalidArgument, format!("{x}, {y} is off {image}, which is {} by {} pixels", size.width, size.height)));
        }
        Ok(())
    }

    /// Refuses a number of clicks that is not 1 to 3.
    pub fn count(count: u32) -> Result<(), Error> {
        within("count", count, 3, "clicks")
    }

    /// Refuses a number of notches that is not 1 to 100.
    pub fn amount(amount: u32) -> Result<(), Error> {
        within("amount", amount, 100, "notches")
    }

    /// Refuses a number of presses that is not 1 to 100.
    pub fn repeat(repeat: u32) -> Result<(), Error> {
        within("repeat", repeat, 100, "presses")
    }

    fn within(name: &str, value: u32, most: u32, what: &str) -> Result<(), Error> {
        if !(1..=most).contains(&value) {
            return Err(Error::new(Code::InvalidArgument, format!("{name} is 1 to {most} {what}; {value} is not")));
        }
        Ok(())
    }

    /// Refuses empty text.
    pub fn text(text: &str) -> Result<(), Error> {
        if text.is_empty() {
            return Err(Error::new(Code::InvalidArgument, "the text is empty"));
        }
        Ok(())
    }

    /// Refuses more than one key where one is held or let go.
    pub fn one_key(names: &[&str]) -> Result<(), Error> {
        if names.len() != 1 {
            return Err(Error::new(Code::InvalidArgument, format!("one key, not {}", names.join("+"))));
        }
        Ok(())
    }

    /// Refuses a modifier that is not ctrl, shift, alt or win (`modifier` says
    /// whether the key named is one).
    pub fn modifiers<'a>(keys: impl IntoIterator<Item = (&'a str, bool)>) -> Result<(), Error> {
        for (name, modifier) in keys {
            if !modifier {
                return Err(Error::new(Code::InvalidArgument, format!("{name} is no modifier; the modifiers are ctrl, shift, alt and win")));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn positions_are_on_the_image_and_numbers_in_their_ranges() {
            let hd = super::super::FrameSize::new(1920, 1080);
            assert!(position(0, 0, hd, 100).is_ok() && position(1919, 1079, hd, 100).is_ok());
            assert_eq!(position(1920, 5, hd, 100).unwrap_err().message, "1920, 5 is off the frame, which is 1920 by 1080 pixels");
            assert_eq!(
                position(5, 540, super::super::FrameSize::new(960, 540), 50).unwrap_err().message,
                "5, 540 is off a screenshot at scale 50, which is 960 by 540 pixels"
            );
            assert!(count(1).is_ok() && count(3).is_ok());
            assert_eq!(count(4).unwrap_err().message, "count is 1 to 3 clicks; 4 is not");
            assert_eq!(amount(0).unwrap_err().code, Code::InvalidArgument);
            assert!(repeat(100).is_ok() && repeat(101).is_err());
            assert_eq!(text("").unwrap_err().message, "the text is empty");
            assert_eq!(one_key(&["ctrl", "s"]).unwrap_err().message, "one key, not ctrl+s");
            assert!(one_key(&["shift"]).is_ok());
            assert!(modifiers([("ctrl", true), ("shift", true)]).is_ok());
            assert_eq!(modifiers([("ctrl", true), ("s", false)]).unwrap_err().message, "s is no modifier; the modifiers are ctrl, shift, alt and win");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screenshot_s_pixel_is_the_middle_of_the_frame_s_pixels_it_stands_for() {
        assert_eq!(scale_up((0, 0), FrameSize::new(3840, 2160), 50), (1, 1));
        assert_eq!(scale_up((1919, 1079), FrameSize::new(3840, 2160), 50), (3839, 2159));
        assert_eq!(scale_up((100, 200), FrameSize::new(3840, 2160), 100), (100, 200));
        assert_eq!(scale_up((0, 0), FrameSize::new(1920, 1080), 1), (50, 49));
    }

    #[test]
    fn an_input_dropped_for_another_frame_size_lets_go_of_what_it_held() {
        let shift = Key::named("shift").unwrap();
        let mut s = State::new();
        let frame = FrameSize::new(1920, 1080);
        let drag = Action::Drag { from: (10, 10), to: (500, 10), button: Button::Left, modifiers: vec![shift] };
        let frames: VecDeque<Vec<Step>> = plan::frames(&drag, &s.planned).into();
        frames.iter().flatten().for_each(|step| s.planned.apply(step));
        s.queue.push_back(Queued { number: 1, frames, frame: Some(frame), before: None });
        // Shift down, the move to the start, the button down.
        for _ in 0..3 {
            s.present(frame);
        }
        assert_eq!(s.held, Held { buttons: vec![Button::Left], keys: vec![shift] });
        // The window changes size: the rest of the drag goes, and what it
        // held is let go of, a frame each. A second resize mid-release must
        // not re-drop the remaining release steps (`q.frame` is now `None`).
        let resized = FrameSize::new(1280, 720);
        let resized_again = FrameSize::new(1600, 900);
        let mut given: Vec<Step> = s.present(resized).into_iter().map(|(step, _, _)| step).collect();
        given.extend(s.present(resized_again).into_iter().map(|(step, _, _)| step));
        assert_eq!(given, [Step::Button(Button::Left, false), Step::Key(shift, false)]);
        assert_eq!(s.held, Held::default());
        assert_eq!(s.planned, Held::default());
        assert!(s.queue.is_empty());
        assert_eq!(s.finished, Some((1, s.presents)));
        // An input dropped before any of it was handed over gives nothing.
        let click = Action::Click { at: (10, 10), button: Button::Left, count: 1, modifiers: vec![shift] };
        s.queue.push_back(Queued { number: 2, frames: plan::frames(&click, &s.planned).into(), frame: Some(frame), before: None });
        assert!(s.present(resized).is_empty());
        assert!(s.queue.is_empty() && s.held == Held::default());
    }

    #[test]
    fn positionless_inputs_survive_frame_size_changes() {
        let mut s = State::new();
        let text = Action::Type("hi".to_string());
        let frames: VecDeque<Vec<Step>> = plan::frames(&text, &s.planned).into();
        frames.iter().flatten().for_each(|step| s.planned.apply(step));
        s.queue.push_back(Queued { number: 1, frames, frame: None, before: None });

        let first: Vec<Step> = s.present(FrameSize::new(1920, 1080)).into_iter().map(|(step, _, _)| step).collect();
        let second: Vec<Step> = s.present(FrameSize::new(1280, 720)).into_iter().map(|(step, _, _)| step).collect();
        assert_eq!(first, [Step::Text('h')]);
        assert_eq!(second, [Step::Text('i')]);
        assert!(s.queue.is_empty());
        assert_eq!(s.finished, Some((1, s.presents)));
    }

    #[test]
    fn a_click_s_modifiers_are_held_from_before_its_button_is_pressed_to_after_it_is_let_go() {
        let (shift, ctrl) = (Key::named("shift").unwrap(), Key::named("ctrl").unwrap());
        let mut s = State::new();
        let frame = FrameSize::new(1920, 1080);
        let click = Action::Click { at: (10, 10), button: Button::Left, count: 1, modifiers: vec![shift, ctrl] };
        s.queue.push_back(Queued { number: 1, frames: plan::frames(&click, &s.planned).into(), frame: Some(frame), before: None });
        let mut buttons = 0;
        while !s.queue.is_empty() {
            for (step, before, after) in s.present(frame) {
                if let Step::Button(_, _) = step {
                    buttons += 1;
                    for held in [&before, &after] {
                        assert!(held.key("shift") && held.key("ctrl"), "{step:?} with {held:?}");
                    }
                }
            }
        }
        assert_eq!(buttons, 2, "pressed and let go");
        assert_eq!(s.held, Held::default(), "the modifiers are let go after the click");
    }

    #[test]
    fn zero_sized_presents_are_ignored_and_never_underflow_scale_up() {
        let mut s = State::new();
        assert!(s.present(FrameSize::new(0, 0)).is_empty());
        assert_eq!(s.frame, None);
        assert_eq!(s.presents, 0);
        assert!(s.present(FrameSize::new(1920, 0)).is_empty());
        assert_eq!(s.frame, None);

        let hd = FrameSize::new(1920, 1080);
        s.present(hd);
        assert_eq!(s.frame, Some(hd));
        assert!(s.present(FrameSize::new(0, 0)).is_empty());
        assert_eq!(s.frame, Some(hd));
        assert_eq!(scale_up((0, 0), FrameSize::new(0, 0), 100), (0, 0));
        assert!(FrameSize::new(0, 1080).is_empty() && !hd.is_empty());
        assert_eq!(hd.scaled(50), FrameSize::new(960, 540));
    }

    #[test]
    fn cursor_newtypes_unpack_signed_lparam_measure_distance_and_scale_to_gui() {
        let neg_lparam = ((-20i16 as u16 as isize) << 16) | (-10i16 as u16 as isize);
        let c = ClientCursor::from_lparam(neg_lparam);
        assert_eq!(c.xy(), [-10, -20]);
        assert_eq!(c.manhattan_distance(ClientCursor::new(-6, -15)), 9);
        assert_eq!(ClientCursor::new(i32::MAX, 0).manhattan_distance(ClientCursor::new(i32::MIN, 0)), i32::MAX);
        assert_eq!(DesktopCursor::new(1920, -10).xy(), [1920, -10]);

        assert_eq!(GameCursor::from_raw([1921, 1101]).to_gui([0.5, 0.5]), GuiPos::new(960, 550));
        assert_eq!(GameCursor::from_raw([536, 286]).to_gui([1.0, 1.0]), GuiPos::new(536, 286));
    }

    #[test]
    fn resolve_game_cursor_guards_inactive_window_and_uses_native_source() {
        let mut flag_checked = false;
        let mut active_checked = false;
        let mut called = false;
        assert_eq!(
            resolve_game_cursor(
                Some(ClientCursor::new(320, 240)),
                || {
                    flag_checked = true;
                    Some(true)
                },
                || {
                    active_checked = true;
                    false
                },
                || {
                    called = true;
                    Some(GameCursor::from_raw([0, 0]))
                },
            ),
            Some(GameCursor::from_raw([320, 240]))
        );
        assert!(
            !flag_checked && !active_checked && !called,
            "virtual cursor takes precedence without reading WINDOWS_CURSOR, checking active window, or invoking 0x14e5e50"
        );

        // Unreadable WINDOWS_CURSOR fails closed without calling GetActiveWindow or 0x14e5e50.
        assert_eq!(
            resolve_game_cursor(
                None,
                || None,
                || {
                    active_checked = true;
                    true
                },
                || {
                    called = true;
                    Some(GameCursor::from_raw([1, 2]))
                },
            ),
            None
        );
        assert!(!active_checked && !called, "unreadable WINDOWS_CURSOR must fail closed");

        // Mid-day after WM_KILLFOCUS before SDL pumps FOCUS_LOST: WINDOWS_CURSOR
        // is still set while GetActiveWindow() is no longer the game window.
        // Calling 0x14e5e50 then would read an uninitialized GetWindowRect.
        assert_eq!(
            resolve_game_cursor(
                None,
                || Some(true),
                || {
                    active_checked = true;
                    false
                },
                || {
                    called = true;
                    Some(GameCursor::from_raw([999, 999]))
                },
            ),
            None
        );
        assert!(active_checked && !called, "must not call 0x14e5e50 when WINDOWS_CURSOR is set but window is inactive");

        // Active windowed game: delegates to 0x14e5e50 so L1 frames share the
        // exact windowed border offset that 0x1415390 and 0x14e9a70 used.
        assert_eq!(
            resolve_game_cursor(
                None,
                || Some(true),
                || true,
                || {
                    called = true;
                    Some(GameCursor::from_raw([804, 455]))
                },
            ),
            Some(GameCursor::from_raw([804, 455]))
        );
        assert!(called);

        // Unfocused after SDL pumped FOCUS_LOST: 0x14e5e50 reads SDL_GetMouseState
        // (does not call GetActiveWindow), matching full frames.
        active_checked = false;
        called = false;
        assert_eq!(
            resolve_game_cursor(
                None,
                || Some(false),
                || {
                    active_checked = true;
                    false
                },
                || {
                    called = true;
                    Some(GameCursor::from_raw([800, 450]))
                },
            ),
            Some(GameCursor::from_raw([800, 450]))
        );
        assert!(!active_checked && called);
    }
}
