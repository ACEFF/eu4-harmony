//! Edit boxes, a character at a time. The game's text editor (inside the
//! box, [`eu4_harmony_core_native::objects::GuiEditor`]) keeps its text as a `std::string` and its
//! caret as a line and a byte column within it; every operation moved, cut
//! and deleted single bytes, which splits a UTF-8 sequence. Here
//! each one moves over, cuts before or deletes a whole character
//! (docs/game/interface/text-input.md §2):
//!
//! - Left (0x15384d0) and Right (0x15385a0) step over a whole character;
//!   Backspace (0x1538db0) and Delete (0x1538f30) erase all of its bytes
//!   before the game erases the last one;
//! - a click (0x15361f0), Up (0x15387d0) and Down (0x1538870) keep their
//!   byte column, which can fall inside a character, so they end on the
//!   start of that character;
//! - the length cuts in InsertAtCaret, Append and Prepend, and the line fit
//!   of multi-line boxes (0x1537210), end before a character they would split;
//! - the forbidden-character filter (0xb19590) compares characters, not
//!   bytes, so it no longer strips continuation bytes that happen to equal
//!   `£`, `¤` or `§`;
//! - paste and copy go through SDL's clipboard, which is UTF-8, so text is
//!   converted to and from the game's encoding on the way;
//! - keys (0x15366c0): plain Home and End move instead of selecting, and
//!   Shift with Left or Right selects a character.
use super::breaks;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::objects::{
    gui::functions::{EDITOR_SELECT_LEFT, EDITOR_SELECT_RIGHT},
    GuiEditor,
};
use eu4_harmony_core_native::points::{Function, GameFunction, Point};
use std::cell::RefCell;

const LINE_COL_TO_INDEX: GameFunction<3> = GameFunction::at(0x153aa90);
const SET_CARET: GameFunction<2> = GameFunction::at(0x1536f50);
const ERASE_AT: GameFunction<2> = GameFunction::at(0x153ab90);
const LEFT: usize = 0x15384d6;
const LEFT_LINE_START: usize = 0x15384eb;
const LEFT_MOVED: usize = 0x1538513;
const RIGHT: usize = 0x1538616;
const RIGHT_SET: usize = 0x153861c;
const BACKSPACE: usize = 0x1538e5f;
const BACKSPACE_ERASE: usize = 0x1538e65;
const DELETE: usize = 0x1538fbe;
const DELETE_ERASE: usize = 0x1538fc3;
const CLICK: usize = 0x153646f;
const CLICK_DONE: usize = 0x1536479;
const UP: usize = 0x15387d0;
const DOWN: usize = 0x1538870;
const INSERT_CUT: usize = 0x153a979;
const INSERT_CUT_DONE: usize = 0x153a981;
const APPEND_CUT: usize = 0x153a2e4;
const APPEND_CUT_DONE: usize = 0x153a2ec;
const PREPEND_CUT: usize = 0x153a6f5;
const PREPEND_CUT_DONE: usize = 0x153a6fd;
const FIT_PREFIX: usize = 0x1537210;
const REMOVE_CHARS: usize = 0xb19590;
const PASTE_GET: usize = 0x1539250;
const PASTE_GOT: usize = 0x1539255;
const COPY_SET: usize = 0x1539604;
const COPY_DONE: usize = 0x1539609;
const KEY_UNMATCHED: usize = 0x1536a31;
const KEY_NEXT: usize = 0x1536a38;
const KEY_HANDLED: usize = 0x1536b54;

static GET_CLIPBOARD: Function<GetText> = Function::new();
static SET_CLIPBOARD: Function<SetText> = Function::new();
static SDL_FREE: Function<Free> = Function::new();
static ORIGINAL_FIT: Function<Fit> = Function::new();
static ORIGINAL_REMOVE: Function<RemoveChars> = Function::new();

// What the edit box operations do to the text, worked out without the game.

/// The column Left moves to, from `column` on the line starting at byte
/// `line_start`: the start of the character before the caret, or of the one
/// the caret lies inside, or the end of the text when the caret lies past it.
/// Backspace leaves the caret one byte into the character after the one it
/// erased (or past the end of the text), so the Left it calls lands on the
/// erased character's place.
pub fn left_column_in(text: &[u8], line_start: usize, column: usize) -> usize {
    let at = line_start + column;
    if at > text.len() {
        return text.len().saturating_sub(line_start);
    }
    column - game_text::previous_len(text, at).clamp(1, column.max(1))
}

/// The index Right moves to from `index`: past the character there.
pub fn right_index_in(text: &[u8], index: usize) -> usize {
    index + game_text::len_at(text, index).max(1)
}

/// A byte span inside an edit-box buffer: starting byte offset and byte length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteSpan {
    pub start: usize,
    pub len: usize,
}

/// Backspace at `index`: where the character before it starts and how many
/// bytes it has.
pub fn backspace_in(text: &[u8], index: usize) -> ByteSpan {
    let len = game_text::previous_len(text, index).max(1);
    ByteSpan { start: index.saturating_sub(len), len }
}

/// Delete at `index`: how many bytes the character there has.
pub fn delete_in(text: &[u8], index: usize) -> usize {
    game_text::len_at(text, index).max(1)
}

/// How many bytes of `line` a multi-line box shows on one line, from the
/// game's `count` of bytes that fit: never splitting a character, at least
/// the first character, and, when the text goes on, ending where a line may
/// break if there is such a place.
pub fn fit_in(line: &[u8], count: i32) -> i32 {
    match game_text::floor_boundary(line, count.max(0) as usize) {
        0 if count > 0 && !line.is_empty() => game_text::len_at(line, 0) as i32,
        end if end < line.len() => breaks::last_at_or_before(line, end).unwrap_or(end) as i32,
        end => end as i32,
    }
}

/// `text` without the characters `forbidden` has (read up to its NUL, as the
/// game does), shifted down in place; returns the new length.
pub fn remove_in(text: &mut [u8], forbidden: &[u8]) -> usize {
    let forbidden = &forbidden[..forbidden.iter().position(|&b| b == 0).unwrap_or(forbidden.len())];
    let forbidden: Vec<char> = game_text::chars(forbidden).map(|(c, _)| c).collect();
    // Read from a copy: the loop shifts `text` down while it goes.
    let read = text.to_vec();
    let mut write = 0;
    for (c, range) in game_text::chars(&read) {
        if !forbidden.contains(&c) {
            let len = range.len();
            text.copy_within(range, write);
            write += len;
        }
    }
    write
}

// The hooks, on the game's editor.

/// The caret's line and byte column.
unsafe fn caret(editor: GuiEditor) -> (usize, usize) {
    (editor.line_raw() as usize, editor.column_raw() as usize)
}

/// Where a line and column are in the text, as the editor counts (it never
/// goes past the end of the text).
fn index_of(editor: GuiEditor, line: usize, column: usize) -> eu4_harmony_core_base::Result<usize> {
    let m = eu4_harmony_core_native::hooked_memory();
    LINE_COL_TO_INDEX.call(&m, [editor.addr(), line, column]).map(|i| i as u32 as usize)
}

fn erase(editor: GuiEditor, at: usize, count: usize) -> eu4_harmony_core_base::Result<()> {
    let m = eu4_harmony_core_native::hooked_memory();
    for _ in 0..count {
        ERASE_AT.call(&m, [editor.addr(), at])?;
    }
    Ok(())
}

/// The column Left moves to from a column that is not 0.
fn left_column(editor: GuiEditor) -> u32 {
    let (line, column) = unsafe { caret(editor) };
    let line_start = index_of(editor, line, 0).unwrap_or_else(|e| eu4_harmony_core_base::fatal(&format!("edit box left: {e}")));
    let text = editor.text();
    left_column_in(unsafe { text.raw_bytes() }, line_start, column) as u32
}

/// The index Right moves to from `index`.
fn right_index(editor: GuiEditor, index: u32) -> u32 {
    let text = editor.text();
    right_index_in(unsafe { text.raw_bytes() }, index as usize) as u32
}

/// Before Backspace erases the byte before `index` and calls Left: erases
/// the rest of the character that byte ends and moves the caret back by as
/// many bytes. Returns where the game's own erase then goes.
fn backspace_prepare(editor: GuiEditor, index: u32) -> u32 {
    let span = {
        let text = editor.text();
        backspace_in(unsafe { text.raw_bytes() }, index as usize)
    };
    if span.len > 1 {
        if let Err(e) = erase(editor, span.start, span.len - 1) {
            eu4_harmony_core_base::fatal(&format!("edit box backspace: {e}"));
        }
        unsafe {
            let column = editor.column_raw();
            editor.set_column_raw(column.saturating_sub(span.len as u16 - 1));
        }
    }
    span.start as u32
}

/// Before Delete erases the byte at `index`: erases the rest of the
/// character it starts. Returns `index`.
fn delete_prepare(editor: GuiEditor, index: u32) -> u32 {
    let len = {
        let text = editor.text();
        delete_in(unsafe { text.raw_bytes() }, index as usize)
    };
    if len > 1 {
        if let Err(e) = erase(editor, index as usize + 1, len - 1) {
            eu4_harmony_core_base::fatal(&format!("edit box delete: {e}"));
        }
    }
    index
}

/// A click's byte column in a line (`std::string*`), moved back to the start
/// of the character it falls in.
fn line_column(line: *const u8, column: u32) -> u32 {
    game_text::floor_boundary(unsafe { game_string::text(line) }, column as usize) as u32
}

/// Up and Down kept the byte column; the caret goes back to the start of the
/// character it fell in.
fn snap_caret(call: &mut Call) {
    // Up or Down faulted: no caret to snap.
    if call.faulted() {
        return;
    }
    let Some(editor) = GuiEditor::from_addr(call.arg(0)) else {
        return;
    };
    let result = (|| -> eu4_harmony_core_base::Result<()> {
        let (line, column) = unsafe { caret(editor) };
        let at = index_of(editor, line, column)?;
        let start = {
            let text = editor.text();
            game_text::floor_boundary(unsafe { text.raw_bytes() }, at)
        };
        if start != at {
            let m = call.memory();
            SET_CARET.call(&m, [editor.addr(), start])?;
            // The editor's own "caret moved" method, as Up and Down end.
            m.call(editor.vslot(&m, GuiEditor::CARET_MOVED)?, &[editor.addr()])?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        eu4_harmony_core_base::fatal(&format!("edit box caret: {e}"));
    }
}

/// How many bytes of a `std::string` to keep when it is cut to `count`.
fn cut(string: *const u8, count: u32) -> u32 {
    game_text::floor_boundary(unsafe { game_string::text(string) }, count as usize) as u32
}

type Fit = unsafe extern "C" fn(usize, usize) -> i32;
type RemoveChars = unsafe extern "C" fn(*mut u8, *const u8) -> u8;

/// The bytes of a line (`std::string*`) that fit a multi-line box's width
/// ([`fit_in`]). The caller (0x1537480) breaks a line at the last space before
/// them, and with no space, as in Chinese, right at them, which cut Latin
/// names in two (the country history window lays its text out in such a box).
#[called_by_game]
unsafe extern "C" fn fit_prefix(inner: usize, line: usize) -> i32 {
    let original = ORIGINAL_FIT.get();
    let count = original(inner, line);
    eu4_harmony_core_base::guarded("edit box line fit", || fit_in(game_string::text(line as *const u8), count))
}

/// Removes from `text` (`std::string*`) every character found in `chars`
/// (`std::string*`). Returns whether the text got shorter.
#[called_by_game]
unsafe extern "C" fn remove_chars(text: *mut u8, chars: *const u8) -> u8 {
    let bytes = game_string::text_mut(text);
    let len = remove_in(bytes, game_string::text(chars));
    let shorter = len < bytes.len();
    if shorter {
        game_string::truncate(text, len);
    }
    shorter as u8
}

thread_local! {
    /// The pasted text, until the next paste: [`paste_text`] returns a
    /// pointer into it, and the game copies the text at once.
    static PASTE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

type GetText = unsafe extern "C" fn() -> *mut u8;
type SetText = unsafe extern "C" fn(*const u8) -> i32;
type Free = unsafe extern "C" fn(*mut u8);

/// SDL's clipboard text in the game's encoding, NUL-terminated.
fn paste_text() -> *const u8 {
    unsafe {
        let (get, free) = (GET_CLIPBOARD.get(), SDL_FREE.get());
        let utf8 = get();
        let mut converted = if utf8.is_null() { Vec::new() } else { game_text::from_str(&String::from_utf8_lossy(game_text::up_to_nul(utf8, 1 << 20))) };
        if !utf8.is_null() {
            free(utf8);
        }
        converted.push(0);
        PASTE.with(|p| {
            *p.borrow_mut() = converted;
            p.borrow().as_ptr()
        })
    }
}

/// Puts the selection (`text`, in the game's encoding) on SDL's clipboard.
fn copy_text(text: *const u8) -> i32 {
    unsafe {
        let set = SET_CLIPBOARD.get();
        let mut utf8 = game_text::to_utf8(game_text::up_to_nul(text, 1 << 20)).into_bytes();
        utf8.push(0);
        set(utf8.as_ptr())
    }
}

mid_hook! {
    /// Replaces `movzx eax, word [rcx+0x54]; mov rdi, rcx; test ax, ax; je;
    /// dec ax; mov [rcx+0x54], ax`.
    LEFT_HOOK(ctx) -> AtLineStart = LEFT_LINE_START, Done = LEFT_MOVED => {
        ctx.rdi = ctx.rcx;
        let Some(editor) = GuiEditor::from_addr(ctx.rcx) else {
            ctx.set_eax(0);
            return Exit::AtLineStart;
        };
        let col = unsafe { editor.column_raw() };
        ctx.set_eax(col as u32);
        if col == 0 {
            Exit::AtLineStart
        } else {
            let next = left_column(editor);
            ctx.set_eax(next);
            unsafe { editor.set_column_raw(next as u16) };
            Exit::Done
        }
    }
}

mid_hook! {
    /// Replaces `mov ebx, 0x63; mov ecx, ebx`, where the key handler goes on to
    /// its Ctrl shortcuts once no plain key matched (key code at `[rsi]`,
    /// modifiers at `[rsi+8]`, 4 for Shift; the editor in `rdi`). Shift with
    /// Left or Right selects a character with the editor's own methods
    /// [`GuiEditor::SELECT_LEFT`] and [`GuiEditor::SELECT_RIGHT`], which the game never called, so
    /// those keys used to fall through to the map.
    SHIFT_ARROW_HOOK(ctx) -> Next = KEY_NEXT, Handled = KEY_HANDLED => {
        if unsafe { *((ctx.rsi + 8) as *const u32) } == 4 {
            let key = unsafe { *(ctx.rsi as *const u32) };
            if key == 0x4000_0050 || key == 0x4000_004f {
                let slot = if key == 0x4000_0050 { GuiEditor::SELECT_LEFT } else { GuiEditor::SELECT_RIGHT };
                if let Some(editor) = GuiEditor::from_addr(ctx.rdi) {
                    unsafe {
                        if let Some(method) = editor.vslot_raw(slot) {
                            let f: unsafe extern "C" fn(usize) = std::mem::transmute(method);
                            f(editor.addr());
                        }
                    }
                }
                return Exit::Handled;
            }
        }
        ctx.set_ebx(0x63);
        ctx.set_ecx(0x63);
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `mov rcx, rdi; lea edx, [rax+1]` before SetCaretFromIndex.
    RIGHT_HOOK(ctx) -> Done = RIGHT_SET => {
        if let Some(editor) = GuiEditor::from_addr(ctx.rdi) {
            ctx.set_edx(right_index(editor, ctx.eax()));
        }
        ctx.rcx = ctx.rdi;
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `mov rcx, rdi; lea edx, [rax-1]` before EraseAt.
    BACKSPACE_HOOK(ctx) -> Done = BACKSPACE_ERASE => {
        if let Some(editor) = GuiEditor::from_addr(ctx.rdi) {
            ctx.set_edx(backspace_prepare(editor, ctx.eax()));
        }
        ctx.rcx = ctx.rdi;
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `mov edx, eax; mov rcx, rbx` before EraseAt.
    DELETE_HOOK(ctx) -> Done = DELETE_ERASE => {
        if let Some(editor) = GuiEditor::from_addr(ctx.rbx) {
            ctx.set_edx(delete_prepare(editor, ctx.eax()));
        }
        ctx.rcx = ctx.rbx;
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `mov [r15+0x56], ax; mov [r15+0x54], si`: line in `ax`, byte
    /// column in `si`, the line's record (`std::string` first) in `rdi`.
    CLICK_HOOK(ctx) -> Done = CLICK_DONE => {
        let col = line_column(ctx.rdi as *const u8, ctx.esi());
        ctx.set_esi(col);
        if let Some(editor) = GuiEditor::from_addr(ctx.r15) {
            unsafe {
                editor.set_line_raw(ctx.rax as u16);
                editor.set_column_raw(col as u16);
            }
        }
        Exit::Done
    }
}

/// The three length cuts replace `cmp edx, ecx; cmovle ecx, edx; mov r8d,
/// ecx`, with the text being cut (`std::string*`) in `rdi` or `rbx`.
macro_rules! cut_hook {
    ($name:ident, $field:ident, $done:expr) => {
        mid_hook! {
            $name(ctx) -> Done = $done => {
                let count = (ctx.ecx() as i32).min(ctx.edx() as i32) as u32;
                let kept = cut(ctx.$field as *const u8, count);
                ctx.set_ecx(kept);
                ctx.set_r8d(kept);
                Exit::Done
            }
        }
    };
}
cut_hook!(INSERT_CUT_HOOK, rdi, INSERT_CUT_DONE);
cut_hook!(APPEND_CUT_HOOK, rbx, APPEND_CUT_DONE);
cut_hook!(PREPEND_CUT_HOOK, rbx, PREPEND_CUT_DONE);

mid_hook! {
    /// Replaces `call SDL_GetClipboardText`: the text goes to `rax`.
    PASTE_HOOK(ctx) -> Done = PASTE_GOT => {
        ctx.rax = paste_text() as usize;
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `call SDL_SetClipboardText` (text in `rcx`); the result goes to
    /// `rax`.
    COPY_HOOK(ctx) -> Done = COPY_DONE => {
        ctx.set_eax(copy_text(ctx.rcx as *const u8) as u32);
        Exit::Done
    }
}

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(LINE_COL_TO_INDEX, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "editor line and column to index"),
        Point::keep(SET_CARET, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c", "editor caret from index"),
        Point::keep(ERASE_AT, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c", "editor erase at"),
        Point::mid_hook(LEFT, "0f b7 41 54 48 8b f9 66 85 c0 74 09 66 ff c8 66 89 41 54", "editor left", &LEFT_HOOK).uses(&[GuiEditor::COLUMN]),
        Point::keep(LEFT_LINE_START, "48 8b 01 48 89 5c 24 30", "editor left at line start"),
        Point::keep(LEFT_MOVED, "0f b7 47 54 48 8d 4f 70", "editor left moved").uses(&[GuiEditor::COLUMN]),
        Point::mid_hook(RIGHT, "48 8b cf 8d 50 01", "editor right", &RIGHT_HOOK),
        Point::keep(RIGHT_SET, "e8 2f e9 ff ff", "editor right sets the caret"),
        Point::mid_hook(BACKSPACE, "48 8b cf 8d 50 ff", "editor backspace", &BACKSPACE_HOOK),
        Point::keep(BACKSPACE_ERASE, "e8 26 1d 00 00 48 8b 07 48 8b cf ff 90 d8 00 00 00", "editor backspace erases and moves left"),
        Point::mid_hook(DELETE, "8b d0 48 8b cb", "editor delete", &DELETE_HOOK),
        Point::keep(DELETE_ERASE, "e8 c8 1b 00 00", "editor delete erases"),
        Point::mid_hook(CLICK, "66 41 89 47 56 66 41 89 77 54", "editor click", &CLICK_HOOK).uses(&[GuiEditor::LINE, GuiEditor::COLUMN]),
        Point::keep(CLICK_DONE, "4c 8d 5c 24 60", "editor click done"),
        // The click loop's line record: its length is the string size at +0x10.
        Point::keep(0x153645busize, "8b 47 10", "editor click line length"),
        Point::observe(UP, "40 56 48 83 ec 20 0f b7 41 56 48 8b f1 66 85 c0", "editor up", 1, None, Some(snap_caret)).uses(&[GuiEditor::LINE]),
        Point::observe(DOWN, "48 89 5c 24 18 56 48 83 ec 20 48 8b f1 48 8d 15", "editor down", 1, None, Some(snap_caret)),
        Point::mid_hook(INSERT_CUT, "3b d1 0f 4e ca 44 8b c1", "editor insert length cut", &INSERT_CUT_HOOK),
        Point::keep(INSERT_CUT_DONE, "4c 39 47 10", "editor insert cut done"),
        Point::mid_hook(APPEND_CUT, "3b d1 0f 4e ca 44 8b c1", "editor append length cut", &APPEND_CUT_HOOK),
        Point::keep(APPEND_CUT_DONE, "4c 39 43 10", "editor append cut done"),
        Point::mid_hook(PREPEND_CUT, "3b d1 0f 4e ca 44 8b c1", "editor prepend length cut", &PREPEND_CUT_HOOK),
        Point::keep(PREPEND_CUT_DONE, "4c 39 43 10", "editor prepend cut done"),
        Point::replace(FIT_PREFIX, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "editor line fit", fit_prefix as Fit, &ORIGINAL_FIT),
        Point::replace(
            REMOVE_CHARS,
            "40 53 56 57 41 54 48 83 ec 48 48 83 7a 18 10 4c",
            "remove forbidden characters",
            remove_chars as RemoveChars,
            &ORIGINAL_REMOVE,
        ),
        Point::mid_hook(PASTE_GET, "e8 3b b2 1f 00", "editor paste reads the clipboard", &PASTE_HOOK),
        Point::keep(PASTE_GOT, "48 c7 44 24 20 00 00 00 00", "editor paste copies the text"),
        Point::mid_hook(COPY_SET, "e8 b7 c1 1f 00", "editor copy writes the clipboard", &COPY_HOOK),
        Point::keep(COPY_DONE, "48 8d 4c 24 20", "editor copy done"),
        // The key handler (0x15366c0): plain Home and End called the methods
        // that select to the line's start and end, whose "select" argument is
        // ignored, so they always selected. They now call the ones that move.
        Point::keep(0x15366dausize, "40 b5 01 8b 02 85 c0", "editor key handled flag and key code"),
        Point::write(0x15369d9usize, "ff 90 d8 01 00 00", "editor Home moves", "ff 90 e0 01 00 00"),
        Point::write(0x1536a26usize, "ff 90 e8 01 00 00", "editor End moves", "ff 90 f0 01 00 00"),
        Point::mid_hook(KEY_UNMATCHED, "bb 63 00 00 00 8b cb", "editor Shift with Left or Right", &SHIFT_ARROW_HOOK),
        Point::keep(KEY_NEXT, "e8 ff 43 51 00", "editor Ctrl+C key"),
        Point::keep(KEY_HANDLED, "40 0f b6 c5", "editor key handled"),
        // The methods that select a character to the left and to the right.
        Point::keep(EDITOR_SELECT_LEFT, "40 53 48 83 ec 20 48 8b 01 48 8b d9", "editor select left"),
        Point::keep(EDITOR_SELECT_RIGHT, "40 53 48 83 ec 20 48 8b 01 48 8b d9", "editor select right"),
        Point::keep(c"SDL_GetClipboardText", "48 ff 25 59 bd 87 00", "SDL clipboard read").recorded(GET_CLIPBOARD.slot()),
        Point::keep(c"SDL_SetClipboardText", "48 ff 25 21 aa 87 00", "SDL clipboard write").recorded(SET_CLIPBOARD.slot()),
        Point::keep(c"SDL_free", "48 ff 25 99 ac 87 00", "SDL free").recorded(SDL_FREE.slot()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the game's Backspace does with the hooks: erase all but the last
    /// byte of the character before the caret and move the caret back by as
    /// many, erase that byte, then call Left.
    fn backspace(text: &mut Vec<u8>, column: &mut usize) {
        let span = backspace_in(text, *column);
        text.drain(span.start..span.start + span.len - 1);
        *column -= span.len - 1;
        text.remove(span.start);
        *column = left_column_in(text, 0, *column);
    }

    #[test]
    fn backspace_erases_whole_characters_at_the_end_and_in_the_middle() {
        // "朝鲜" with two Backspaces left "œ" (the 0x9C of 朝) when Left
        // measured the character before a caret past the end of the text.
        let mut text = "朝鲜".as_bytes().to_vec();
        let mut column = text.len();
        backspace(&mut text, &mut column);
        assert_eq!((text.as_slice(), column), ("朝".as_bytes(), 3));
        backspace(&mut text, &mut column);
        assert_eq!((text.as_slice(), column), (&b""[..], 0));
        // In the middle, before a Chinese and before a Latin character.
        for (before, after) in [("朝鲜中", "朝中"), ("朝鲜abc", "朝abc")] {
            let mut text = before.as_bytes().to_vec();
            let mut column = "朝鲜".len();
            backspace(&mut text, &mut column);
            assert_eq!((text.as_slice(), column), (after.as_bytes(), 3));
        }
    }

    #[test]
    fn left_and_right_step_over_whole_characters() {
        let text = "朝a鲜".as_bytes();
        assert_eq!(left_column_in(text, 0, 7), 4);
        assert_eq!(left_column_in(text, 0, 4), 3);
        assert_eq!(left_column_in(text, 0, 3), 0);
        // On a later line, past the end of the text.
        assert_eq!(left_column_in(text, 3, 9), 4);
        assert_eq!([0, 3, 4, 7].map(|at| right_index_in(text, at)), [3, 4, 7, 8]);
        assert_eq!(delete_in(text, 0), 3);
        assert_eq!(delete_in(text, 3), 1);
    }

    #[test]
    fn a_line_fits_whole_characters_and_breaks_where_it_may() {
        let line = game_text::from_str("由于Yuanzhang被");
        // The game's count cuts inside 由: at least that character.
        assert_eq!(fit_in(&line, 1), 3);
        // Inside "Yuanzhang": back to before it.
        assert_eq!(fit_in(&line, 8), 6);
        // All of it fits.
        assert_eq!(fit_in(&line, line.len() as i32), line.len() as i32);
    }

    #[test]
    fn forbidden_characters_go_whole_and_continuation_bytes_stay() {
        // 称 is E7 A7 B0: its A7 is not the forbidden § (also A7).
        let mut text = game_text::from_str("§Y称号{x}");
        let len = remove_in(&mut text, &game_text::from_str("§{}\0ignored"));
        assert_eq!(&text[..len], game_text::from_str("Y称号x").as_slice());
    }
}
