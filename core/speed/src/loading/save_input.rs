//! A local text save read once, then parsed through the game's memory stream.
//! The original stream and its file remain owned by the native caller;
//! only its save description's borrowed input changes during `0x74b8a0` (full
//! load) or `0xb28ee0` (save-list meta parse).
//! See docs/game/program/saves.md, "File position queries while parsing text".
use eu4_harmony_core_base::{called_by_game, Result};
use eu4_harmony_core_native::{
    layout::NativeObject,
    memory::Memory,
    objects::{
        saves_rva::{READER_TOKENIZER, READER_VALUE_TYPE, SKIP_BLOCK_FN, TOKEN_TYPE},
        MemoryStream,
    },
    points::{Function, GameFunction, Point},
    speed_up::SpeedUp,
};

const LOAD: GameFunction<2> = GameFunction::at(0x74b8a0);
const PARSE_META: usize = 0xb28ee0;
const FILE_HOLDER: usize = 0x38;
const ZIPPED: usize = 0x28;
const LOAD_CALL: usize = 0x5d0c78;
const LOAD_NEXT: usize = 0x5d0c7d;
/// Unknown-token branch in `0xb28ee0` that copies the token name into a
/// stack-local `std::string` and immediately frees it before looping, without
/// skipping `{ ... }` blocks.
const META_UNKNOWN_TOKEN: usize = 0xb2981c;
const META_LOOP_CONTINUE: usize = 0xb295b1;
/// Maximum prefix buffered for a plain-text save's meta header before falling
/// back to the full text snapshot.
const META_PREFIX_LIMIT: usize = 8 * 1024 * 1024;

type ParseMeta = unsafe extern "C" fn(usize, usize) -> u8;
static ORIGINAL_PARSE_META: Function<ParseMeta> = Function::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("save-input", "loading", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(LOAD_CALL, "e8 23 ac 17 00", "in-game load reads a text save from memory", &LOAD_HOOK),
        Point::keep(LOAD_NEXT, "90 48 8b 4c 24 78", "in-game load releases its entry streams"),
        Point::replace(
            PARSE_META,
            "48 89 5c 24 08 48 89 74 24 18 48 89 7c 24 20 55 41 54 41 55 41 56 41 57",
            "save meta parser reads a plain text save from memory",
            parse_meta as ParseMeta,
            &ORIGINAL_PARSE_META,
        ),
        Point::mid_hook(META_UNKNOWN_TOKEN, "80 3d 0d e3 82 01 00", "skip dead unknown-token copy and unknown blocks in save meta parser", &META_UNKNOWN_HOOK),
        Point::keep(META_LOOP_CONTINUE, "49 8b 4f 08 48 8b 01 ff 50 58", "save meta parser loop condition"),
        Point::keep(0xb298d2usize, "48 8d 4d b0 e8 b5 06 00 00", "save meta parser reader stack slot [rbp-0x50]"),
        Point::keep(LOAD, "48 8b c4 53 56 57 48 83 ec 60 48 8b fa 48 8b f1", "world loads a save description"),
        Point::keep(0x74ba03usize, "48 c7 86 c8 74 00 00 00 00 00 00", "world stops borrowing the save description"),
        Point::keep(0x5ccff2usize, "48 89 11 33 c0 48 89 41 08 48 89 41 10 48 89 41 18 48 89 41 20 88 41 28", "save description borrows its source stream")
            .uses(&[ZIPPED]),
        Point::keep(0x1710c10usize, "48 83 ec 28 48 8b 49 38 48 8b 09 e8 00 80 2e 00", "file stream's file holder").uses(&[FILE_HOLDER]),
    ]
}

#[repr(align(8))]
struct Stream([u8; MemoryStream::SIZE]);

struct Input {
    // The native stream borrows this allocation, stable when Input moves.
    _bytes: Vec<u8>,
    stream: Stream,
    original: usize,
    reached_eof: bool,
}

impl Input {
    fn from_bytes(m: &Memory, original: MemoryStream, bytes: Vec<u8>, reached_eof: bool) -> Result<Self> {
        let at = m.call(original.vslot(m, 0x80)?, &[original.addr()])?;
        if at > bytes.len() {
            return Err(format!("stream offset {at} exceeds snapshot length {}", bytes.len()));
        }
        let mut stream = Stream([0; MemoryStream::SIZE]);
        MemoryStream::MAKE.call(m, [stream.0.as_mut_ptr() as usize, bytes.as_ptr() as usize, bytes.len(), 0, 1, 0, 0, 0])?;
        // Borrow the common base, including its name, character, put-back
        // flag and line number. Neither name nor buffers are ours to free
        // through a native destructor; only Rust's byte allocation is owned.
        m.read_into(original.addr() + MemoryStream::LINE, &mut stream.0[MemoryStream::LINE..MemoryStream::GROWING])?;
        stream.0[MemoryStream::AT..MemoryStream::AT + 4].copy_from_slice(&(at as u32).to_le_bytes());
        Ok(Self { _bytes: bytes, stream, original: original.addr(), reached_eof })
    }

    fn prepare(m: &Memory, save: usize) -> Result<Option<Self>> {
        if m.u8(save + ZIPPED)? != 0 {
            return Ok(None);
        }
        let Some(original) = MemoryStream::from_addr(m.ptr(save)?) else {
            return Ok(None);
        };
        if original.vtable(m)? != m.at(MemoryStream::FILE_VTABLE) {
            return Ok(None);
        }
        let file = m.ptr(m.ptr(original.addr() + FILE_HOLDER)?)?;
        let Some(bytes) = eu4_harmony_core_native::physfs::text_snapshot(file)? else { return Ok(None) };
        Self::from_bytes(m, original, bytes, true).map(Some)
    }

    fn prepare_meta(m: &Memory, save: usize) -> Result<Option<Self>> {
        if m.u8(save + ZIPPED)? != 0 {
            return Ok(None);
        }
        let Some(original) = MemoryStream::from_addr(m.ptr(save)?) else {
            return Ok(None);
        };
        if original.vtable(m)? != m.at(MemoryStream::FILE_VTABLE) {
            return Ok(None);
        }
        let file = m.ptr(m.ptr(original.addr() + FILE_HOLDER)?)?;
        if let Some((bytes, reached_eof)) = eu4_harmony_core_native::physfs::text_prefix_snapshot(file, META_PREFIX_LIMIT)? {
            return Self::from_bytes(m, original, bytes, reached_eof).map(Some);
        }
        let Some(bytes) = eu4_harmony_core_native::physfs::text_snapshot(file)? else { return Ok(None) };
        Self::from_bytes(m, original, bytes, true).map(Some)
    }

    fn consumed_to_end(&self) -> bool {
        let pos = u32::from_le_bytes(self.stream.0[MemoryStream::AT..MemoryStream::AT + 4].try_into().unwrap()) as usize;
        pos + 16 >= self._bytes.len()
    }
}

struct StreamRestoreGuard {
    save: usize,
    original: usize,
}

impl StreamRestoreGuard {
    unsafe fn swap(save: usize, replacement: usize, original: usize) -> Self {
        (save as *mut usize).write(replacement);
        Self { save, original }
    }
}

impl Drop for StreamRestoreGuard {
    fn drop(&mut self) {
        unsafe { (self.save as *mut usize).write(self.original) };
    }
}

#[called_by_game]
unsafe extern "C" fn parse_meta(meta: usize, save: usize) -> u8 {
    eu4_harmony_core_base::guarded("text save meta input", || {
        let m = eu4_harmony_core_native::hooked_memory();
        let mut input = match Input::prepare_meta(&m, save) {
            Ok(input) => input,
            Err(e) => {
                log!("loading: using the original save meta input: {e}");
                None
            }
        };
        let Some(input) = input.as_mut() else {
            return ORIGINAL_PARSE_META.get()(meta, save);
        };
        let result = {
            let stream_ptr = input.stream.0.as_mut_ptr() as usize;
            let _restore = StreamRestoreGuard::swap(save, stream_ptr, input.original);
            ORIGINAL_PARSE_META.get()(meta, save)
        };
        // If our prefix stopped before true EOF and the parser either failed
        // or ran to the end of the prefix (e.g. a stop marker inside a quoted
        // string), retry against a full in-memory snapshot before falling back
        // to the file stream (`0xb28ee0` calls `0xb29980(meta)` to reset `meta`).
        if !input.reached_eof && (result == 0 || input.consumed_to_end()) {
            if let Ok(Some(mut full)) = Input::prepare(&m, save) {
                let full_ptr = full.stream.0.as_mut_ptr() as usize;
                let _restore = StreamRestoreGuard::swap(save, full_ptr, full.original);
                return ORIGINAL_PARSE_META.get()(meta, save);
            }
            return ORIGINAL_PARSE_META.get()(meta, save);
        }
        result
    })
}

fn load(world: usize, save: usize) -> usize {
    let m = eu4_harmony_core_native::hooked_memory();
    let mut input = match Input::prepare(&m, save) {
        Ok(input) => input,
        Err(e) => {
            log!("loading: using the original save input: {e}");
            None
        }
    };
    let result = match input.as_mut() {
        None => LOAD.call(&m, [world, save]),
        Some(input) => {
            // The description is borrowed by this synchronous call.
            // Its entry streams are null for plain saves, its source
            // is restored before the native caller destroys anything.
            m.write(save, &(input.stream.0.as_mut_ptr() as usize).to_le_bytes()).expect("the save description must be writable");
            let result = LOAD.call(&m, [world, save]);
            m.write(save, &input.original.to_le_bytes()).expect("the borrowed save input must be restored");
            result
        }
    };
    result.unwrap_or_else(|e| {
        log!("loading: the world could not load the save: {e}");
        0
    })
}

mid_hook! {
    LOAD_HOOK(ctx) -> Next = LOAD_NEXT => {
        ctx.rax = load(ctx.rcx, ctx.rdx);
        Exit::Next
    }
}

unsafe fn skip_unknown_block(reader: usize) {
    // `0x170ada0` only overwrites `reader + 0x440` when the key is followed by
    // an operator (`=`, `<`, `>`), and `0x170a4e0` leaves `reader + 0x440`
    // uncleared after skipping a block. Verify that the lexer itself is on `{`
    // (`token_type == 3`) before skipping so a stale `3` from an earlier block
    // never swallows following header entries on a bare token.
    let val_slot = (reader + READER_VALUE_TYPE) as *mut i32;
    if val_slot.read() != 3 {
        return;
    }
    let lexer = ((reader + READER_TOKENIZER) as *const usize).read();
    if lexer == 0 || ((lexer + TOKEN_TYPE) as *const i32).read() != 3 {
        val_slot.write(0);
        return;
    }
    SKIP_BLOCK_FN.get()(reader);
    val_slot.write(0);
}

mid_hook! {
    META_UNKNOWN_HOOK(ctx) -> Continue = META_LOOP_CONTINUE => {
        // `reader` lives at `[rbp - 0x50]` (`0xb298d2`), and its current value
        // token type sits at `reader + 0x440`. When an unknown top-level key
        // opens a `{ ... }` block (type 3, e.g. `revolution={ ... }` right
        // before `start_date=`), skip the entire block so the closing `}` does
        // not swallow the following stop marker.
        unsafe { skip_unknown_block(ctx.rbp.wrapping_sub(0x50)) };
        Exit::Continue
    }
}
