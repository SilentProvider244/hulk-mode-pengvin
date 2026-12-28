//! Tier 2: the library cargo built for this run (`libhulk_mode.so`), as the title's host
//! sees it. The load test opens it in this test's own process, with a stand-in for PengVIn's
//! ABI v1 mod host. Every host function the stand-in does not provide aborts the process, so
//! the test also shows which host functions loading touches.
//!
//! One load test: the library can be loaded only once per process (it pins itself), and the
//! signal handlers it installs are process-wide.
//!
//! The library is built with optimisation in every profile (the workspace's Cargo.toml):
//! only optimised code keeps a thread-local's address across a fiber's move to another
//! thread, which the load test checks by ticking across two OS threads.
#![allow(dead_code)]
use pengvin_mod::{
    ABI_VERSION, EntryFn, HostApi, ModCallbacks, Utf8,
    hooks::{MemoryApi, NativesApi},
    input::{InputApi, Pad, PadVendor},
    overlay::{MeshVertex, Overlay},
};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};

const BUILD: u32 = 1794606036;
const RTLD_NOW: c_int = 2;
const SIGSEGV: c_int = 11;
const SA_SIGINFO: c_int = 4;
const SA_NODEFER: c_int = 0x4000_0000;
const PROT_NONE: c_int = 0;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_SHARED: c_int = 1;
const MAP_PRIVATE: c_int = 2;
const MAP_ANONYMOUS: c_int = 0x20;
const PAGE: usize = 4096;

/// glibc's `struct sigaction` on x86-64.
#[repr(C)]
struct SigAction {
    handler: usize,
    mask: [u64; 16],
    flags: c_int,
    restorer: usize,
}

#[repr(C)]
struct DlInfo {
    fname: *const c_char,
    fbase: *mut c_void,
    sname: *const c_char,
    saddr: *mut c_void,
}

unsafe extern "C" {
    fn memfd_create(name: *const c_char, flags: u32) -> c_int;
    fn ftruncate(fd: c_int, len: i64) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn munmap(at: *mut c_void, len: usize) -> c_int;
    fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
    fn dladdr(address: *const c_void, info: *mut DlInfo) -> c_int;
    fn sigaction(sig: c_int, act: *const SigAction, old: *mut SigAction) -> c_int;
    fn mmap(
        address: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn mprotect(address: *mut c_void, len: usize, prot: c_int) -> c_int;
    fn alarm(seconds: u32) -> u32;
}

// ---- the stand-in ABI v1 host -----------------------------------------------------------

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
static TOASTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Faults PengVIn's router (here: the stand-in below) was handed.
static ROUTED: AtomicUsize = AtomicUsize::new(0);
static OVERLAY_RECTS: AtomicUsize = AtomicUsize::new(0);
static OVERLAY_TEXTS: AtomicUsize = AtomicUsize::new(0);
/// GameInput buttons held on the pad in slot 0, or `NO_PAD`.
static PAD: AtomicU32 = AtomicU32::new(NO_PAD);
const NO_PAD: u32 = u32::MAX;

fn missing() -> ! {
    eprintln!("the port called a host function the stand-in does not provide");
    eprintln!("{}\n{}", std::backtrace::Backtrace::force_capture(), LOG.lock().map(|l| l.join("\n")).unwrap_or_default());
    std::process::abort()
}
extern "C" fn trap() {
    missing()
}

unsafe extern "C" fn host_log(_ctx: usize, _level: u8, msg: Utf8) {
    // SAFETY: the mod lends `msg` for this synchronous call.
    if let Some(text) = unsafe { msg.text(8192) } {
        LOG.lock().unwrap().push(text.to_owned());
    }
}

unsafe extern "C" fn host_toast(_ctx: usize, msg: Utf8, _duration_ms: u32) {
    // SAFETY: the mod lends `msg` for this synchronous call.
    if let Some(text) = unsafe { msg.text(1024) } {
        TOASTS.lock().unwrap().push(text.to_owned());
    }
}

unsafe extern "C" fn natives_resolve(_name: Utf8) -> u64 {
    0
}
extern "C" fn natives_exists(_hash: u64) -> bool {
    true
}

const ME: [u64; 2] = [0x1111, 0x2222];
const OTHER: [u64; 2] = [0x3333, 0x4444];
/// The other one stands next to you in the game's list of people.
static CROWD: AtomicUsize = AtomicUsize::new(0);
static NEARBY: [u64; 8] = [0, 0, 1, 0, 0, OTHER[0], OTHER[1], 0];
static HULK: AtomicUsize = AtomicUsize::new(0);
static HIDDEN: AtomicUsize = AtomicUsize::new(0);
static CLEAR: AtomicUsize = AtomicUsize::new(0);
static GONE: AtomicUsize = AtomicUsize::new(0);
static ASKED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// Who each blow came from.
static BLOWS: Mutex<Vec<[u64; 2]>> = Mutex::new(Vec::new());
static CALLS: Mutex<std::collections::BTreeMap<u64, u32>> = Mutex::new(std::collections::BTreeMap::new());
static AT: Mutex<[f32; 3]> = Mutex::new([100.0, 200.0, 31.7]);
const KYLE: &str = "cs_kyle_monster";

/// A street with the player and one more person on it, as far as the mod asks.
unsafe extern "C" fn natives_invoke(hash: u64, args: *const u64, n: usize, out: *mut u64, cap: usize) -> bool {
    *CALLS.lock().unwrap().entry(hash).or_default() += 1;
    // SAFETY: the mod lends `args` for this call.
    let a = if n == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(args, n) } };
    let f = |x: f32| u64::from(x.to_bits());
    if hash == 0x29C0E72B968EA831 {
        BLOWS.lock().unwrap().push([a[4], a[5]]);
    }
    if hash == 0x8173B594DC070A03 && CROWD.load(SeqCst) != 0 {
        // GET_PED_NEARBY_PEDS: the game's array, one entry.
        // SAFETY: the mod's own buffer for the array's address.
        unsafe { (a[2] as *mut u64).write(NEARBY.as_ptr() as u64) };
    }
    let v = |p: [f32; 3]| [f(p[0]) | f(p[1]) << 32, f(p[2])];
    let of = |i: usize| f32::from_bits((a.get(i / 2).copied().unwrap_or(0) >> (32 * (i % 2))) as u32);
    let first = [a.first().copied().unwrap_or(0), a.get(1).copied().unwrap_or(0)];
    let mine = first == ME;
    let there = mine || first == OTHER;
    let at = *AT.lock().unwrap();
    let place = if mine { at } else { [100.0, 201.5, 31.0] };
    let r: [u64; 2] = match hash {
        0x6471F11FF69D8A77 => ME,                                                   // PLAYER_PED_ID
        0x805BFB3500369134 if mine => [u64::from(HIDDEN.load(SeqCst) == 0), 0],      // visible
        0x37B27ED0E86B4B03 if mine => { if a.get(2) == Some(&1) { HIDDEN.store(0, SeqCst) }; [0, 0] }
        0xB050D415E44AFE9D => [if mine && CLEAR.load(SeqCst) != 0 { 0 } else { 255 }, 0], // alpha
        0xB88626548BB4610B if mine => { CLEAR.store(0, SeqCst); [0, 0] }
        0x273014C35F437051 => [u64::from(GONE.load(SeqCst) == 0), 0],                  // ready to render
        0xD1F0E9882BD42914 | 0xD225B15A307E896E | 0x805BFB3500369134 | 0x5650E9B5DFB780F2 | 0x4C80A64DFE011982
        | 0x566D8862467FF9E2 => [u64::from(there), 0],                              // exists, ped, visible, drawable, on foot, human
        0x6DEF2C9A2589560C => [if mine && HULK.load(SeqCst) != 0 { HULK.load(SeqCst) as u64 } else { 77 }, 0],
        0x6C660BB25792A0F9 => v(place),
        0xBF1794B1E83F8039 => v([place[0], place[1], place[2] + 0.6]),
        0x4F1ED7B7E7660CD7 => v([place[0] + of(4), place[1] + of(5), place[2] + of(6)]),
        0x5F709C16F2C4A451 => [f(place[2] - 30.0), 0],
        0x158C3F087DC97878 | 0x92E8F3C3EA28A89F => [200, 0],
        0x53E25C7ADC65CCAE if mine => {
            *AT.lock().unwrap() = [of(4), of(5), of(6)];
            [0, 0]
        }
        0xF848F103C6D37271 => { ASKED.lock().unwrap().push(first[0]); [0, 0] }       // IS_MODEL_VALID: not in this street
        _ => [0, 0],
    };
    for i in 0..cap.min(2) {
        // SAFETY: `cap` results fit.
        unsafe { out.add(i).write(r[i]) };
    }
    true
}

static CHAIN: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static REMOVED: AtomicUsize = AtomicUsize::new(0);
/// PengVIn's rule: the function has to start with the bytes the mod expects.
unsafe extern "C" fn detour_install(_: usize, desc: *const pengvin_mod::detours::DetourDesc, handle: *mut u64) -> u32 {
    // SAFETY: a full descriptor for this call, a target in the mapped image.
    unsafe {
        let d = &*desc;
        let want = std::slice::from_raw_parts(d.expected, d.expected_len);
        let have = std::slice::from_raw_parts(d.target as *const u8, d.expected_len);
        if want != have {
            return 99;
        }
        if !d.out_original.is_null() {
            d.out_original.write(d.target);
        }
        let mut c = CHAIN.lock().unwrap();
        c.push((d.target, d.detour));
        handle.write(c.len() as u64);
    }
    0
}
unsafe extern "C" fn detour_remove(_: usize, _: u64) -> u32 {
    REMOVED.fetch_add(1, SeqCst);
    0
}
unsafe extern "C" fn detour_flag(_: usize, _: u64, _: bool) -> u32 { 0 }
unsafe extern "C" fn detour_target(_: usize, _: usize, _: bool) -> u32 { 0 }

static PLAYED: AtomicUsize = AtomicUsize::new(0);
unsafe extern "C" fn clip_pcm(_: usize, slot: u32, rate: u32, channels: u16, samples: *const f32, len: usize, gain: f32) -> bool {
    assert!(slot < 8 && (8000..=192_000).contains(&rate) && (1..=2).contains(&channels) && len > 0);
    assert!((0.0..=1.0).contains(&gain));
    // SAFETY: `len` samples for this call.
    assert!(unsafe { std::slice::from_raw_parts(samples, len) }.iter().all(|s| s.abs() <= 1.0));
    PLAYED.fetch_add(1, SeqCst);
    true
}
unsafe extern "C" fn clip_stop(_: usize, _: u32) {}
unsafe extern "C" fn clip_playing(_: usize, _: u32) -> bool { false }
unsafe extern "C" fn clip_volume(_: usize, _: u32, _: f32) {}
extern "C" fn natives_on_script_thread() -> bool {
    true
}
extern "C" fn natives_script_thread() -> usize {
    0
}

unsafe extern "C" fn memory_read(_addr: usize, _out: *mut u8, _len: usize) -> bool {
    false
}
unsafe extern "C" fn memory_write(_addr: usize, _data: *const u8, _len: usize) -> bool {
    false
}
extern "C" fn memory_is_readable(addr: usize, len: usize) -> bool {
    let list = NEARBY.as_ptr() as usize;
    addr >= list && addr + len <= list + size_of_val(&NEARBY)
}
unsafe extern "C" fn memory_find_pattern(_start: usize, _len: usize, _pattern: Utf8) -> usize {
    0
}
unsafe extern "C" fn memory_call_win64(
    _func: usize,
    _args: *const u64,
    _arg_count: usize,
    _out_rax: *mut u64,
    _out_signal: *mut u32,
) -> bool {
    false
}
extern "C" fn memory_title_tls_block() -> usize {
    0
}
extern "C" fn memory_win32_tid() -> u32 {
    1
}

extern "C" fn input_focus(_ctx: usize, _active: bool) -> bool {
    false
}
extern "C" fn input_block_title(_ctx: usize, _mask: u32) {}
extern "C" fn input_is_key_down(_vk: u8) -> bool {
    false
}
unsafe extern "C" fn input_pad_state(slot: u32, out: *mut Pad) -> bool {
    let buttons = PAD.load(SeqCst);
    if slot != 0 || buttons == NO_PAD {
        return false;
    }
    // SAFETY: the mod's own `Pad`, valid for this synchronous call.
    unsafe { out.write(Pad { buttons, ..Pad::default() }) };
    true
}
extern "C" fn input_pad_vendor(_slot: u32) -> u8 {
    PadVendor::Generic as u8
}
unsafe extern "C" fn input_pointer_pos(_out_x: *mut f32, _out_y: *mut f32) -> bool {
    false
}
extern "C" fn input_set_cursor_visible(_ctx: usize, _visible: bool) {}
extern "C" fn input_window_focused() -> bool {
    true
}

/// A full ABI v1 `HostApi`: every unused sub-table points at `trap`.
static ACTION: Mutex<Option<(String, u8, u8, pengvin_mod::actions::ActionFn, usize)>> = Mutex::new(None);
unsafe extern "C" fn action_register(_: usize, desc: *const pengvin_mod::actions::ActionDesc) -> u32 {
    // SAFETY: the mod lends `desc` for this call.
    let d = unsafe { &*desc };
    let id = unsafe { d.id.text(64) }.unwrap().to_owned();
    *ACTION.lock().unwrap() = Some((id, d.default_key.vk, d.default_key.modifiers, d.callback.unwrap(), d.user));
    7
}
unsafe extern "C" fn action_is_down(_: usize, _: u32) -> bool {
    false
}
unsafe extern "C" fn action_binding(_: usize, id: u32, key: *mut pengvin_mod::actions::KeyChord, _: *mut pengvin_mod::actions::PadChord) -> bool {
    // SAFETY: the mod's own out pointer.
    unsafe { key.write(pengvin_mod::actions::KeyChord::new(b'J', 1)) };
    id == 7
}
unsafe extern "C" fn action_format(_: usize, _: u32, buf: *mut u8, cap: usize) -> usize {
    let name = b"Ctrl+J";
    // SAFETY: `buf` has `cap` bytes.
    unsafe { buf.copy_from_nonoverlapping(name.as_ptr(), name.len().min(cap)) };
    name.len()
}
fn mock_host_api(
    timestamp: u32,
    image: usize,
    image_size: u32,
    data_dir: &'static str,
    mod_dir: &'static str,
) -> Box<HostApi> {
    let mut h = Box::<HostApi>::new_uninit();
    let p = h.as_mut_ptr();
    // SAFETY: the box holds a `HostApi`; every word is written before it is read.
    unsafe {
        let words = p.cast::<usize>();
        for i in 0..size_of::<HostApi>() / size_of::<usize>() {
            words.add(i).write(trap as *const () as usize);
        }
        (&raw mut (*p).abi_version).write(ABI_VERSION);
        (&raw mut (*p).size).write(size_of::<HostApi>() as u32);
        (&raw mut (*p).title_base).write(image);
        (&raw mut (*p).title_image_size).write(image_size);
        (&raw mut (*p).title_timestamp).write(timestamp);
        (&raw mut (*p).mod_id).write(Utf8::new("Hulk Mode"));
        (&raw mut (*p).data_dir).write(Utf8::new(data_dir));
        (&raw mut (*p).mod_dir).write(Utf8::new(mod_dir));
        (&raw mut (*p).ctx).write(0);
        (&raw mut (*p).log).write(host_log);
        (&raw mut (*p).toast).write(host_toast);
        (&raw mut (*p).natives).write(NativesApi {
            resolve: natives_resolve,
            exists: natives_exists,
            invoke: natives_invoke,
            on_script_thread: natives_on_script_thread,
            script_thread: natives_script_thread,
        });
        (&raw mut (*p).memory).write(MemoryApi {
            read: memory_read,
            write: memory_write,
            is_readable: memory_is_readable,
            find_pattern: memory_find_pattern,
            call_win64: memory_call_win64,
            title_tls_block: memory_title_tls_block,
            win32_tid: memory_win32_tid,
        });
        (&raw mut (*p).input).write(InputApi {
            ctx: 0,
            focus: input_focus,
            block_title: input_block_title,
            is_key_down: input_is_key_down,
            pad_state: input_pad_state,
            pad_vendor: input_pad_vendor,
            pointer_pos: input_pointer_pos,
            set_cursor_visible: input_set_cursor_visible,
            window_focused: input_window_focused,
        });
        (&raw mut (*p).actions).write(pengvin_mod::actions::ActionsApi { ctx: 0, register: action_register });
        (&raw mut (*p).actions_ext).write(pengvin_mod::actions::ActionsExtApi {
            ctx: 0,
            is_down: action_is_down,
            get_binding: action_binding,
            format_binding: action_format,
        });
        (&raw mut (*p).code.ctx).write(0);
        (&raw mut (*p).audio.clip_play_pcm).write(clip_pcm);
        (&raw mut (*p).audio.clip_stop).write(clip_stop);
        (&raw mut (*p).audio.clip_is_playing).write(clip_playing);
        (&raw mut (*p).audio.clip_set_volume).write(clip_volume);
        (&raw mut (*p).detours).write(pengvin_mod::detours::DetoursApi {
            ctx: 1,
            install: detour_install,
            remove: detour_remove,
            set_enabled: detour_flag,
            set_target_enabled: detour_target,
        });
        h.assume_init()
    }
}

#[allow(clippy::too_many_arguments)]
mod mock_overlay_fns {
    use super::*;

    pub unsafe extern "C" fn rect(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
        OVERLAY_RECTS.fetch_add(1, SeqCst);
    }
    pub unsafe extern "C" fn outline(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    pub unsafe extern "C" fn line(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    pub unsafe extern "C" fn text(
        _: usize,
        _: f32,
        _: f32,
        _: Utf8,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: i32,
    ) {
        OVERLAY_TEXTS.fetch_add(1, SeqCst);
    }
    pub unsafe extern "C" fn measure(_: usize, _: Utf8, _: f32, _: *mut f32, _: *mut f32) {}
    pub unsafe extern "C" fn image(
        _: usize,
        _: Utf8,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> i32 {
        1
    }
    pub unsafe extern "C" fn push_clip(_: usize, _: f32, _: f32, _: f32, _: f32) {}
    pub unsafe extern "C" fn pop_clip(_: usize) {}
    pub unsafe extern "C" fn canvas_create(_: usize, _: u32, _: u32) -> u32 {
        0
    }
    pub unsafe extern "C" fn canvas_update(
        _: usize,
        _: u32,
        _: *const u8,
        _: usize,
        _: u32,
    ) -> i32 {
        0
    }
    pub unsafe extern "C" fn canvas_draw(
        _: usize,
        _: u32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> i32 {
        0
    }
    pub unsafe extern "C" fn canvas_destroy(_: usize, _: u32) {}
    pub unsafe extern "C" fn image_release(_: usize, _: Utf8) -> i32 {
        0
    }
    pub unsafe extern "C" fn image_load_memory(
        _: usize,
        _: u64,
        _: *const u8,
        _: usize,
        _: *mut u32,
        _: *mut u32,
    ) -> i32 {
        0
    }
    pub unsafe extern "C" fn image_draw_memory(
        _: usize,
        _: u64,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: i32,
    ) -> i32 {
        0
    }
    pub unsafe extern "C" fn image_release_memory(_: usize, _: u64) -> i32 {
        0
    }
    pub unsafe extern "C" fn canvas_update_rect(
        _: usize,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: *const u8,
        _: usize,
        _: u32,
    ) -> i32 {
        0
    }
    pub unsafe extern "C" fn circle(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    pub unsafe extern "C" fn triangle(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    pub unsafe extern "C" fn rect_gradient(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: *const [f32; 4],
    ) {
    }
    pub unsafe extern "C" fn draw_mesh(
        _: usize,
        _: u32,
        _: *const MeshVertex,
        _: usize,
        _: *const u32,
        _: usize,
    ) {
    }
}

fn mock_overlay(width: f32, height: f32) -> Overlay {
    Overlay {
        size: size_of::<Overlay>() as u32,
        ctx: 0,
        width,
        height,
        rect: mock_overlay_fns::rect,
        outline: mock_overlay_fns::outline,
        line: mock_overlay_fns::line,
        text: mock_overlay_fns::text,
        measure: mock_overlay_fns::measure,
        image: mock_overlay_fns::image,
        push_clip: mock_overlay_fns::push_clip,
        pop_clip: mock_overlay_fns::pop_clip,
        canvas_create: mock_overlay_fns::canvas_create,
        canvas_update: mock_overlay_fns::canvas_update,
        canvas_draw: mock_overlay_fns::canvas_draw,
        canvas_destroy: mock_overlay_fns::canvas_destroy,
        image_add: mock_overlay_fns::image,
        image_release: mock_overlay_fns::image_release,
        image_load_memory: mock_overlay_fns::image_load_memory,
        image_draw_memory: mock_overlay_fns::image_draw_memory,
        image_release_memory: mock_overlay_fns::image_release_memory,
        canvas_update_rect: mock_overlay_fns::canvas_update_rect,
        canvas_draw_add: mock_overlay_fns::canvas_draw,
        circle: mock_overlay_fns::circle,
        triangle: mock_overlay_fns::triangle,
        rect_gradient: mock_overlay_fns::rect_gradient,
        draw_mesh: mock_overlay_fns::draw_mesh,
    }
}

/// PengVIn's fault router: it owns the fault and lets the access through.
extern "C" fn router(_: c_int, info: *const u8, _: *mut c_void) {
    ROUTED.fetch_add(1, SeqCst);
    // SAFETY: the kernel's siginfo_t; si_addr is at offset 16 on x86-64.
    let address = unsafe { info.add(16).cast::<usize>().read() };
    // SAFETY: a page this test mapped.
    if address == 0
        || unsafe { mprotect((address & !(PAGE - 1)) as *mut c_void, PAGE, PROT_READ | PROT_WRITE) }
            != 0
    {
        missing()
    }
}

fn handler_now() -> usize {
    let mut now = SigAction { handler: 0, mask: [0; 16], flags: 0, restorer: 0 };
    // SAFETY: reads the current action only.
    assert_eq!(unsafe { sigaction(SIGSEGV, std::ptr::null(), &mut now) }, 0);
    now.handler
}

fn object_of(address: usize) -> usize {
    let mut info = DlInfo {
        fname: std::ptr::null(),
        fbase: std::ptr::null_mut(),
        sname: std::ptr::null(),
        saddr: std::ptr::null_mut(),
    };
    // SAFETY: dladdr only reads the loader's tables.
    if unsafe { dladdr(address as *const c_void, &mut info) } == 0 {
        return 0;
    }
    info.fbase as usize
}

fn map(prot: c_int) -> usize {
    // SAFETY: a fresh anonymous mapping.
    let p = unsafe { mmap(std::ptr::null_mut(), 16 * PAGE, prot, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) };
    assert_ne!(p as isize, -1, "mmap");
    p as usize
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn log_lines() -> String {
    LOG.lock().unwrap().join(" | ")
}

/// The library cargo built for this run: a cdylib built for tests is not copied into the
/// profile folder, so it is the newest `libhulk_mode.so` of the profile's build units (or of
/// `deps/` in cargo's older layout).
fn library() -> PathBuf {
    if let Ok(named) = std::env::var("HULK_LIB") {
        return named.into();
    }
    let exe = std::env::current_exe().unwrap();
    for folder in exe.ancestors().skip(1) {
        let units = std::fs::read_dir(folder.join("build/hulk-mode")).into_iter().flatten().flatten();
        let mut found: Vec<PathBuf> = units
            .map(|unit| unit.path().join("out/libhulk_mode.so"))
            .chain([folder.join("deps/libhulk_mode.so")])
            .filter(|path| path.is_file())
            .collect();
        found.sort_by_key(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok());
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    panic!("no libhulk_mode.so beside {}", exe.display())
}

#[test]
fn the_library_exports_only_the_mod_entry_and_carries_the_launchers_metadata() {
    use object::{Object, ObjectSection, ObjectSymbol};
    let bytes = std::fs::read(library()).unwrap();
    let elf = object::File::parse(&*bytes).unwrap();
    let exported: Vec<&str> = elf
        .dynamic_symbols()
        .filter(|s| s.is_definition() && s.is_global())
        .map(|s| s.name().unwrap())
        .collect();
    assert_eq!(exported, ["pengvin_mod_entry"]);
    // The launcher's limits: a section of up to 4 KiB, JSON with short printable fields.
    let section = elf.section_by_name(".pengvin.mod").expect("no .pengvin.mod section");
    let raw = section.data().unwrap();
    assert!(raw.len() <= 4096, "{} bytes", raw.len());
    let meta: serde_json::Value = serde_json::from_slice(raw.strip_suffix(b"\0").unwrap_or(raw)).unwrap();
    for (key, limit) in [("name", 64), ("author", 64), ("version", 32), ("description", 320)] {
        let value = meta[key].as_str().unwrap_or_default();
        let fits = !value.is_empty() && value.chars().count() <= limit && !value.chars().any(char::is_control);
        assert!(fits, "{key}: {value:?}");
    }
}

/// The title's own code (text.bin, from the installed game: not part of the mod) behind a PE header of its build.
fn title() -> Option<usize> {
    const IMAGE: usize = 0x0B06_D000;
    let code = std::fs::read(std::env::var("HULK_TITLE_TEXT").ok()?).unwrap();
    // SAFETY: a fresh private mapping, filled once.
    unsafe {
        let p = mmap(std::ptr::null_mut(), IMAGE, PROT_READ | PROT_WRITE | 4, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0) as usize;
        assert_ne!(p as isize, -1);
        std::ptr::copy_nonoverlapping(code.as_ptr(), (p + 0x1000) as *mut u8, code.len().min(IMAGE - 0x1000));
        // text.bin was read from the running game, with Kerosene's detour at the pose routine: the function's own start.
        let pose = [0x41u8, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0x28, 1, 0, 0];
        std::ptr::copy_nonoverlapping(pose.as_ptr(), (p + 0x04DA_5740) as *mut u8, pose.len());
        ((p + 0x3C) as *mut u32).write(0x80);
        ((p + 0x80) as *mut u32).write(0x4550);
        ((p + 0x88) as *mut u32).write(BUILD);
        ((p + 0x80 + 0x50) as *mut u32).write(IMAGE as u32);
        Some(p)
    }
}

#[test]
fn it_loads_hooks_and_plays_the_hulk_in_a_street_of_the_tests_own() {
    // SAFETY: plain libc call: a hang fails.
    unsafe { alarm(120) };
    let Some(image) = title() else { return eprintln!("HULK_TITLE_TEXT is not set: skipped") };
    let temp = TempDir(std::env::temp_dir().join(format!("hulk-smoke-{}", std::process::id())));
    let data = temp.0.join(".pengvin/data/hulk-mode");
    std::fs::create_dir_all(&data).unwrap();
    let data_str: &'static str = Box::leak(data.to_str().unwrap().to_owned().into_boxed_str());
    let router_action = SigAction { handler: router as *const () as usize, mask: [0; 16], flags: SA_SIGINFO | SA_NODEFER, restorer: 0 };
    // SAFETY: the stand-in router, installed before the library as PengVIn does.
    assert_eq!(unsafe { sigaction(SIGSEGV, &router_action, std::ptr::null_mut()) }, 0);
    let path = CString::new(library().to_str().unwrap()).unwrap();
    // SAFETY: the library under test and its entry point.
    let entry: EntryFn = unsafe {
        let handle = dlopen(path.as_ptr(), RTLD_NOW);
        assert!(!handle.is_null(), "dlopen: {:?}", CStr::from_ptr(dlerror()));
        std::mem::transmute(dlsym(handle, c"pengvin_mod_entry".as_ptr()))
    };
    let package = env!("CARGO_MANIFEST_DIR");
    let other = mock_host_api(BUILD + 1, image, 0x0B06_D000, data_str, package);
    let mut cb = ModCallbacks::default();
    // SAFETY: a full HostApi and zeroed ModCallbacks, as PengVIn passes them.
    assert!(!unsafe { entry(&*other, &mut cb) }, "another build was accepted");
    let host = mock_host_api(BUILD, image, 0x0B06_D000, data_str, package);
    let mut cb = ModCallbacks::default();
    // SAFETY: as above.
    assert!(unsafe { entry(&*host, &mut cb) }, "refused: {}", log_lines());
    let targets: Vec<usize> = CHAIN.lock().unwrap().iter().map(|c| c.0 - image).collect();
    assert_eq!(targets, [0x04DA_5740, 0x0435_EC20, 0x048B_0590], "{}", log_lines());

    let (tick, on_key, shutdown, user) = (cb.tick.unwrap(), cb.on_key.unwrap(), cb.shutdown.unwrap(), cb.user);
    let on_gamepad = cb.on_gamepad.unwrap();
    let mut frame = 1;
    let mut run = |frames: u32| {
        for _ in 0..frames {
            // SAFETY: `user` and `tick` stay valid until `shutdown`.
            unsafe { tick(user, frame, 1.0 / 60.0, true) };
            frame += 1;
            thread::sleep(Duration::from_millis(12));
        }
    };
    let press = |vk: u8, down: bool| {
        // SAFETY: a valid key callback.
        unsafe { on_key(user, vk, down, 0, 0) };
    };
    let count = |h: u64| CALLS.lock().unwrap().get(&h).copied().unwrap_or(0);
    run(20);
    assert!(ASKED.lock().unwrap().is_empty());
    assert_eq!(count(0x53E25C7ADC65CCAE), 0, "moved somebody without being asked");
    // Another key does nothing, his key asks for his model.
    press(b'G', true);
    run(5);
    press(b'G', false);
    assert_eq!(PLAYED.load(SeqCst), 0);
    press(0x2D, true);
    run(10);
    press(0x2D, false);
    run(60);
    assert!(ASKED.lock().unwrap().is_empty(), "Insert is VISE's");
    let (id, vk, mods, fire, arg) = ACTION.lock().unwrap().clone().expect("no hotkey registered");
    assert_eq!((id.as_str(), vk, mods), ("hulk", b'G', pengvin_mod::input::MOD_CTRL | pengvin_mod::input::MOD_SHIFT));
    // SAFETY: the callback PengVIn would call.
    unsafe { fire(arg, 7) };
    run(70);
    let kyle = *ASKED.lock().unwrap().first().unwrap_or_else(|| panic!("the hotkey did nothing: {}", log_lines()));
    // The pad's way: L3 and the d-pad's right, which the title doesn't get.
    let asked = ASKED.lock().unwrap().len();
    PAD.store(0x40 | 0x1000_0000, SeqCst);
    let raw = |bits: u32| {
        PAD.store(bits, SeqCst);
        let mut pad = Pad { buttons: bits, ..Pad::default() };
        // SAFETY: `pad` is this call's own.
        let mask = unsafe { on_gamepad(user, 0, true, &raw mut pad) };
        pad.buttons & !mask
    };
    let (l3, right) = (std::env::var("L3").map_or(0x1000, |v| v.parse().unwrap()), 0x200);
    raw(l3);
    run(3);
    let got = raw(l3 | right);
    run(10);
    assert_eq!(got & right, 0, "the title got the d-pad with L3 held");
    raw(0);
    run(60);
    assert!(ASKED.lock().unwrap().len() > asked, "L3 + d-pad right did nothing: {}", log_lines());
    PAD.store(NO_PAD, SeqCst);

    // Now he is there: every one of his moves, pressed one after the other.
    CROWD.store(1, SeqCst);
    HULK.store(kyle as usize, SeqCst);
    run(150);
    CROWD.store(0, SeqCst);
    // The shockwave of the change is his doing, before he has made any move.
    let blows = BLOWS.lock().unwrap().clone();
    assert!(!blows.is_empty(), "the shockwave hit nobody: {}", log_lines());
    assert!(blows.iter().all(|&b| b == ME), "blows from {blows:x?}");
    for key in [b'X', 0x20, b'Z', b'Y', b'B', b'T', b'G', b'U', b'X', b'X'] {
        press(key, true);
        run(8);
        press(key, false);
        run(150);
    }
    // Out of sight: hidden, see-through and no body are all noticed and put right.
    assert_eq!(count(0xB88626548BB4610B), 0, "his alpha was touched for nothing");
    HIDDEN.store(1, SeqCst);
    run(60);
    assert_eq!(HIDDEN.load(SeqCst), 0, "he stayed hidden: {}", log_lines());
    CLEAR.store(1, SeqCst);
    run(60);
    assert_eq!(CLEAR.load(SeqCst), 0, "he stayed see-through: {}", log_lines());
    assert!(!log_lines().contains("made anew"));
    GONE.store(1, SeqCst);
    run(240);
    GONE.store(0, SeqCst);
    assert!(log_lines().contains("his body is gone: made anew (1)"), "{}", log_lines());
    assert!(!log_lines().contains("made anew (2)"), "too often: {}", log_lines());
    run(60);
    // Back: he is let go, and the guard over him ends.
    HULK.store(0, SeqCst);
    run(150);
    assert_eq!(ROUTED.load(SeqCst), 0, "a fault reached PengVIn: {}", log_lines());
    // SAFETY: the last lifecycle calls.
    unsafe {
        shutdown(user);
        tick(user, 100_000, 1.0 / 60.0, true);
    }
    assert_eq!(REMOVED.load(SeqCst), 3, "hooks left behind");
    eprintln!("toasts: {:?}", TOASTS.lock().unwrap());
    eprintln!("sounds: {}", PLAYED.load(SeqCst));
    eprintln!("ini:\n{}", std::fs::read_to_string(data.join("hulk-mode.ini")).unwrap_or_else(|e| e.to_string()));
    eprintln!("log:\n{}", LOG.lock().unwrap().join("\n"));
    let _ = KYLE;
}
