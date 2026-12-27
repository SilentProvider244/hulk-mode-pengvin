//! Streaming audio playback over PengVIn's `AudioApi::stream_*` (ABI v1.2+).
//!
//! Uses `libsndfile.so.1` via `dlopen` (WAV, FLAC, MP3, OGG, Opus, AIFF — arbitrary song length,
//! no 300-second `clip_play_file` cap, no extra link dependencies), with an optional `ffmpeg`
//! pipe fallback launched through PengVIn's ABI v1.4+ `ProgramsApi::run` (`flags = 0`, avoiding
//! GPU FD inheritance stalls on AMD) for formats `libsndfile` cannot decode (M4A, AAC, WMA).
//! Decoder setup runs on the worker thread, `stop()`/`shutdown()` cancel any active child PID
//! and wake the worker via condvar before joining, and every reader thread is joined cleanly.
use crate::host;
use pengvin_mod::Host;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::File,
    io::Read,
    path::Path,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::*},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const MAX_SLOTS: usize = 8;
const CHUNK_FRAMES: usize = 2048;
const FFMPEG_RATE: u32 = 48_000;
const FFMPEG_CHANNELS: u16 = 2;
const RTLD_LAZY: c_int = 1;
const SFM_READ: c_int = 0x10;
const SIGKILL: c_int = 9;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn kill(pid: c_int, sig: c_int) -> c_int;
}

fn kill_pid(pid: i32) {
    if pid > 1 {
        // SAFETY: SIGKILL terminates the helper-spawned decoder immediately so a blocked pipe
        // read returns EOF right away; the helper reaps the process.
        unsafe { kill(pid, SIGKILL) };
    }
}

/// Checks whether the host exposes ABI v1.4+ `ProgramsApi`.
/// Note: `programs.ctx` is intentionally `0` for mods without `network = true` (PengVIn uses
/// `ctx == 0` to refuse `ProgramRun::NETWORK` while allowing `flags = 0`), so only table size
/// is checked here.
pub fn has_programs_api(h: &Host) -> bool {
    let raw = h.raw();
    let need = std::mem::offset_of!(pengvin_mod::HostApi, programs)
        + size_of::<pengvin_mod::programs::ProgramsApi>();
    (raw.size as usize) >= need
}

/// Target queued frames threshold for `AudioApi::stream_queued` (which reports frames on a
/// `rate / 5` ring buffer — 9,600 frames at 48 kHz). Keep strictly below `rate / 5` so the
/// write loop back-pressures cleanly without saturating or stalling.
pub fn target_queued_frames(rate: u32) -> usize {
    ((rate as usize) / 8).clamp(512, 8192)
}

/// Replaces any NaN / Inf sample with `0.0` so PengVIn's `StreamPool::write` never rejects a
/// chunk and returns `0`.
pub fn sanitize_pcm(samples: &mut [f32]) {
    for s in samples {
        if !s.is_finite() {
            *s = 0.0;
        }
    }
}

/// Formats a local filesystem path as an explicit `file:` URI for ffmpeg so leading `-` or
/// embedded `:` characters cannot be parsed as options or non-file protocols.
pub fn ffmpeg_file_input(path: &str) -> String {
    format!("file:{path}")
}

#[derive(Default)]
#[repr(C)]
struct SfInfo {
    frames: i64,
    rate: c_int,
    channels: c_int,
    format: c_int,
    sections: c_int,
    seekable: c_int,
}

type SfOpenFn = unsafe extern "C" fn(*const c_char, c_int, *mut SfInfo) -> *mut c_void;
type SfReadFloatFn = unsafe extern "C" fn(*mut c_void, *mut f32, i64) -> i64;
type SfSeekFn = unsafe extern "C" fn(*mut c_void, i64, c_int) -> i64;
type SfCloseFn = unsafe extern "C" fn(*mut c_void) -> c_int;

struct SndfileApi {
    open: SfOpenFn,
    read_float: SfReadFloatFn,
    seek: SfSeekFn,
    close: SfCloseFn,
}

// SAFETY: loaded function pointers live in `libsndfile.so.1` for the process lifetime.
unsafe impl Send for SndfileApi {}
unsafe impl Sync for SndfileApi {}

fn sndfile() -> Option<&'static SndfileApi> {
    static LIB: OnceLock<Option<SndfileApi>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: standard glibc `dlopen`/`dlsym`; we intentionally keep the handle open.
        unsafe {
            let handle = dlopen(c"libsndfile.so.1".as_ptr(), RTLD_LAZY);
            if handle.is_null() {
                return None;
            }
            let open_p = dlsym(handle, c"sf_open".as_ptr());
            let read_p = dlsym(handle, c"sf_readf_float".as_ptr());
            let seek_p = dlsym(handle, c"sf_seek".as_ptr());
            let close_p = dlsym(handle, c"sf_close".as_ptr());
            if open_p.is_null() || read_p.is_null() || seek_p.is_null() || close_p.is_null() {
                return None;
            }
            Some(SndfileApi {
                open: std::mem::transmute::<*mut c_void, SfOpenFn>(open_p),
                read_float: std::mem::transmute::<*mut c_void, SfReadFloatFn>(read_p),
                seek: std::mem::transmute::<*mut c_void, SfSeekFn>(seek_p),
                close: std::mem::transmute::<*mut c_void, SfCloseFn>(close_p),
            })
        }
    })
    .as_ref()
}

struct SfHandle {
    api: &'static SndfileApi,
    ptr: *mut c_void,
    rate: u32,
    channels: u16,
}

// SAFETY: `SfHandle` has unique ownership of its `SNDFILE*` handle and is only used on one
// worker thread.
unsafe impl Send for SfHandle {}

impl SfHandle {
    fn open(path: &CStr) -> Option<Self> {
        let api = sndfile()?;
        let mut info = SfInfo::default();
        // SAFETY: `path` is nul-terminated and `info` is valid for the call.
        let ptr = unsafe { (api.open)(path.as_ptr(), SFM_READ, &mut info) };
        if ptr.is_null() {
            return None;
        }
        let parsed = u32::try_from(info.rate)
            .ok()
            .zip(u16::try_from(info.channels).ok())
            .filter(|&(rate, channels)| valid_format(rate, channels));
        let Some((rate, channels)) = parsed else {
            // SAFETY: `ptr` came from `sf_open`; close on every error path to avoid leaking it.
            unsafe { (api.close)(ptr) };
            return None;
        };
        Some(Self { api, ptr, rate, channels })
    }

    fn read_frames(&mut self, buf: &mut [f32]) -> usize {
        let ch = usize::from(self.channels);
        let max_frames = buf.len() / ch;
        if max_frames == 0 {
            return 0;
        }
        // SAFETY: `buf` holds `max_frames * self.channels` writable floats.
        let n = unsafe { (self.api.read_float)(self.ptr, buf.as_mut_ptr(), max_frames as i64) };
        if n <= 0 {
            return 0;
        }
        let frames = (n as usize).min(max_frames);
        sanitize_pcm(&mut buf[..frames * ch]);
        frames
    }

    fn rewind(&mut self) -> bool {
        // SAFETY: `SEEK_SET == 0`; valid handle.
        unsafe { (self.api.seek)(self.ptr, 0, 0) >= 0 }
    }
}

impl Drop for SfHandle {
    fn drop(&mut self) {
        // SAFETY: unique ownership of `self.ptr`.
        unsafe { (self.api.close)(self.ptr) };
    }
}

struct FfmpegReader {
    host: Host,
    ctrl: Arc<SlotControl>,
    pid: i32,
    stdout: File,
    _errors: File,
    path: String,
    bytes: Vec<u8>,
}

impl FfmpegReader {
    fn spawn(host: Host, path: &str, ctrl: Arc<SlotControl>) -> Option<Self> {
        if ctrl.stop.load(Acquire) || !has_programs_api(&host) {
            return None;
        }
        let input = ffmpeg_file_input(path);
        let argv = [
            "ffmpeg",
            "-v",
            "quiet",
            "-nostdin",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
            &input,
            "-vn",
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "pipe:1",
        ];
        let started = host.programs().start(&argv, None, 0, false).ok()?;
        let pid = i32::try_from(started.pid).ok().filter(|&p| p > 1)?;
        ctrl.child_pid.store(pid, Release);
        if ctrl.stop.load(Acquire) {
            if ctrl.child_pid.compare_exchange(pid, 0, AcqRel, Relaxed).is_ok() {
                kill_pid(pid);
            }
            return None;
        }
        let bytes = vec![0u8; CHUNK_FRAMES * usize::from(FFMPEG_CHANNELS) * 4];
        Some(Self {
            host,
            ctrl,
            pid,
            stdout: started.output,
            _errors: started.errors,
            path: path.to_owned(),
            bytes,
        })
    }

    fn read_frames(&mut self, buf: &mut [f32]) -> usize {
        if self.ctrl.stop.load(Acquire) {
            return 0;
        }
        let frame_bytes = usize::from(FFMPEG_CHANNELS) * 4;
        let want = (buf.len() * 4).min(self.bytes.len());
        let want = want - (want % frame_bytes);
        if want == 0 {
            return 0;
        }
        let mut filled = 0usize;
        while filled < want && !self.ctrl.stop.load(Acquire) {
            match self.stdout.read(&mut self.bytes[filled..want]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let frames = filled / frame_bytes;
        let samples = frames * usize::from(FFMPEG_CHANNELS);
        for (dst, chunk) in buf[..samples].iter_mut().zip(self.bytes[..samples * 4].chunks_exact(4)) {
            let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            *dst = if v.is_finite() { v } else { 0.0 };
        }
        frames
    }
}

impl Drop for FfmpegReader {
    fn drop(&mut self) {
        if self.ctrl.child_pid.compare_exchange(self.pid, 0, AcqRel, Relaxed).is_ok() {
            kill_pid(self.pid);
        }
    }
}

enum Decoder {
    Sndfile(SfHandle),
    Ffmpeg(FfmpegReader),
}

impl Decoder {
    fn open(host: Host, path: &str, ctrl: &Arc<SlotControl>) -> Option<Self> {
        if ctrl.stop.load(Acquire) {
            return None;
        }
        let cstr = CString::new(path).ok()?;
        if let Some(sf) = SfHandle::open(&cstr) {
            return Some(Self::Sndfile(sf));
        }
        FfmpegReader::spawn(host, path, Arc::clone(ctrl)).map(Self::Ffmpeg)
    }

    fn rate_channels(&self) -> (u32, u16) {
        match self {
            Self::Sndfile(sf) => (sf.rate, sf.channels),
            Self::Ffmpeg(_) => (FFMPEG_RATE, FFMPEG_CHANNELS),
        }
    }

    fn read_frames(&mut self, buf: &mut [f32]) -> usize {
        match self {
            Self::Sndfile(sf) => sf.read_frames(buf),
            Self::Ffmpeg(ff) => ff.read_frames(buf),
        }
    }

    fn rewind(&mut self) -> bool {
        match self {
            Self::Sndfile(sf) => sf.rewind(),
            Self::Ffmpeg(ff) => {
                let host = ff.host;
                let path = ff.path.clone();
                let ctrl = Arc::clone(&ff.ctrl);
                // Kill and release the finished child before respawning so `ctrl.child_pid`
                // stays accurately tracked.
                if ctrl.child_pid.compare_exchange(ff.pid, 0, AcqRel, Relaxed).is_ok() {
                    kill_pid(ff.pid);
                }
                ff.pid = 0;
                if let Some(next) = FfmpegReader::spawn(host, &path, ctrl) {
                    *ff = next;
                    true
                } else {
                    false
                }
            }
        }
    }
}

pub fn valid_format(rate: u32, channels: u16) -> bool {
    (8000..=192_000).contains(&rate) && (1..=2).contains(&channels)
}

pub fn clamp_volume(volume: f32) -> f32 {
    if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 0.0 }
}

struct SlotControl {
    stop: AtomicBool,
    alive: AtomicBool,
    volume_bits: AtomicU32,
    child_pid: AtomicI32,
    wake_mu: Mutex<bool>,
    wake_cv: Condvar,
    spatial: bool,
    pos: Mutex<[f32; 3]>,
}

impl SlotControl {
    fn cancel(&self) {
        self.stop.store(true, Release);
        let pid = self.child_pid.swap(0, AcqRel);
        kill_pid(pid);
        let mut woken = self.wake_mu.lock().unwrap_or_else(|e| e.into_inner());
        *woken = true;
        self.wake_cv.notify_all();
    }

    fn wait_for(&self, dur: Duration) {
        if self.stop.load(Acquire) {
            return;
        }
        let guard = self.wake_mu.lock().unwrap_or_else(|e| e.into_inner());
        if !*guard && !self.stop.load(Acquire) {
            let _ = self.wake_cv.wait_timeout(guard, dur);
        }
    }
}

struct Slot {
    id: i32,
    ctrl: Arc<SlotControl>,
    join: Option<JoinHandle<()>>,
}

struct State {
    next_id: i32,
    closed: bool,
    slots: Vec<Slot>,
}

static STATE: Mutex<State> = Mutex::new(State { next_id: 1, closed: false, slots: Vec::new() });

fn stream_loop(host: Host, path: String, looping: bool, ctrl: Arc<SlotControl>) {
    struct AliveGuard(Arc<SlotControl>);
    impl Drop for AliveGuard {
        fn drop(&mut self) {
            self.0.alive.store(false, Release);
        }
    }
    let _alive = AliveGuard(Arc::clone(&ctrl));

    let Some(mut dec) = Decoder::open(host, &path, &ctrl) else {
        return;
    };
    if ctrl.stop.load(Acquire) {
        return;
    }

    let audio = host.audio();
    let (rate, channels) = dec.rate_channels();
    let initial_vol = clamp_volume(f32::from_bits(ctrl.volume_bits.load(Acquire)));
    let Some(handle) = audio.stream_open(rate, channels, initial_vol) else {
        return;
    };
    let mut last_vol_bits = initial_vol.to_bits();
    let mut buf = vec![0.0f32; CHUNK_FRAMES * usize::from(channels)];
    let target_frames = target_queued_frames(rate);
    let mut got_frames_since_rewind = false;

    let sync_volume = |last_bits: &mut u32| {
        let cur_vol = clamp_volume(f32::from_bits(ctrl.volume_bits.load(Acquire)));
        let cur_bits = cur_vol.to_bits();
        if cur_bits != *last_bits {
            audio.stream_set_volume(handle, cur_vol);
            *last_bits = cur_bits;
        }
    };

    'play: while !ctrl.stop.load(Acquire) {
        sync_volume(&mut last_vol_bits);
        if audio.stream_queued(handle) >= target_frames {
            ctrl.wait_for(Duration::from_millis(15));
            continue;
        }
        let frames = dec.read_frames(&mut buf);
        if frames == 0 {
            if looping && got_frames_since_rewind && !ctrl.stop.load(Acquire) && dec.rewind() {
                got_frames_since_rewind = false;
                continue;
            }
            break;
        }
        got_frames_since_rewind = true;
        let samples = frames * usize::from(channels);
        let mut off = 0usize;
        let mut stalled_empty = 0u32;
        while off < samples && !ctrl.stop.load(Acquire) {
            sync_volume(&mut last_vol_bits);
            let wrote = audio.stream_write(handle, &buf[off..samples]);
            if wrote == 0 {
                if audio.stream_queued(handle) == 0 {
                    stalled_empty += 1;
                    if stalled_empty >= 5 {
                        break 'play;
                    }
                } else {
                    stalled_empty = 0;
                }
                ctrl.wait_for(Duration::from_millis(10));
            } else {
                stalled_empty = 0;
                off = (off + wrote).min(samples);
            }
        }
    }

    // Release decoder (and clear any ffmpeg PID) before draining queued audio at EOF.
    drop(dec);

    // Wait for queued audio to drain on normal EOF; flush immediately whenever stop() was requested.
    while !ctrl.stop.load(Acquire) && audio.stream_queued(handle) > 0 {
        sync_volume(&mut last_vol_bits);
        ctrl.wait_for(Duration::from_millis(20));
    }
    if ctrl.stop.load(Acquire) {
        audio.stream_flush(handle);
    }
    audio.stream_close(handle);
}

fn reap_finished(state: &mut State) -> Vec<JoinHandle<()>> {
    let mut joins = Vec::new();
    let mut i = 0;
    while i < state.slots.len() {
        if !state.slots[i].ctrl.alive.load(Acquire) {
            let mut slot = state.slots.swap_remove(i);
            if let Some(j) = slot.join.take() {
                joins.push(j);
            }
        } else {
            i += 1;
        }
    }
    joins
}

pub fn play(path: &str, volume: f32, looping: bool, pos: Option<[f32; 3]>) -> i32 {
    if path.is_empty() || !Path::new(path).is_file() {
        return 0;
    }
    let Some(h) = host::host() else { return 0 };
    if h.raw().audio.ctx == 0 {
        return 0;
    }
    let vol = clamp_volume(volume);
    let owned_path = path.to_owned();
    let (id, finished) = {
        let mut st = host::lock(&STATE);
        let finished = reap_finished(&mut st);
        if st.closed || st.slots.len() >= MAX_SLOTS {
            drop(st);
            for j in finished {
                let _ = j.join();
            }
            return 0;
        }
        let id = st.next_id;
        st.next_id = if st.next_id == i32::MAX { 1 } else { st.next_id + 1 };
        let ctrl = Arc::new(SlotControl {
            stop: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            volume_bits: AtomicU32::new(vol.to_bits()),
            child_pid: AtomicI32::new(0),
            wake_mu: Mutex::new(false),
            wake_cv: Condvar::new(),
            spatial: pos.is_some(),
            pos: Mutex::new(pos.unwrap_or([0.0; 3])),
        });
        let worker_ctrl = Arc::clone(&ctrl);
        let spawned = thread::Builder::new()
            .name("kero-audio".into())
            .spawn(move || stream_loop(h, owned_path, looping, worker_ctrl));
        let Ok(join) = spawned else {
            drop(st);
            for j in finished {
                let _ = j.join();
            }
            return 0;
        };
        st.slots.push(Slot { id, ctrl, join: Some(join) });
        (id, finished)
    };
    for j in finished {
        let _ = j.join();
    }
    id
}

pub fn stop(id: i32) -> bool {
    let removed = {
        let mut st = host::lock(&STATE);
        let Some(idx) = st.slots.iter().position(|s| s.id == id) else {
            return false;
        };
        st.slots.swap_remove(idx)
    };
    removed.ctrl.cancel();
    if let Some(j) = removed.join {
        let _ = j.join();
    }
    true
}

pub fn set_volume(id: i32, volume: f32) -> bool {
    let vol = clamp_volume(volume);
    let st = host::lock(&STATE);
    let Some(slot) = st.slots.iter().find(|s| s.id == id && s.ctrl.alive.load(Acquire)) else {
        return false;
    };
    slot.ctrl.volume_bits.store(vol.to_bits(), Release);
    true
}

pub fn move_pos(id: i32, x: f32, y: f32, z: f32) -> bool {
    let st = host::lock(&STATE);
    let Some(slot) = st.slots.iter().find(|s| s.id == id && s.ctrl.alive.load(Acquire)) else {
        return false;
    };
    if !slot.ctrl.spatial {
        return false;
    }
    *slot.ctrl.pos.lock().unwrap_or_else(|e| e.into_inner()) = [x, y, z];
    true
}

pub fn is_playing(id: i32) -> i32 {
    let (res, finished) = {
        let mut st = host::lock(&STATE);
        let finished = reap_finished(&mut st);
        let playing = if st.slots.iter().any(|s| s.id == id && s.ctrl.alive.load(Acquire)) { 1 } else { 0 };
        (playing, finished)
    };
    for j in finished {
        let _ = j.join();
    }
    res
}

pub fn shutdown() {
    let slots = {
        let mut st = host::lock(&STATE);
        st.closed = true;
        std::mem::take(&mut st.slots)
    };
    for s in &slots {
        s.ctrl.cancel();
    }
    for mut s in slots {
        if let Some(j) = s.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_mod::{ABI_VERSION, HostApi};

    #[test]
    fn format_and_volume_validation() {
        assert!(valid_format(48_000, 2));
        assert!(valid_format(8000, 1));
        assert!(!valid_format(4000, 2));
        assert!(!valid_format(48_000, 6));
        assert_eq!(clamp_volume(1.5), 1.0);
        assert_eq!(clamp_volume(-0.2), 0.0);
        assert_eq!(clamp_volume(f32::NAN), 0.0);
        assert_eq!(clamp_volume(0.4), 0.4);
    }

    #[test]
    fn target_queued_frames_stays_under_ring_capacity() {
        for rate in [8000u32, 22_050, 44_100, 48_000, 96_000, 192_000] {
            let ring_cap = (rate as usize) / 5;
            let target = target_queued_frames(rate);
            assert!(target < ring_cap, "rate={rate}: target={target} >= ring_cap={ring_cap}");
        }
    }

    #[test]
    fn sanitize_pcm_zeroes_non_finite_samples() {
        let mut buf = [0.5f32, f32::NAN, -0.25, f32::INFINITY, f32::NEG_INFINITY, 0.0];
        sanitize_pcm(&mut buf);
        assert_eq!(buf, [0.5, 0.0, -0.25, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn ffmpeg_input_uses_explicit_file_scheme() {
        assert_eq!(ffmpeg_file_input("-weird:name.m4a"), "file:-weird:name.m4a");
        assert_eq!(ffmpeg_file_input("/music/foo:bar.aac"), "file:/music/foo:bar.aac");
    }

    #[test]
    fn has_programs_api_checks_table_size_not_network_ctx() {
        let make = |size: u32| {
            let mut raw = Box::<HostApi>::new_zeroed();
            let p = raw.as_mut_ptr();
            unsafe {
                (&raw mut (*p).abi_version).write(ABI_VERSION);
                (&raw mut (*p).size).write(size);
                // `programs.ctx == 0` is normal for mods without `network = true`.
                (&raw mut (*p).programs).write(pengvin_mod::programs::ProgramsApi::unsupported(0));
                raw.assume_init()
            }
        };
        let v1_3 = std::mem::offset_of!(HostApi, screens) as u32;
        let v1_4 = std::mem::offset_of!(HostApi, register_command) as u32;
        let h_1_3 = unsafe { Host::from_raw(&*make(v1_3)) }.unwrap();
        let h_1_4 = unsafe { Host::from_raw(&*make(v1_4)) }.unwrap();
        let h_full = unsafe { Host::from_raw(&*make(size_of::<HostApi>() as u32)) }.unwrap();
        assert!(!has_programs_api(&h_1_3));
        assert!(has_programs_api(&h_1_4));
        assert!(has_programs_api(&h_full));
    }

    #[test]
    fn empty_and_missing_paths_fail_cleanly() {
        assert_eq!(play("", 1.0, false, None), 0);
        assert_eq!(play("/nonexistent/kerosene-audio-test.wav", 1.0, false, None), 0);
        assert_eq!(is_playing(999), 0);
        assert!(!stop(999));
        assert!(!set_volume(999, 0.5));
        assert!(!move_pos(999, 0.0, 0.0, 0.0));
    }
}
