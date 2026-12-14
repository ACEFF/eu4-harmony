//! The game's sound volumes and its music (docs/game/program/loading.md; ADR
//! the-framework-sets-the-sound-volumes):
//!
//! - every volume slider goes by a volume curve (GLOSSARY), the square of its
//!   position, where the game multiplies by the slider's percentage: the master, music and
//!   effects volumes as the application frame pushes them to the audio, the
//!   ambient volume where the map's ambient sound is worked out;
//! - the music is mixed by the framework instead of SDL: at the game's gain,
//!   as a fraction rather than in SDL's 128 steps, with the loudness
//!   normalization and the music leveling (GLOSSARY) the player chose. When
//!   loudness normalization is enabled, a track's whole file is read through
//!   the game's file system and measured on a thread of its own; the track
//!   waits where it is until that is done, well within a second, and each
//!   file is measured once a game.
//!
//! The game mixes on SDL's audio thread (`0x16a6c20`), voice by voice, each
//! through `SDL_MixAudioFormat`; a voice whose sound streams is music, whose
//! gain is the voice's own volume times the master and music volumes.
mod analysis;
mod cache;
pub mod loudness;
pub mod music;

use eu4_harmony_core_native::points::{Function, Point};
use music::{Choices, Track};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The gain of a volume slider at `percent`: the square of its position, so
/// that each step sounds about as large a change (loudness goes about as the
/// amplitude to the power 0.6), where the game takes the position itself and
/// leaves the last tenth of the slider to fall off steeply. 50 is -12 dB, 10
/// is -40 dB, and 0 is silence.
pub fn gain(percent: f32) -> f32 {
    let position = percent.clamp(0.0, 100.0) / 100.0;
    position * position
}

/// The application frame pushes the volumes to the audio: the settings'
/// master volume in xmm0, a factor beside it (100 so far) in xmm1, the music
/// volume in xmm2 and the effects volume in xmm3, all in percent, which
/// these four instructions make the gains of the master (times the factor)
/// in xmm1 and of the music in xmm2. The effects volume is multiplied by 0.01
/// after them (`mulss xmm3, xmm6`).
const VOLUMES_PUSHED: usize = 0x14c2768;
const VOLUMES_PUSHED_NEXT: usize = 0x14c2778;
const VOLUMES_READ: usize = 0x14c2744;
const EFFECTS_SCALED: usize = 0x14c2778;
/// The settings, at `[[0x23494e8]+0x28]`, and their fields: master, factor,
/// effects, music, ambient.
const SETTINGS: usize = 0x28;
const MASTER: usize = 0xb4;
const FACTOR: usize = 0xb8;
const EFFECTS: usize = 0xbc;
const MUSIC: usize = 0xc0;
const AMBIENT: usize = 0xc4;
/// The map's ambient sound: the ambient volume over 100 times the master
/// volume over 100, into xmm3, from the settings at rax.
const AMBIENT_SCALED: usize = 0x6e80f5;
const AMBIENT_SCALED_NEXT: usize = 0x6e8119;
const HUNDRED: usize = 0x1dc18c8;
/// Before the main theme first plays, the music's gain is the master volume
/// times the music volume, each times 0.01, into xmm2 (and the master's in
/// xmm1), from the settings at rax; the volumes are pushed apart only later.
const THEME_GAIN: usize = 0x202296;
const THEME_GAIN_NEXT: usize = 0x2022ba;
const HUNDREDTH: usize = 0x1dc14ec;
/// The mixer's `SDL_MixAudioFormat(device, source, format, bytes, volume)`
/// for a voice at rbx, whose gain is in xmm6: the first for every voice, the
/// second for a streaming voice's rest after its next buffer.
const VOICE_MIXED: usize = 0x16a744a;
const VOICE_MIXED_NEXT: usize = 0x16a744f;
const STREAM_REST_MIXED: usize = 0x16a75df;
const STREAM_REST_MIXED_NEXT: usize = 0x16a75e4;
/// The path of a sound's file in the game's files, as text in the sound,
/// which loading a sound puts in its message when the file cannot be loaded
/// (`lea r8, [rdi+0x50]`); 128 bytes, up to the sound's volume at `+0xd0`.
const PATH_GIVEN: usize = 0x16a9f6d;
const PATH: usize = 0x50;
const PATH_LENGTH: usize = 0x80;
/// After the first call, the mixer moves the voice on by what it mixed:
/// `add [rbx+0x10], r14d`, the bytes it passed, to the voice's position in
/// its buffer.
const POSITION_MOVED: usize = 0x16a7497;
const POSITION: usize = 0x10;
/// Where the mixer tells a streaming voice: its sound `[voice+8]`, whose
/// kind `[sound+0xc]` is 1 for a stream.
const VOICE_KIND: usize = 0x16a7452;
const SOUND: usize = 0x8;
const KIND: usize = 0xc;
const STREAM: u32 = 1;
/// The gain in xmm6: the voice's volume `[voice+0x40]`, times the master and
/// music volumes for a stream.
const GAIN_FROM_VOICE: usize = 0x16a72ab;
const GAIN_FOR_STREAM: usize = 0x16a72d8;
const VOICE_VOLUME: usize = 0x40;
/// SDL's `SDL_MixAudioFormat`, through its jump table.
const SDL_MIX: usize = 0x1735360;
/// The audio the game asks SDL for, allowing no change: 44.1 kHz, signed
/// 16 bits, two channels; so every voice is mixed in that format.
const AUDIO_ASKED: usize = 0x16a68ed;
const NO_CHANGES_ALLOWED: usize = 0x16a6919;
const AUDIO_S16LSB: u32 = 0x8010;

type Mix = unsafe extern "C" fn(*mut i16, *const i16, u32, u32, i32);
static ORIGINAL_MIX: Function<Mix> = Function::new();

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(
            VOLUMES_READ,
            "48 8b 48 28 f3 0f 10 81 b4 00 00 00 f3 0f 10 89 b8 00 00 00 f3 0f 10 91 c0 00 00 00 f3 0f 10 99 bc 00 00 00",
            "volumes read",
        )
        .uses(&[SETTINGS, MASTER, FACTOR, MUSIC, EFFECTS]),
        Point::mid_hook(VOLUMES_PUSHED, "f3 0f 59 c6 f3 0f 59 ce f3 0f 59 d6 f3 0f 59 c8", "volumes pushed", &VOLUMES_HOOK),
        Point::keep(EFFECTS_SCALED, "f3 0f 10 05 34 43 e6 00 f3 0f 59 de", "effects volume scaled"),
        Point::mid_hook(
            AMBIENT_SCALED,
            "f3 0f 10 98 c4 00 00 00 f3 0f 5e 1d c3 97 6d 01 f3 0f 10 88 b4 00 00 00 f3 0f 5e 0d b3 97 6d 01 f3 0f 59 d9",
            "ambient volume scaled",
            &AMBIENT_HOOK,
        )
        .uses(&[AMBIENT, MASTER, HUNDRED]),
        Point::mid_hook(
            THEME_GAIN,
            "f3 0f 10 88 b4 00 00 00 f3 0f 59 0d 46 f2 bb 01 f3 0f 10 90 c0 00 00 00 f3 0f 59 15 36 f2 bb 01 f3 0f 59 d1",
            "main theme gain",
            &THEME_HOOK,
        )
        .uses(&[MASTER, MUSIC, HUNDREDTH]),
        // Both call SDL_MIX.
        Point::mid_hook(VOICE_MIXED, "e8 11 df 08 00", "voice mixed", &VOICE_HOOK),
        Point::mid_hook(STREAM_REST_MIXED, "e8 7c dd 08 00", "stream rest mixed", &REST_HOOK),
        Point::keep(VOICE_KIND, "48 8b 43 08 83 78 0c 01", "voice kind").uses(&[SOUND, KIND]),
        Point::keep(POSITION_MOVED, "44 01 73 10", "voice moved on").uses(&[POSITION]),
        Point::keep(PATH_GIVEN, "4c 8d 47 50", "sound path").uses(&[PATH]),
        Point::keep(GAIN_FROM_VOICE, "f3 0f 10 73 40", "voice gain").uses(&[VOICE_VOLUME]),
        Point::keep(GAIN_FOR_STREAM, "f3 41 0f 59 f4", "stream gain"),
        Point::keep(SDL_MIX, "48 ff 25 49 ae 87 00", "SDL mix audio").recorded(ORIGINAL_MIX.slot()),
        Point::keep(AUDIO_ASKED, "c7 45 d7 44 ac 00 00 b8 10 80 00 00 66 89 45 db c6 45 dd 02", "audio asked").uses(&[44100, AUDIO_S16LSB as usize]),
        Point::keep(NO_CHANGES_ALLOWED, "c7 44 24 20 00 00 00 00", "audio changes allowed"),
    ]
}

/// The gains of the master (times the factor beside it), music and effects
/// volumes, the last times 100 for the game's 0.01 after.
fn volumes(master: f32, factor: f32, music: f32, effects: f32, out: &mut [f32; 3]) {
    *out = [gain(master) * factor / 100.0, gain(music), gain(effects) * 100.0];
}

mid_hook! {
    VOLUMES_HOOK(ctx) -> Done = VOLUMES_PUSHED_NEXT => {
        let mut out = [0.0f32; 3];
        volumes(ctx.xmm_f32(0), ctx.xmm_f32(1), ctx.xmm_f32(2), ctx.xmm_f32(3), &mut out);
        ctx.set_xmm_f32(1, out[0]);
        ctx.set_xmm_f32(2, out[1]);
        ctx.set_xmm_f32(3, out[2]);
        Exit::Done
    }
}

/// The gain of the map's ambient sound, as the bits of an `f32`.
fn ambient(ambient: f32, master: f32) -> u32 {
    (gain(ambient) * gain(master)).to_bits()
}

mid_hook! {
    AMBIENT_HOOK(ctx) -> Done = AMBIENT_SCALED_NEXT => {
        let amb = f32::from_bits(unsafe { *((ctx.rax + AMBIENT) as *const u32) });
        let master = f32::from_bits(unsafe { *((ctx.rax + MASTER) as *const u32) });
        ctx.set_xmm_f32(3, f32::from_bits(ambient(amb, master)));
        Exit::Done
    }
}

/// The gains of the master volume and of the music with it, before the
/// main theme first plays.
fn theme(master: f32, music: f32, out: &mut [f32; 2]) {
    *out = [gain(master), gain(master) * gain(music)];
}

mid_hook! {
    THEME_HOOK(ctx) -> Done = THEME_GAIN_NEXT => {
        let master = f32::from_bits(unsafe { *((ctx.rax + MASTER) as *const u32) });
        let music = f32::from_bits(unsafe { *((ctx.rax + MUSIC) as *const u32) });
        let mut out = [0.0f32; 2];
        theme(master, music, &mut out);
        ctx.set_xmm_f32(1, out[0]);
        ctx.set_xmm_f32(2, out[1]);
        Exit::Done
    }
}

/// Mixes one voice's `bytes` into the device's buffer: music by the
/// framework, every other voice by SDL as the game asked. A track whose
/// file is still being analyzed is held where it is, at the mixer's first
/// call, which moves it on by `bytes` after.
#[expect(clippy::too_many_arguments, reason = "the game's call's arguments, the voice and its gain, and which of the two calls it is")]
fn mix(device: *mut i16, source: *const i16, format: u32, bytes: u32, volume: i32, voice: usize, gain: f32, first: bool) {
    let memory = eu4_harmony_core_native::hooked_memory();
    let sound = match memory.ptr(voice + SOUND) {
        Ok(s) => s,
        Err(e) => {
            log_once!("sound: cannot read voice sound pointer, falling back to original mixer: {e}");
            0
        }
    };
    let stream = sound != 0
        && match memory.u32(sound + KIND) {
            Ok(kind) => kind == STREAM,
            Err(e) => {
                log_once!("sound: cannot read sound kind, falling back to original mixer: {e}");
                false
            }
        };
    if stream && format == AUDIO_S16LSB {
        let samples = bytes as usize / 2;
        let (source, device) = unsafe { (std::slice::from_raw_parts(source, samples), std::slice::from_raw_parts_mut(device, samples)) };
        if mix_music(voice, sound, source, device, f64::from(gain), first) {
            match memory.i32(voice + POSITION) {
                Ok(position) => {
                    if let Err(e) = memory.write(voice + POSITION, &(position - bytes as i32).to_le_bytes()) {
                        log_once!("sound: cannot rewind held music voice position: {e}");
                    }
                }
                Err(e) => log_once!("sound: cannot read held music voice position: {e}"),
            }
        }
    } else {
        unsafe { ORIGINAL_MIX.get()(device, source, format, bytes, volume) };
    }
}

mid_hook! {
    /// Passes the game's arguments on to [`mix`] (first call), with the volume
    /// at `[rsp + 0x20]`, the voice in `rbx`, and its gain in `xmm6`.
    VOICE_HOOK(ctx) -> Done = VOICE_MIXED_NEXT => {
        let volume = unsafe { *(ctx.stack_addr(0x20) as *const i32) };
        mix(ctx.rcx as *mut i16, ctx.rdx as *const i16, ctx.r8d(), ctx.r9d(), volume, ctx.rbx, ctx.xmm_f32(6), true);
        Exit::Done
    }
}

mid_hook! {
    /// Passes the game's arguments on to [`mix`] (streaming rest call).
    REST_HOOK(ctx) -> Done = STREAM_REST_MIXED_NEXT => {
        let volume = unsafe { *(ctx.stack_addr(0x20) as *const i32) };
        mix(ctx.rcx as *mut i16, ctx.rdx as *const i16, ctx.r8d(), ctx.r9d(), volume, ctx.rbx, ctx.xmm_f32(6), false);
        Exit::Done
    }
}

static NORMALIZE: AtomicBool = AtomicBool::new(true);
static LEVEL: AtomicBool = AtomicBool::new(false);

/// The integrated loudness of a file's whole track: unset while it is
/// analyzed, None when it could not be.
type Analysis = Arc<OnceLock<Option<f64>>>;

/// A track playing in one of the mixer's voices.
struct Playing {
    sound: usize,
    path: String,
    track: Track,
    /// Cached loudness analysis for `path`, populated lazily only when
    /// `music_loudness` normalization is enabled.
    analysis: Option<Analysis>,
    /// The mixer calls it was held for, waiting for its analysis.
    held: u32,
    /// The mixer call it was last mixed in.
    last: u64,
}

#[derive(Default)]
struct State {
    playing: HashMap<usize, Playing>,
    /// Every file analyzed in this game, by its path in the game's files.
    analyses: HashMap<String, Analysis>,
    calls: u64,
}

/// Per-call parameters for mixing a single music chunk.
#[derive(Clone, Copy)]
struct MixVoice {
    voice: usize,
    sound: usize,
    gain: f64,
    first: bool,
    choices: Choices,
}

impl State {
    fn mix_with(
        &mut self,
        call: MixVoice,
        source: &[i16],
        device: &mut [i16],
        path_of: impl FnOnce() -> String,
        mut analyze: impl FnMut(String) -> Analysis,
    ) -> bool {
        self.calls += 1;
        let calls = self.calls;
        self.playing.retain(|_, p| calls - p.last < STOPPED);
        if self.playing.get(&call.voice).is_none_or(|p| p.sound != call.sound) {
            let path = path_of();
            log!("music: {path} plays; the game's gain {:.4}", call.gain);
            self.playing.insert(call.voice, Playing { sound: call.sound, path, track: Track::default(), analysis: None, held: 0, last: calls });
        }
        let Some(playing) = self.playing.get_mut(&call.voice) else { return false };
        playing.last = calls;
        if call.choices.normalize && !playing.track.known() {
            let analysis =
                playing.analysis.get_or_insert_with(|| self.analyses.entry(playing.path.clone()).or_insert_with(|| analyze(playing.path.clone())).clone());
            match analysis.get() {
                Some(Some(loudness)) => playing.track.know(*loudness),
                None if call.first && playing.held < HOLD && !playing.track.started() => {
                    playing.held += 1;
                    return true;
                }
                _ => {}
            }
            if playing.held > 0 && !playing.track.started() {
                log!("music: held {} ms for its analysis", u64::from(playing.held) * 1024 * 1000 / 44100);
            }
        }
        playing.track.mix(source, device, call.gain, call.choices);
        false
    }
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

/// A voice not mixed for this many calls (about 20 s) has stopped.
const STOPPED: u64 = 1000;
/// The most a track is held for its analysis, in mixer calls (about 2 s);
/// then it plays as it is until the analysis is in.
const HOLD: u32 = 86;

/// Mixes a streaming voice; whether it was held instead, at a first call
/// (`first`), because its file's analysis is not in yet.
fn mix_music(voice: usize, sound: usize, source: &[i16], device: &mut [i16], gain: f64, first: bool) -> bool {
    let choices = Choices { normalize: NORMALIZE.load(Ordering::Relaxed), level: LEVEL.load(Ordering::Relaxed) };
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.mix_with(MixVoice { voice, sound, gain, first, choices }, source, device, || path_of(sound), analyze)
}

/// The path of a sound's file in the game's files, as the sound keeps it.
fn path_of(sound: usize) -> String {
    let bytes = eu4_harmony_core_native::hooked_memory().bytes(sound + PATH, PATH_LENGTH).unwrap_or_default();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Coordinates background music-file reads against `PHYSFS_deinit` at shutdown
/// so no detached loudness-analysis thread stays inside PhysFS while the game
/// tears the file system down.
static PHYSFS_READS: eu4_harmony_core_base::ShutdownGate = eu4_harmony_core_base::ShutdownGate::new();

/// Stops new background music-file reads from starting during shutdown.
pub fn begin_shutdown() {
    PHYSFS_READS.begin_shutdown();
}

/// Stops new background music-file reads and waits up to `timeout` for any
/// active `physfs::read` on an analysis thread to finish before
/// `PHYSFS_deinit`. Returns `true` when no music thread remains inside PhysFS
/// or cache persistence.
pub fn shutdown(timeout: Duration) -> bool {
    let drained = PHYSFS_READS.shutdown_and_wait(timeout);
    cache::clear_directories();
    drained
}

/// Configures `<user_dir>/eu4-harmony/` for the persistent music loudness cache.
pub fn set_folder(user_dir: &Path) {
    cache::set_folder(user_dir);
}

/// Reads and measures the whole of the file at `path` on a thread of its
/// own, since the audio thread must wait neither for the disk nor for the
/// decoding.
fn analyze(path: String) -> Analysis {
    let cell = Analysis::default();
    let Some(lease) = PHYSFS_READS.try_enter() else {
        let _ = cell.set(None);
        return cell;
    };
    let result = cell.clone();
    if std::thread::Builder::new()
        .name("eu4-harmony music".into())
        .spawn(move || {
            let started = Instant::now();
            // Hold the PhysFS read lease across fingerprinting and `physfs::read`
            // so shutdown waits for file handles to close without waiting for
            // Ogg decoding.
            let (fingerprint, bytes) = {
                let _lease = lease;
                let fp = cache::fingerprint(&path);
                if let Some((ref place, print)) = fp {
                    if let Some(cached) = cache::get(place, &path, print) {
                        match cached {
                            Some(loudness) => log!("music: {path} is {loudness:.1} LUFS (cached)"),
                            None => log!("music: {path} is silent (cached)"),
                        }
                        let _ = result.set(cached);
                        return;
                    }
                }
                if PHYSFS_READS.is_shutting_down() {
                    let _ = result.set(None);
                    return;
                }
                let bytes = eu4_harmony_core_native::physfs::read(&path).map_err(|e| e.to_string());
                (fp, bytes)
            };
            if PHYSFS_READS.is_shutting_down() {
                let _ = result.set(None);
                return;
            }
            let loudness = bytes.and_then(|data| analysis::loudness(&data));
            let took = started.elapsed().as_secs_f64();
            match &loudness {
                Ok(Some(lufs)) => log!("music: {path} is {lufs:.1} LUFS, analyzed in {took:.2} s"),
                Ok(None) => log!("music: {path} is silent"),
                Err(e) => log!("music: {path} was not analyzed, and plays as it is: {e}"),
            }
            if let Ok(measured) = loudness {
                // Unblock audio playback before persisting to disk so file I/O
                // never adds latency to track start.
                let _ = result.set(measured);
                if let Some((place, print)) = fingerprint {
                    if let Some(_save_lease) = PHYSFS_READS.try_enter() {
                        cache::put(place, path, print, measured);
                    }
                }
            } else {
                let _ = result.set(None);
            }
        })
        .is_err()
    {
        let _ = cell.set(None);
    }
    cell
}

/// Takes the player's choices, at startup and when the settings are saved.
pub fn choose(settings: &eu4_harmony_core_base::settings::Settings) {
    NORMALIZE.store(settings.music_loudness, Ordering::Relaxed);
    LEVEL.store(settings.music_leveling, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_volume_curve_is_the_square_of_the_position() {
        assert_eq!(gain(0.0), 0.0);
        assert_eq!(gain(-5.0), 0.0);
        assert_eq!(gain(100.0), 1.0);
        assert_eq!(gain(150.0), 1.0);
        let db = |p| 20.0 * gain(p).log10();
        assert!((db(50.0) - -12.04).abs() < 1e-2);
        assert!((db(10.0) - -40.0).abs() < 1e-4);
        assert!((db(1.0) - -80.0).abs() < 1e-3);
    }

    #[test]
    fn the_effects_gain_is_given_for_the_games_hundredth_after() {
        let mut out = [0.0; 3];
        volumes(50.0, 100.0, 100.0, 50.0, &mut out);
        assert!((out[0] - 0.25).abs() < 1e-6 && out[1] == 1.0);
        assert!((out[2] * 0.01 - 0.25).abs() < 1e-6);
        assert!((f32::from_bits(ambient(50.0, 50.0)) - 0.0625).abs() < 1e-6);
    }

    #[test]
    fn skips_background_loudness_analysis_when_normalization_is_disabled() {
        let mut state = State::default();
        let src = [1000i16; 64];
        let mut dst = [0i16; 64];
        let mut analyzed = Vec::new();
        let disabled = Choices { normalize: false, level: false };

        let held = state.mix_with(
            MixVoice { voice: 1, sound: 100, gain: 0.5, first: true, choices: disabled },
            &src,
            &mut dst,
            || "music/track_a.ogg".into(),
            |path| {
                analyzed.push(path);
                Analysis::default()
            },
        );
        assert!(!held);
        assert!(analyzed.is_empty(), "must not spawn analysis when music_loudness is off");
        assert!(state.analyses.is_empty());

        // Enabling music_loudness mid-track starts analysis lazily once and caches it.
        let enabled = Choices { normalize: true, level: false };
        let cell = Analysis::default();
        let _ = cell.set(Some(-14.0));
        let held = state.mix_with(
            MixVoice { voice: 1, sound: 100, gain: 0.5, first: true, choices: enabled },
            &src,
            &mut dst,
            || unreachable!("same voice+sound must reuse stored path"),
            |path| {
                analyzed.push(path);
                cell.clone()
            },
        );
        assert!(!held);
        assert_eq!(analyzed, vec!["music/track_a.ogg"]);
        assert!(state.playing.get(&1).unwrap().track.known());

        // Subsequent voice playing the same path reuses the cached analysis.
        let held = state.mix_with(
            MixVoice { voice: 2, sound: 200, gain: 0.5, first: true, choices: enabled },
            &src,
            &mut dst,
            || "music/track_a.ogg".into(),
            |path| {
                analyzed.push(path);
                Analysis::default()
            },
        );
        assert!(!held);
        assert_eq!(analyzed.len(), 1);
    }
}
