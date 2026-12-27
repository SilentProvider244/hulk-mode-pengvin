//! The plugin API: ViceHook's SDK (`vicehook/inc/main.h`, Script Hook V's shape) and the
//! `pv_*` extensions of the old PengVIn Mods runtime, over `pengvin_mod::Host`. Names and C
//! signatures are the SDK's; `compat/include/vhshim.h` lists the shim's own helpers.
#![allow(non_snake_case)]
use crate::{
    draw,
    host::{self, KeyboardHandler, ScriptMain, guarded, input, lock, log},
    keyboard,
    native::{Builder, RESULT_CELLS},
    near,
    pad::XPad,
    text,
};
use pengvin_mod::input::{BLOCK_ALL_PAD, BLOCK_KEYBOARD, BLOCK_MOUSE, BLOCK_PAD_NAV};
use std::{
    cell::UnsafeCell,
    ffi::{CStr, CString, c_char, c_void},
    ptr::null_mut,
    sync::{Mutex, atomic::Ordering::*},
};

fn c_text<'a>(s: *const c_char) -> Option<std::borrow::Cow<'a, str>> {
    // SAFETY: the SDK passes nul-terminated strings, valid for the call.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_string_lossy())
}

// ---- Scripts ----------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn scriptRegister(module: *mut c_void, main: Option<ScriptMain>) {
    guarded((), || {
        if let Some(main) = main {
            host::register_script(module as usize, main);
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn scriptUnregister(module: *mut c_void) {
    guarded((), || host::unregister_scripts(Some(module as usize)))
}

/// `scriptWait` itself is C++ (compat/runtime.cpp): it sets this thread's fault guard aside
/// across the wait, since the fiber may resume on another thread.
#[unsafe(no_mangle)]
pub extern "C" fn vhshim_wait(ms: u32) {
    guarded((), || host::wait(ms))
}

#[unsafe(no_mangle)]
pub extern "C" fn vhshim_in_script() -> bool {
    host::in_script()
}

#[unsafe(no_mangle)]
pub extern "C" fn vhshim_stopping() -> bool {
    host::STOPPED.load(Acquire)
}

// ---- Natives ----------------------------------------------------------------------------

thread_local! {
    static CALL: UnsafeCell<Builder> = const { UnsafeCell::new(Builder::new()) };
}

fn with_call<R>(f: impl FnOnce(&mut Builder) -> R) -> R {
    // SAFETY: this thread's builder; no call below re-enters it.
    CALL.with(|c| f(unsafe { &mut *c.get() }))
}

static WARNED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn warn_once(hash: u64, why: &str) {
    let mut warned = lock(&WARNED);
    if warned.len() < 512 && !warned.contains(&hash) {
        warned.push(hash);
        drop(warned);
        log(&format!("native {hash:016X}: {why}"));
    }
}

fn invoke(hash: u64, args: &[u64]) -> Option<[u64; RESULT_CELLS]> {
    let h = host::host()?;
    if !h.natives().exists(hash) {
        warn_once(hash, "not bound in this title");
        return None;
    }
    // SAFETY: the plugin answers for the signature, as with ViceHook; PengVIn checks the
    // thread and argument count and recovers a faulting handler.
    host::unguarded(|| unsafe { h.natives().call::<RESULT_CELLS>(hash, args) })
}

#[unsafe(no_mangle)]
pub extern "C" fn nativeInit(hash: u64) {
    with_call(|b| b.init(hash))
}

#[unsafe(no_mangle)]
pub extern "C" fn nativePush64(cell: u64) {
    with_call(|b| b.push(cell))
}

/// The 16 result cells, zero when the call was not made; valid until the next call on
/// this thread.
#[unsafe(no_mangle)]
pub extern "C" fn nativeCall() -> *mut u64 {
    with_call(|b| {
        if b.overflowed() {
            log("a native call had more than 32 argument cells and was not made");
        }
        let cells = b.call(|hash, args| guarded(None, || invoke(hash, args)));
        cells.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn nativeExists(hash: u64) -> i32 {
    guarded(0, || i32::from(host::host().is_some_and(|h| h.natives().exists(hash))))
}

// ---- Keyboard and pad -------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn keyboardHandlerRegister(handler: Option<KeyboardHandler>) {
    guarded((), || {
        let Some(h) = handler else { return };
        let mut handlers = lock(&host::HANDLERS);
        if !handlers.iter().any(|&x| x as usize == h as usize) {
            handlers.push(h);
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn keyboardHandlerUnregister(handler: Option<KeyboardHandler>) {
    guarded((), || {
        if let Some(h) = handler {
            lock(&host::HANDLERS).retain(|&x| x as usize != h as usize);
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn blockGameInput(what: u32) {
    guarded((), || {
        input().capture.request(what);
        let mut mask = 0u32;
        if what & keyboard::BLOCK_KEYBOARD != 0 {
            mask |= BLOCK_KEYBOARD;
        }
        if what & keyboard::BLOCK_PAD_NAV != 0 {
            mask |= BLOCK_PAD_NAV;
        }
        if what & (keyboard::BLOCK_PAD_MOVEMENT | keyboard::BLOCK_PAD_LOOK)
            == (keyboard::BLOCK_PAD_MOVEMENT | keyboard::BLOCK_PAD_LOOK)
        {
            mask |= BLOCK_ALL_PAD;
        }
        if mask != 0
            && let Some(h) = host::host()
        {
            h.input().block_title(mask);
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_capture_key(vk: i32) {
    guarded((), || input().capture.request_key(vk))
}

/// # Safety
/// `out` is null or points to a `VhPad`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getPadState(out: *mut XPad) -> i32 {
    if out.is_null() {
        return 0;
    }
    let (pad, connected) = guarded((XPad::default(), false), || {
        let i = input();
        (i.frame_pad, i.connected)
    });
    // SAFETY: checked above; the caller's promise.
    unsafe { out.write(pad) };
    i32::from(connected)
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_pad_family() -> i32 {
    guarded(-1, || input().family)
}

/// `pads::guardPad`: XInput buttons to hide from the title, and those to hand it for `pass_ms`.
#[unsafe(no_mangle)]
pub extern "C" fn pv_guard_pad(hide: u32, pass: u32, pass_ms: u32) {
    guarded((), || input().guard.set(hide, pass, pass_ms, host::now_ms()))
}

#[unsafe(no_mangle)]
pub extern "C" fn gameInView() -> i32 {
    i32::from(vhshim_in_view())
}

#[unsafe(no_mangle)]
pub extern "C" fn vhshim_in_view() -> bool {
    guarded(false, || host::host().is_some_and(|h| h.input().window_focused()))
}

/// PengVIn has neither ViceHook's console nor its plugin reload: no keys of its own.
#[unsafe(no_mangle)]
pub extern "C" fn getHookKey(which: i32) -> i32 {
    if (0..=1).contains(&which) { 0 } else { -1 }
}

/// Only "no key" can be set, which is what each already has.
#[unsafe(no_mangle)]
pub extern "C" fn setHookKey(which: i32, vk: i32) -> i32 {
    i32::from((0..=1).contains(&which) && vk == 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_capture_mouse(on: i32) {
    guarded((), || {
        let focus = vhshim_in_view();
        input().mouse.set_capture(on != 0, focus);
        if on != 0
            && focus
            && let Some(h) = host::host()
        {
            h.input().block_title(BLOCK_MOUSE);
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_mouse_down(vk: i32) -> i32 {
    guarded(0, || i32::from(input().mouse.down(vk)))
}

/// A key or mouse button, while the game's window has the focus.
#[unsafe(no_mangle)]
pub extern "C" fn hulk_key_down(vk: i32) -> bool {
    guarded(false, || {
        if !vhshim_in_view() {
            return false;
        }
        let i = input();
        match vk {
            1..=6 => i.mouse.down(vk),
            _ => usize::try_from(vk).is_ok_and(|vk| i.keyboard.held(vk)),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_take_wheel() -> i32 {
    guarded(0, || input().mouse.take_wheel())
}

// ---- Drawing ----------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn drawRect(x: f32, y: f32, w: f32, h: f32, rgba: u32) {
    guarded((), || draw::rect(x, y, w, h, rgba))
}

#[unsafe(no_mangle)]
pub extern "C" fn drawText(utf8: *const c_char, x: f32, y: f32, size: f32, rgba: u32, align: i32) {
    guarded((), || {
        if let Some(t) = c_text(utf8) {
            draw::text(&text::fold(&t), x, y, size, rgba, align);
        }
    })
}

/// A path relative to the plugin's data folder, or an absolute one inside it.
#[unsafe(no_mangle)]
pub extern "C" fn createTexture(utf8_path: *const c_char) -> i32 {
    guarded(-1, || match (host::data_dir_path(), utf8_path.is_null()) {
        // SAFETY: a nul-terminated path, valid for the call.
        (Some(dir), false) => match unsafe { CStr::from_ptr(utf8_path) }.to_str() {
            Ok(path) => draw::create_texture(dir, path),
            Err(_) => -1,
        },
        _ => -1,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn releaseTexture(texture: i32) {
    guarded((), || draw::release_texture(texture))
}

#[unsafe(no_mangle)]
pub extern "C" fn drawImage(texture: i32, x: f32, y: f32, w: f32, h: f32, opacity: f32) {
    guarded((), || draw::draw_image(texture, x, y, w, h, opacity))
}

#[unsafe(no_mangle)]
pub extern "C" fn showNotification(utf8: *const c_char) {
    guarded((), || {
        if let (Some(h), Some(t)) = (host::host(), c_text(utf8)) {
            h.toast(&text::fold(&t), 5000);
        }
    })
}

/// The cached overlay viewport size, falling back to 1920x1080 before the first overlay frame.
///
/// # Safety
/// Both pointers are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vhshim_window_size(w: *mut i32, h: *mut i32) {
    let (pw, ph) = host::window_size();
    // SAFETY: the caller's promise.
    unsafe {
        if !w.is_null() {
            w.write(pw);
        }
        if !h.is_null() {
            h.write(ph);
        }
    }
}

// ---- The title and the host -------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn getGameVersion() -> u32 {
    host::host().map_or(0, |h| h.title_timestamp())
}

/// The ViceHook version the old runtime reported.
#[unsafe(no_mangle)]
pub extern "C" fn getHookVersion() -> u32 {
    0x000900
}

#[unsafe(no_mangle)]
pub extern "C" fn getGameBase() -> *mut c_void {
    host::host().map_or(null_mut(), |h| h.title_base() as *mut c_void)
}

#[unsafe(no_mangle)]
pub extern "C" fn logLine(utf8: *const c_char) {
    guarded((), || {
        if let Some(t) = c_text(utf8) {
            log(&t);
        }
    })
}

/// # Safety
/// Both pointers are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vhshim_image(base: *mut usize, size: *mut usize) {
    let (b, n) = host::host().map_or((0, 0), |h| (h.title_base(), h.title_image_size() as usize));
    // SAFETY: the caller's promise.
    unsafe {
        base.write(b);
        size.write(n);
    }
}

/// PengVIn's data folder for the plugin, `<mods>/.pengvin/data/<mod-id>`.
#[unsafe(no_mangle)]
pub extern "C" fn vhshim_data_dir() -> *const c_char {
    host::data_dir_cstr()
}

/// The folder holding the title's files, or empty when the host does not report it.
#[unsafe(no_mangle)]
pub extern "C" fn vhshim_title_dir() -> *const c_char {
    host::title_dir_cstr()
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_tls_block() -> u64 {
    guarded(0, || host::host().map_or(0, |h| h.memory().title_tls_block() as u64))
}

/// The script program of the title's current script thread: thread +0x48 is its frame,
/// frame +8 the program. Zero outside a script tick.
#[unsafe(no_mangle)]
pub extern "C" fn pv_script_program() -> u64 {
    guarded(0, || {
        let Some(h) = host::host() else { return 0 };
        let word = |at: usize| {
            let mut b = [0; 8];
            if h.memory().read(at, &mut b) {
                u64::from_le_bytes(b) as usize
            } else {
                0
            }
        };
        let thread = h.natives().script_thread();
        if thread == 0 {
            return 0;
        }
        let frame = word(thread + 0x48);
        if frame == 0 {
            return 0;
        }
        word(frame + 8) as u64
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_startup() -> i32 {
    i32::from(host::STARTUP.load(Acquire))
}

static PERSISTENT: Mutex<Vec<(CString, usize)>> = Mutex::new(Vec::new());

/// A named pointer kept for the process: set it with a value, read it with null.
#[unsafe(no_mangle)]
pub extern "C" fn pv_persistent(name: *const c_char, value: *mut c_void) -> *mut c_void {
    guarded(null_mut(), || {
        if name.is_null() {
            return null_mut();
        }
        // SAFETY: a nul-terminated name, valid for the call.
        let name = unsafe { CStr::from_ptr(name) };
        let mut kept = lock(&PERSISTENT);
        let at = match kept.iter().position(|(n, _)| n.as_c_str() == name) {
            Some(i) => i,
            None => {
                kept.push((name.to_owned(), 0));
                kept.len() - 1
            }
        };
        if !value.is_null() {
            kept[at].1 = value as usize;
        }
        kept[at].1 as *mut c_void
    })
}

/// The native host shows a plugin no other mod: add-ons that the old runtime loaded beside
/// Kerosene are not loaded here.
#[unsafe(no_mangle)]
pub extern "C" fn pv_enumerate(_callback: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>) {}

/// Display-capture exclusion needs the compositor plane the old runtime had: unavailable.
#[unsafe(no_mangle)]
pub extern "C" fn pv_capture_status() -> i32 {
    -1
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_capture_mode(_on: i32) {}

/// The upper case of `text` for `language` into `out`, nul-terminated. Its length, or 0
/// when it does not fit.
#[unsafe(no_mangle)]
pub extern "C" fn pv_uppercase(language: *const c_char, utf8: *const c_char, out: *mut c_char, cap: usize) -> i32 {
    guarded(0, || {
        let (Some(t), false) = (c_text(utf8), out.is_null()) else { return 0 };
        let lang = c_text(language).unwrap_or_default();
        let up = text::upper(&lang, &t);
        let Ok(n) = i32::try_from(up.len()) else { return 0 };
        if up.len() >= cap {
            return 0;
        }
        // SAFETY: `cap` bytes, the caller's promise; `up.len() + 1 <= cap`.
        unsafe {
            std::ptr::copy_nonoverlapping(up.as_ptr(), out.cast::<u8>(), up.len());
            out.add(up.len()).write(0);
        }
        n
    })
}

/// No HTTP client in the plugin: the check ends at once without a release tag, which
/// Kerosene shows as "couldn't check".
#[unsafe(no_mangle)]
pub extern "C" fn pv_check_update(tag: *mut c_char, size: usize, source: *mut c_char, cap: usize) -> i32 {
    for (p, n) in [(tag, size), (source, cap)] {
        if !p.is_null() && n > 0 {
            // SAFETY: at least one writable byte.
            unsafe { p.write(0) };
        }
    }
    1
}

// ---- Code near the title ----------------------------------------------------------------

const PAGE: usize = 4096;
const MEM_COMMIT_RESERVE: u64 = 0x3000;
const PAGE_READWRITE: u64 = 0x04;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PROT_READ_EXEC: i32 = 1 | 4;

/// Blocks allocated through ABI v1.6 `CodeApi::near_alloc`, so `near_seal_rx` never bypasses
/// PengVIn's memory table with raw `mprotect` and `near_free` only frees host-owned blocks.
static CODE_API_BLOCKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

unsafe extern "C" {
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
}

fn call_win64_with(h: pengvin_mod::Host, f: usize, args: &[u64]) -> Option<u64> {
    // SAFETY: PengVIn guards the call; the arguments are the function's.
    host::unguarded(|| unsafe { h.memory().call_win64(f, args) }).ok()
}

fn has_code_api(h: &pengvin_mod::Host) -> bool {
    let raw = h.raw();
    let need = std::mem::offset_of!(pengvin_mod::HostApi, code)
        + size_of::<pengvin_mod::code::CodeApi>();
    (raw.size as usize) >= need && raw.code.ctx != 0
}

fn has_detours_api(h: &pengvin_mod::Host) -> bool {
    let raw = h.raw();
    let need = std::mem::offset_of!(pengvin_mod::HostApi, detours)
        + size_of::<pengvin_mod::detours::DetoursApi>();
    (raw.size as usize) >= need && raw.detours.ctx != 0
}

fn has_regions_api(h: &pengvin_mod::Host) -> bool {
    let raw = h.raw();
    let need = std::mem::offset_of!(pengvin_mod::HostApi, regions)
        + size_of::<pengvin_mod::regions::RegionsApi>();
    (raw.size as usize) >= need && raw.regions.ctx != 0
}

/// ABI v1.6 `RegionsApi::query`: returns reservation bounds (`allocation_base`), unlike raw
/// `/proc/self/maps` which splits reserved heaps into committed sub-regions.
///
/// # Safety
/// All non-null output pointers must be writable for one element.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pv_query_region(
    addr: usize,
    out_base: *mut usize,
    out_alloc_base: *mut usize,
    out_size: *mut u64,
    out_state: *mut u32,
    out_protect: *mut u32,
) -> bool {
    guarded(false, || {
        let Some(h) = host::host() else { return false };
        if !has_regions_api(&h) {
            return false;
        }
        let mut r = pengvin_mod::regions::MemoryRegion {
            size: pengvin_mod::regions::MemoryRegion::SIZE_V1_6,
            ..Default::default()
        };
        let regions = h.raw().regions;
        // SAFETY: `r` has `SIZE_V1_6` set and is valid for the call.
        if !unsafe { (regions.query)(regions.ctx, addr, &mut r) } {
            return false;
        }
        // SAFETY: caller owns any non-null output pointers.
        unsafe {
            if !out_base.is_null() {
                *out_base = r.base;
            }
            if !out_alloc_base.is_null() {
                *out_alloc_base = r.allocation_base;
            }
            if !out_size.is_null() {
                *out_size = r.region_size;
            }
            if !out_state.is_null() {
                *out_state = r.state;
            }
            if !out_protect.is_null() {
                *out_protect = r.protect;
            }
        }
        true
    })
}

fn has_natives_ext_api(h: &pengvin_mod::Host) -> bool {
    let raw = h.raw();
    let need = std::mem::offset_of!(pengvin_mod::HostApi, natives_ext)
        + size_of::<pengvin_mod::ext::NativesExtApi>();
    (raw.size as usize) >= need && raw.natives_ext.ctx != 0
}

fn find_pattern_with(h: pengvin_mod::Host, pat: &str, need_count: bool) -> (usize, usize) {
    let base = h.title_base();
    let size = h.title_image_size() as usize;
    if base == 0 || size == 0 || pat.is_empty() {
        return (0, 0);
    }
    if need_count && has_natives_ext_api(&h) {
        let (matches, total) = h.natives_ext().find_pattern_all(base, size, pat, 1);
        return (matches.first().copied().unwrap_or(0), total);
    }
    match h.memory().find_pattern(base, size, pat) {
        Some(addr) => (addr, 1),
        None => (0, 0),
    }
}

/// Pattern search over the title image through `HostApi::natives_ext.find_pattern_all`
/// (reporting the real total match count in `*out_count`), falling back to
/// `HostApi::memory.find_pattern` when `out_count` is null or `natives_ext` is unavailable.
///
/// # Safety
/// `out_count` must be null or a valid writable pointer to `c_int`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pv_find_pattern(
    pattern: *const c_char,
    out_count: *mut std::ffi::c_int,
) -> usize {
    if !out_count.is_null() {
        // SAFETY: caller owns `out_count`.
        unsafe { *out_count = 0 };
    }
    guarded(0, || {
        let Some(h) = host::host() else { return 0 };
        let Some(pat) = c_text(pattern) else { return 0 };
        let (first, total) = find_pattern_with(h, &pat, !out_count.is_null());
        if !out_count.is_null() {
            let count = i32::try_from(total).unwrap_or(i32::MAX);
            // SAFETY: caller owns `out_count`.
            unsafe { *out_count = count };
        }
        first
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_audio_play(path: *const c_char, volume: f32, looping: i32) -> i32 {
    guarded(0, || {
        let Some(p) = c_text(path) else { return 0 };
        crate::audio::play(&p, volume, looping != 0, None)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_audio_play_at(
    path: *const c_char,
    x: f32,
    y: f32,
    z: f32,
    _range: f32,
    volume: f32,
    looping: i32,
) -> i32 {
    guarded(0, || {
        let Some(p) = c_text(path) else { return 0 };
        crate::audio::play(&p, volume, looping != 0, Some([x, y, z]))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_audio_move(id: i32, x: f32, y: f32, z: f32) -> i32 {
    guarded(0, || i32::from(crate::audio::move_pos(id, x, y, z)))
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_audio_volume(id: i32, volume: f32) -> i32 {
    guarded(0, || i32::from(crate::audio::set_volume(id, volume)))
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_audio_stop(id: i32) -> i32 {
    guarded(0, || i32::from(crate::audio::stop(id)))
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_audio_playing(id: i32) -> i32 {
    guarded(0, || crate::audio::is_playing(id))
}

#[unsafe(no_mangle)]
pub extern "C" fn pv_audio_shutdown() {
    guarded((), crate::audio::shutdown)
}

const DETOUR_KIND_NONE: i32 = 0;
const DETOUR_KIND_CHAIN: i32 = 1; // ABI v1.6+ DetoursApi
const DETOUR_KIND_LEGACY: i32 = 2; // ABI v1.2-1.5 HooksApi::install_detour

unsafe fn detour_install_with(
    h: pengvin_mod::Host,
    target: usize,
    expected: *const u8,
    expected_len: usize,
    detour: usize,
    out_original: *mut usize,
    out_handle: *mut u64,
    out_kind: *mut i32,
) -> i32 {
    if target == 0 || detour == 0 || out_original.is_null() || out_handle.is_null() || out_kind.is_null() {
        return pengvin_mod::detours::HOOK_INVALID as i32;
    }
    if !out_original.is_aligned() {
        return pengvin_mod::detours::HOOK_INVALID as i32;
    }
    if expected_len != 0 && expected.is_null() {
        return pengvin_mod::detours::HOOK_INVALID as i32;
    }
    // SAFETY: caller owns these output pointers for the call.
    unsafe {
        *out_handle = 0;
        *out_kind = DETOUR_KIND_NONE;
    }
    if has_detours_api(&h) {
        let desc = pengvin_mod::detours::DetourDesc {
            size: pengvin_mod::detours::DetourDesc::SIZE_V1_6,
            flags: 0,
            target,
            expected,
            expected_len,
            detour,
            out_original,
        };
        let mut handle = 0u64;
        let detours = h.raw().detours;
        // SAFETY: validated `has_detours_api`; `desc` and outputs remain valid for the call.
        // Never fall back to `HooksApi::install_detour` if ABI 1.6+ explicitly refuses.
        let rc = host::unguarded(|| unsafe { (detours.install)(detours.ctx, &desc, &mut handle) });
        if rc == pengvin_mod::detours::HOOK_OK {
            unsafe {
                *out_handle = handle;
                *out_kind = DETOUR_KIND_CHAIN;
            }
        } else {
            unsafe {
                *out_original = 0;
            }
        }
        return rc as i32;
    }
    // ABI 1.2-1.5 fallback: exclusive `HooksApi::install_detour`.
    // Pass `out_original` straight through so the host writes it before activating the jump.
    let hooks = h.raw().hooks;
    // SAFETY: validated non-null aligned `out_original` and non-null `expected` when `expected_len > 0`.
    let ok = host::unguarded(|| unsafe {
        (hooks.install_detour)(hooks.ctx, target, expected, expected_len, detour, out_original)
    });
    if ok && unsafe { *out_original } != 0 {
        unsafe {
            *out_handle = 0;
            *out_kind = DETOUR_KIND_LEGACY;
        }
        return 0;
    }
    unsafe {
        *out_original = 0;
    }
    -1
}

fn detour_remove_with(h: pengvin_mod::Host, target: usize, handle: u64, kind: i32) -> i32 {
    match kind {
        DETOUR_KIND_CHAIN => {
            if !has_detours_api(&h) {
                return -1;
            }
            let detours = h.raw().detours;
            // SAFETY: validated `has_detours_api`.
            let rc = host::unguarded(|| unsafe { (detours.remove)(detours.ctx, handle) });
            if rc == pengvin_mod::detours::HOOK_OK { 0 } else { rc as i32 }
        }
        DETOUR_KIND_LEGACY => {
            if target == 0 {
                return -1;
            }
            let hooks = h.raw().hooks;
            // SAFETY: removes this mod's legacy detour at `target`.
            let ok = host::unguarded(|| unsafe { (hooks.remove_detour)(hooks.ctx, target) });
            if ok { 0 } else { -1 }
        }
        _ => -1,
    }
}

/// Installs a Win64 detour at `target`, preferring ABI v1.6+ `DetoursApi::install` (LIFO chain)
/// and falling back to `HooksApi::install_detour` only on ABI v1.2-1.5 hosts.
/// Returns `0` on success, `1..=7` (`HOOK_*`) if ABI v1.6+ refused, or `-1` on missing host /
/// ABI v1.2-1.5 failure.
///
/// # Safety
/// `expected` (when `expected_len > 0`) must stay readable for this call; `out_original` must be
/// 8-byte aligned and remain valid while the detour is live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pv_detour_install(
    target: usize,
    expected: *const u8,
    expected_len: usize,
    detour: usize,
    out_original: *mut usize,
    out_handle: *mut u64,
    out_kind: *mut i32,
) -> i32 {
    guarded(-1, || {
        let Some(h) = host::host() else { return -1 };
        // SAFETY: forwarded from caller's promise.
        unsafe {
            detour_install_with(h, target, expected, expected_len, detour, out_original, out_handle, out_kind)
        }
    })
}

/// Removes a detour previously installed by `pv_detour_install`.
#[unsafe(no_mangle)]
pub extern "C" fn pv_detour_remove(target: usize, handle: u64, kind: i32) -> i32 {
    guarded(-1, || {
        let Some(h) = host::host() else { return -1 };
        detour_remove_with(h, target, handle, kind)
    })
}

fn near_alloc_via_import(
    h: pengvin_mod::Host,
    image: std::ops::Range<usize>,
    at: Option<usize>,
    len: usize,
) -> Option<usize> {
    let read = |a: usize, out: &mut [u8]| h.memory().read(a, out);
    let (alloc, two) = match near::find_import(&read, image.start, b"VirtualAlloc") {
        Some(f) => (f, false),
        None => (near::find_import(&read, image.start, b"VirtualAlloc2")?, true),
    };
    let try_hints = |hints: &mut dyn Iterator<Item = usize>| -> Option<usize> {
        for hint in hints {
            let (h_addr, l) = (hint as u64, len as u64);
            let got = if two {
                call_win64_with(
                    h,
                    alloc,
                    &[u64::MAX, h_addr, l, MEM_COMMIT_RESERVE, PAGE_READWRITE, 0, 0],
                )
            } else {
                call_win64_with(h, alloc, &[h_addr, l, MEM_COMMIT_RESERVE, PAGE_READWRITE])
            };
            match got {
                Some(p) if p == h_addr => return Some(hint),
                None => return None,
                _ => {}
            }
        }
        None
    };
    match at {
        Some(site) => try_hints(&mut near::hints(image, site, len, 4096)),
        None => try_hints(&mut near::hints_for_image(image, len, 4096)),
    }
}

/// Allocates `len` bytes (rounded up to whole pages) of zeroed RW memory within `rel32` reach
/// of `at` (or the entire title image when `at` is `None`). Returns `(addr, from_code_api)`.
/// Prefers ABI v1.6 `CodeApi::near_alloc` and falls back to the title's `VirtualAlloc` import
/// on older hosts.
fn near_alloc_rw_with(h: pengvin_mod::Host, at: Option<usize>, len: usize) -> Option<(usize, bool)> {
    let end = h.title_base().checked_add(h.title_image_size() as usize)?;
    let image = h.title_base()..end;
    if image.is_empty() || at.is_some_and(|a| !image.contains(&a)) {
        return None;
    }
    let len = len.checked_next_multiple_of(PAGE).filter(|&l| l > 0)?;
    if has_code_api(&h) {
        let code = h.raw().code;
        // SAFETY: validated `has_code_api`; `near_alloc` returns 0 or a committed RW block.
        let p = unsafe { (code.near_alloc)(code.ctx, len, PAGE_READWRITE as u32) };
        if p != 0 {
            let mut blocks = lock(&CODE_API_BLOCKS);
            if !blocks.contains(&p) {
                blocks.push(p);
            }
            return Some((p, true));
        }
    }
    near_alloc_via_import(h, image, at, len).map(|p| (p, false))
}

/// Seals `len` bytes at `addr` as read-execute. Host-owned (`near_alloc`) blocks always go
/// through `CodeApi::near_protect` without bypassing PengVIn's memory table via `mprotect`;
/// import-allocated blocks use `mprotect`.
fn near_seal_rx_with(h: pengvin_mod::Host, addr: usize, len: usize) -> bool {
    if addr == 0 || len == 0 {
        return false;
    }
    let from_code_api = lock(&CODE_API_BLOCKS).contains(&addr);
    if from_code_api {
        if !has_code_api(&h) {
            return false;
        }
        let code = h.raw().code;
        // SAFETY: validated `has_code_api`; `addr` was allocated by `code.near_alloc`.
        return unsafe { (code.near_protect)(code.ctx, addr, len, PAGE_EXECUTE_READ) };
    }
    // SAFETY: caller passes a page-aligned import-allocated near block of at least `len` bytes.
    unsafe { mprotect(addr as *mut c_void, len, PROT_READ_EXEC) == 0 }
}

/// Frees a failed near allocation if it came from ABI v1.6 `CodeApi::near_alloc`.
fn near_free_with(h: pengvin_mod::Host, addr: usize) -> bool {
    if addr == 0 {
        return false;
    }
    let removed = {
        let mut blocks = lock(&CODE_API_BLOCKS);
        if let Some(pos) = blocks.iter().position(|&b| b == addr) {
            blocks.swap_remove(pos);
            true
        } else {
            false
        }
    };
    if removed && has_code_api(&h) {
        let code = h.raw().code;
        // SAFETY: validated `has_code_api`; `addr` was allocated by `code.near_alloc` and unused.
        return unsafe { (code.near_free)(code.ctx, addr) };
    }
    false
}

fn near_code_with(h: pengvin_mod::Host, at: usize, code: &[u8]) -> Option<usize> {
    if code.is_empty() || code.len() > PAGE {
        return None;
    }
    // Two pages: the code, then the data page the old runtime's stubs write to.
    let (hint, _) = near_alloc_rw_with(h, Some(at), 2 * PAGE)?;
    // SAFETY: two fresh, committed, writable pages; seal the code page RX, leave data RW.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), hint as *mut u8, code.len());
    }
    if !near_seal_rx_with(h, hint, PAGE) {
        let _ = near_free_with(h, hint);
        return None;
    }
    Some(hint)
}

/// `code` in a read-execute page within `rel32` reach of `at` in the title image,
/// followed by a writable page. Null when there is no room.
#[unsafe(no_mangle)]
pub extern "C" fn pv_near_code(at: usize, bytes: *const u8, n: usize) -> *mut c_void {
    guarded(null_mut(), || {
        let Some(h) = host::host() else { return null_mut() };
        if bytes.is_null() || n == 0 {
            return null_mut();
        }
        // SAFETY: `n` bytes, the caller's promise.
        let code = unsafe { std::slice::from_raw_parts(bytes, n) };
        match near_code_with(h, at, code) {
            Some(p) => p as *mut c_void,
            None => {
                log("no memory near the title for a code stub");
                null_mut()
            }
        }
    })
}

/// Allocates `len` bytes (rounded up to whole pages) of zeroed read-write memory within `rel32`
/// reach of the entire title image. Null when no room is available.
#[unsafe(no_mangle)]
pub extern "C" fn pv_near_alloc(len: usize) -> *mut c_void {
    guarded(null_mut(), || {
        let Some(h) = host::host() else { return null_mut() };
        match near_alloc_rw_with(h, None, len) {
            Some((p, _)) => p as *mut c_void,
            None => null_mut(),
        }
    })
}

/// Seals `len` bytes at `addr` (allocated via `pv_near_alloc`) as read-execute. Nonzero on success.
#[unsafe(no_mangle)]
pub extern "C" fn pv_near_seal_rx(addr: *mut c_void, len: usize) -> i32 {
    guarded(0, || {
        let Some(h) = host::host() else { return 0 };
        i32::from(near_seal_rx_with(h, addr as usize, len))
    })
}

/// Frees an unused block returned by `pv_near_alloc` (e.g. when sealing failed).
#[unsafe(no_mangle)]
pub extern "C" fn pv_near_free(addr: *mut c_void) {
    guarded((), || {
        if let Some(h) = host::host() {
            let _ = near_free_with(h, addr as usize);
        }
    })
}

/// Nonzero when the host exposes ABI v1.6 `CodeApi::patch_paused`.
#[unsafe(no_mangle)]
pub extern "C" fn pv_has_patch_paused() -> i32 {
    guarded(0, || i32::from(host::host().is_some_and(|h| has_code_api(&h))))
}

#[repr(C)]
pub struct PvCodePatch {
    pub addr: usize,
    pub expected: *const u8,
    pub bytes: *const u8,
    pub len: u32,
}

unsafe fn patch_paused_with(
    h: pengvin_mod::Host,
    patches: *const PvCodePatch,
    count: usize,
    attempts: u32,
) -> i32 {
    if !has_code_api(&h) {
        return -1;
    }
    if count == 0 {
        return 0;
    }
    if patches.is_null() {
        return -3;
    }
    // SAFETY: the caller guarantees `count` initialized entries.
    let slice = unsafe { std::slice::from_raw_parts(patches, count) };
    let mut list = Vec::with_capacity(count);
    for p in slice {
        list.push(pengvin_mod::code::CodePatch {
            size: size_of::<pengvin_mod::code::CodePatch>() as u32,
            len: p.len,
            addr: p.addr,
            expected: p.expected,
            bytes: p.bytes,
            out_previous: null_mut(),
        });
    }
    let code = h.raw().code;
    // SAFETY: validated `has_code_api`; `list` and its inner buffers remain valid for the call.
    let rc = host::unguarded(|| unsafe {
        (code.patch_paused)(code.ctx, list.as_ptr(), list.len(), attempts)
    });
    match rc {
        pengvin_mod::code::CODE_OK => 0,
        pengvin_mod::code::CODE_BUSY => -2,
        pengvin_mod::code::CODE_MISMATCH => -4,
        _ => -3,
    }
}

/// Applies `count` patches atomically with title threads paused (ABI v1.6 `CodeApi::patch_paused`).
/// Returns `0` on success, `-1` if unsupported, `-2` if a title thread stayed inside a patch site,
/// `-4` if expected bytes differed, or `-3` on other refusal.
///
/// # Safety
/// `patches` points to `count` valid `PvCodePatch` entries whose `bytes` (and non-null `expected`)
/// buffers stay readable for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pv_patch_paused(
    patches: *const PvCodePatch,
    count: usize,
    attempts: u32,
) -> i32 {
    guarded(-3, || {
        let Some(h) = host::host() else { return -1 };
        // SAFETY: forwarded from caller's promise.
        unsafe { patch_paused_with(h, patches, count, attempts) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upper_case_is_written_with_its_terminator_or_not_at_all() {
        // (text, buffer size) -> (result, bytes written up to the terminator)
        let cases: [(&CStr, usize, i32, &[u8]); 3] = [
            (c"straße", 8, 7, b"STRASSE"),
            (c"straße", 7, 0, b""),
            (c"", 1, 0, b""),
        ];
        for (raw, cap, want, bytes) in cases {
            let mut out = vec![b'#' as c_char; cap];
            let n = pv_uppercase(c"de-DE".as_ptr(), raw.as_ptr(), out.as_mut_ptr(), cap);
            assert_eq!(n, want, "{raw:?} into {cap}");
            if n > 0 {
                // SAFETY: the function wrote a terminator.
                assert_eq!(unsafe { CStr::from_ptr(out.as_ptr()) }.to_bytes(), bytes);
            }
        }
    }

    #[test]
    fn a_persistent_pointer_is_kept_by_name() {
        let (a, b) = (0x1000 as *mut c_void, 0x2000 as *mut c_void);
        assert!(pv_persistent(c"test.unset".as_ptr(), null_mut()).is_null());
        assert_eq!(pv_persistent(c"test.one".as_ptr(), a), a);
        assert_eq!(pv_persistent(c"test.two".as_ptr(), b), b);
        assert_eq!(pv_persistent(c"test.one".as_ptr(), null_mut()), a, "read back by name");
        assert_eq!(pv_persistent(c"test.two".as_ptr(), null_mut()), b);
    }

    #[test]
    fn hook_keys_are_none_and_only_none_can_be_set() {
        let cases = [(0, 0, 1), (1, 0, 1), (0, 0x2D, 0), (2, 0, 0), (-1, 0, 0)];
        for (which, vk, want) in cases {
            assert_eq!(setHookKey(which, vk), want, "set {which} to {vk}");
        }
        assert_eq!([getHookKey(0), getHookKey(1), getHookKey(2)], [0, 0, -1]);
    }

    #[test]
    fn near_and_patch_helpers_fail_cleanly_without_host() {
        assert!(pv_near_alloc(0x2000).is_null());
        assert_eq!(pv_near_seal_rx(null_mut(), 0x1000), 0);
        assert_eq!(pv_has_patch_paused(), 0);
        // SAFETY: zero count, null pointer not dereferenced.
        assert_eq!(unsafe { pv_patch_paused(std::ptr::null(), 0, 1) }, -1);
    }

    mod mock_code {
        use super::*;
        use pengvin_mod::{
            ABI_VERSION, Host, HostApi,
            code::{
                CODE_BUSY, CODE_FAILED, CODE_INVALID, CODE_MISMATCH, CODE_OK, CodeApi, CodePatch,
            },
            hooks::MemoryApi,
        };
        use std::cell::Cell;

        struct MockState {
            alloc_result: Cell<usize>,
            protect_ok: Cell<bool>,
            protect_calls: Cell<usize>,
            free_calls: Cell<usize>,
            freed_addr: Cell<usize>,
            patch_rc: Cell<u32>,
            patch_calls: Cell<usize>,
            last_patch_count: Cell<usize>,
            last_patch_attempts: Cell<u32>,
        }

        impl MockState {
            fn new() -> Self {
                Self {
                    alloc_result: Cell::new(0),
                    protect_ok: Cell::new(true),
                    protect_calls: Cell::new(0),
                    free_calls: Cell::new(0),
                    freed_addr: Cell::new(0),
                    patch_rc: Cell::new(CODE_OK),
                    patch_calls: Cell::new(0),
                    last_patch_count: Cell::new(0),
                    last_patch_attempts: Cell::new(0),
                }
            }
        }

        const FAKE_BASE: usize = 0x1_4000_0000;
        const FAKE_SIZE: u32 = 0x10_0000;
        const FAKE_VA_IMPORT: usize = 0x7FFF_1234_0000;

        fn pe_with_virtual_alloc() -> Vec<u8> {
            let mut img = vec![0u8; 0x500];
            let put = |buf: &mut [u8], at: usize, bytes: &[u8]| {
                buf[at..at + bytes.len()].copy_from_slice(bytes);
            };
            put(&mut img, 0x3C, &0x80u32.to_le_bytes());
            put(&mut img, 0x80, b"PE\0\0");
            put(&mut img, 0x98, &0x20Bu16.to_le_bytes());
            put(&mut img, 0x98 + 0x78, &0x200u32.to_le_bytes());
            put(&mut img, 0x200, &0x300u32.to_le_bytes());
            put(&mut img, 0x200 + 12, &0x3E0u32.to_le_bytes());
            put(&mut img, 0x200 + 16, &0x340u32.to_le_bytes());
            put(&mut img, 0x300, &0x400u64.to_le_bytes());
            put(&mut img, 0x340, &(FAKE_VA_IMPORT as u64).to_le_bytes());
            put(&mut img, 0x3E0, b"KERNEL32.dll\0");
            put(&mut img, 0x402, b"VirtualAlloc\0");
            img
        }

        unsafe extern "C" fn mock_mem_read(addr: usize, out: *mut u8, len: usize) -> bool {
            let img = pe_with_virtual_alloc();
            let Some(off) = addr.checked_sub(FAKE_BASE).filter(|o| o + len <= img.len()) else {
                return false;
            };
            // SAFETY: caller provides `len` writable bytes at `out`.
            unsafe { std::ptr::copy_nonoverlapping(img.as_ptr().add(off), out, len) };
            true
        }

        unsafe extern "C" fn mock_mem_write(_: usize, _: *const u8, _: usize) -> bool {
            false
        }
        extern "C" fn mock_mem_readable(_: usize, _: usize) -> bool {
            false
        }
        unsafe extern "C" fn mock_mem_find(_: usize, _: usize, _: pengvin_mod::Utf8) -> usize {
            0
        }
        unsafe extern "C" fn mock_call_win64(
            func: usize,
            args: *const u64,
            arg_count: usize,
            out_rax: *mut u64,
            out_signal: *mut u32,
        ) -> bool {
            if func != FAKE_VA_IMPORT || args.is_null() || arg_count < 4 {
                return false;
            }
            // SAFETY: caller guarantees `arg_count` args and non-null outputs.
            let hint = unsafe { *args };
            unsafe {
                if !out_rax.is_null() {
                    *out_rax = hint;
                }
                if !out_signal.is_null() {
                    *out_signal = 0;
                }
            }
            true
        }
        extern "C" fn mock_tls() -> usize {
            0
        }
        extern "C" fn mock_tid() -> u32 {
            1
        }

        unsafe extern "C" fn mock_near_alloc(ctx: usize, _len: usize, _access: u32) -> usize {
            // SAFETY: `ctx` is a valid `&MockState` for the duration of the test.
            let st = unsafe { &*(ctx as *const MockState) };
            st.alloc_result.get()
        }

        unsafe extern "C" fn mock_near_protect(
            ctx: usize,
            _addr: usize,
            _len: usize,
            _access: u32,
        ) -> bool {
            // SAFETY: `ctx` is a valid `&MockState` for the duration of the test.
            let st = unsafe { &*(ctx as *const MockState) };
            st.protect_calls.set(st.protect_calls.get() + 1);
            st.protect_ok.get()
        }

        unsafe extern "C" fn mock_near_free(ctx: usize, addr: usize) -> bool {
            // SAFETY: `ctx` is a valid `&MockState` for the duration of the test.
            let st = unsafe { &*(ctx as *const MockState) };
            st.free_calls.set(st.free_calls.get() + 1);
            st.freed_addr.set(addr);
            true
        }

        unsafe extern "C" fn mock_patch_paused(
            ctx: usize,
            _patches: *const CodePatch,
            count: usize,
            attempts: u32,
        ) -> u32 {
            // SAFETY: `ctx` is a valid `&MockState` for the duration of the test.
            let st = unsafe { &*(ctx as *const MockState) };
            st.patch_calls.set(st.patch_calls.get() + 1);
            st.last_patch_count.set(count);
            st.last_patch_attempts.set(attempts);
            st.patch_rc.get()
        }

        unsafe extern "C" fn mock_add_fn(
            _: usize,
            _: *const c_void,
            _: u32,
            _: u64,
        ) -> bool {
            false
        }
        unsafe extern "C" fn mock_del_fn(_: usize, _: *const c_void) -> bool {
            false
        }

        fn make_host(size: u32, ctx: usize) -> Box<HostApi> {
            let mut raw = Box::<HostApi>::new_zeroed();
            let p = raw.as_mut_ptr();
            // SAFETY: zero-initialized `HostApi` with valid header, memory, and code tables.
            unsafe {
                (&raw mut (*p).abi_version).write(ABI_VERSION);
                (&raw mut (*p).size).write(size);
                (&raw mut (*p).title_base).write(FAKE_BASE);
                (&raw mut (*p).title_image_size).write(FAKE_SIZE);
                (&raw mut (*p).memory).write(MemoryApi {
                    read: mock_mem_read,
                    write: mock_mem_write,
                    is_readable: mock_mem_readable,
                    find_pattern: mock_mem_find,
                    call_win64: mock_call_win64,
                    title_tls_block: mock_tls,
                    win32_tid: mock_tid,
                });
                (&raw mut (*p).code).write(CodeApi {
                    ctx,
                    near_alloc: mock_near_alloc,
                    near_protect: mock_near_protect,
                    near_free: mock_near_free,
                    patch_paused: mock_patch_paused,
                    add_function_table: mock_add_fn,
                    delete_function_table: mock_del_fn,
                });
                raw.assume_init()
            }
        }

        #[test]
        fn has_code_api_checks_table_size_and_ctx() {
            let st = MockState::new();
            let ctx = (&raw const st) as usize;
            let full = make_host(size_of::<HostApi>() as u32, ctx);
            let h_full = unsafe { Host::from_raw(&*full) }.unwrap();
            assert!(has_code_api(&h_full));

            let zero_ctx = make_host(size_of::<HostApi>() as u32, 0);
            let h_zero = unsafe { Host::from_raw(&*zero_ctx) }.unwrap();
            assert!(!has_code_api(&h_zero));

            let v1_4_size = std::mem::offset_of!(HostApi, register_command) as u32;
            let short = make_host(v1_4_size, ctx);
            let h_short = unsafe { Host::from_raw(&*short) }.unwrap();
            assert!(!has_code_api(&h_short));
        }

        #[test]
        fn near_alloc_uses_code_api_falls_back_to_import_and_checks_bounds() {
            let st = MockState::new();
            let ctx = (&raw const st) as usize;
            let raw = make_host(size_of::<HostApi>() as u32, ctx);
            let h = unsafe { Host::from_raw(&*raw) }.unwrap();

            // Out-of-image `at` is rejected even on ABI v1.6+.
            st.alloc_result.set(0x1_3FFE_0000);
            assert_eq!(near_alloc_rw_with(h, Some(FAKE_BASE - 1), 2 * PAGE), None);
            assert_eq!(
                near_alloc_rw_with(h, Some(FAKE_BASE + FAKE_SIZE as usize), 2 * PAGE),
                None
            );

            // CodeApi::near_alloc succeeds and records block ownership.
            assert_eq!(near_alloc_rw_with(h, None, 2 * PAGE), Some((0x1_3FFE_0000, true)));
            // Sealing succeeds via CodeApi::near_protect.
            st.protect_ok.set(true);
            assert!(near_seal_rx_with(h, 0x1_3FFE_0000, PAGE));
            assert_eq!(st.protect_calls.get(), 1);

            // If CodeApi::near_protect refuses a host-owned block, we do NOT fall back to mprotect.
            st.protect_ok.set(false);
            assert!(!near_seal_rx_with(h, 0x1_3FFE_0000, PAGE));
            assert_eq!(st.protect_calls.get(), 2);

            // Cleanup frees the tracked block via CodeApi::near_free.
            assert!(near_free_with(h, 0x1_3FFE_0000));
            assert_eq!(st.free_calls.get(), 1);
            assert_eq!(st.freed_addr.get(), 0x1_3FFE_0000);

            // When CodeApi::near_alloc returns 0, fall back to the title's VirtualAlloc import.
            st.alloc_result.set(0);
            let fallback = near_alloc_rw_with(h, None, 2 * PAGE);
            assert_eq!(fallback, Some((FAKE_BASE - near::GRANULE, false)));
        }

        #[test]
        fn near_code_frees_block_when_sealing_is_refused() {
            let st = MockState::new();
            let mut backing = vec![0u8; 2 * PAGE];
            let addr = backing.as_mut_ptr() as usize;
            st.alloc_result.set(addr);
            st.protect_ok.set(false);
            let ctx = (&raw const st) as usize;
            let raw = make_host(size_of::<HostApi>() as u32, ctx);
            let h = unsafe { Host::from_raw(&*raw) }.unwrap();

            assert_eq!(near_code_with(h, FAKE_BASE + 0x100, &[0x90, 0xC3]), None);
            assert_eq!(st.protect_calls.get(), 1);
            assert_eq!(st.free_calls.get(), 1);
            assert_eq!(st.freed_addr.get(), addr);
        }

        #[test]
        fn patch_paused_maps_every_code_status_and_handles_missing_api() {
            let st = MockState::new();
            let ctx = (&raw const st) as usize;
            let raw = make_host(size_of::<HostApi>() as u32, ctx);
            let h = unsafe { Host::from_raw(&*raw) }.unwrap();

            let expected = [0x90u8; 5];
            let bytes = [0xE9u8; 5];
            let patch = PvCodePatch {
                addr: FAKE_BASE + 0x1000,
                expected: expected.as_ptr(),
                bytes: bytes.as_ptr(),
                len: 5,
            };

            for (code_rc, want) in [
                (CODE_OK, 0),
                (CODE_BUSY, -2),
                (CODE_MISMATCH, -4),
                (CODE_INVALID, -3),
                (CODE_FAILED, -3),
            ] {
                st.patch_rc.set(code_rc);
                // SAFETY: `patch` points to valid 5-byte arrays.
                let got = unsafe { patch_paused_with(h, &patch, 1, 5) };
                assert_eq!(got, want, "CODE rc {code_rc}");
                assert_eq!(st.last_patch_count.get(), 1);
                assert_eq!(st.last_patch_attempts.get(), 5);
            }
            assert_eq!(st.patch_calls.get(), 5);

            // Missing CodeApi (ctx == 0 or short host table) returns -1 without calling patch_paused.
            let zero_ctx = make_host(size_of::<HostApi>() as u32, 0);
            let h_zero = unsafe { Host::from_raw(&*zero_ctx) }.unwrap();
            assert_eq!(unsafe { patch_paused_with(h_zero, &patch, 1, 5) }, -1);

            let v1_4_size = std::mem::offset_of!(HostApi, register_command) as u32;
            let short = make_host(v1_4_size, ctx);
            let h_short = unsafe { Host::from_raw(&*short) }.unwrap();
            assert_eq!(unsafe { patch_paused_with(h_short, &patch, 1, 5) }, -1);
            assert_eq!(st.patch_calls.get(), 5);
        }

        #[test]
        fn detour_install_chains_on_1_6_never_falls_back_on_refusal_and_falls_back_on_1_5() {
            use pengvin_mod::detours::{DetourDesc, DetoursApi, HOOK_BYTES_DIFFER, HOOK_OK};
            use pengvin_mod::hooks::HooksApi;

            struct DetourState {
                chain_rc: Cell<u32>,
                chain_installs: Cell<usize>,
                chain_removes: Cell<usize>,
                last_desc_size: Cell<u32>,
                last_desc_flags: Cell<u32>,
                last_handle: Cell<u64>,
                legacy_installs: Cell<usize>,
                legacy_removes: Cell<usize>,
                legacy_ok: Cell<bool>,
            }
            impl DetourState {
                fn new() -> Self {
                    Self {
                        chain_rc: Cell::new(HOOK_OK),
                        chain_installs: Cell::new(0),
                        chain_removes: Cell::new(0),
                        last_desc_size: Cell::new(0),
                        last_desc_flags: Cell::new(99),
                        last_handle: Cell::new(0),
                        legacy_installs: Cell::new(0),
                        legacy_removes: Cell::new(0),
                        legacy_ok: Cell::new(true),
                    }
                }
            }
            unsafe extern "C" fn d_install(ctx: usize, desc: *const DetourDesc, out_handle: *mut u64) -> u32 {
                let st = unsafe { &*(ctx as *const DetourState) };
                st.chain_installs.set(st.chain_installs.get() + 1);
                let d = unsafe { *desc };
                st.last_desc_size.set(d.size);
                st.last_desc_flags.set(d.flags);
                let rc = st.chain_rc.get();
                if rc == HOOK_OK {
                    unsafe {
                        *d.out_original = 0x1_5000_0000;
                        *out_handle = 0x42;
                    }
                }
                rc
            }
            unsafe extern "C" fn d_remove(ctx: usize, handle: u64) -> u32 {
                let st = unsafe { &*(ctx as *const DetourState) };
                st.chain_removes.set(st.chain_removes.get() + 1);
                st.last_handle.set(handle);
                HOOK_OK
            }
            unsafe extern "C" fn d_set_enabled(_: usize, _: u64, _: bool) -> u32 { HOOK_OK }
            unsafe extern "C" fn d_set_target_enabled(_: usize, _: usize, _: bool) -> u32 { HOOK_OK }

            unsafe extern "C" fn l_install(
                ctx: usize,
                _: usize,
                _: *const u8,
                _: usize,
                _: usize,
                out_tramp: *mut usize,
            ) -> bool {
                let st = unsafe { &*(ctx as *const DetourState) };
                st.legacy_installs.set(st.legacy_installs.get() + 1);
                if st.legacy_ok.get() {
                    unsafe { *out_tramp = 0x1_6000_0000 };
                    true
                } else {
                    false
                }
            }
            unsafe extern "C" fn l_remove(ctx: usize, _: usize) -> bool {
                let st = unsafe { &*(ctx as *const DetourState) };
                st.legacy_removes.set(st.legacy_removes.get() + 1);
                true
            }
            unsafe extern "C" fn noop_patch(_: usize, _: usize, _: *const u8, _: *const u8, _: usize) -> bool { false }
            unsafe extern "C" fn noop_entry(
                _: usize, _: usize, _: *const u8, _: usize,
                _: Option<pengvin_mod::hooks::HookCallback>,
                _: Option<pengvin_mod::hooks::HookCallback>,
                _: usize, _: *const u64,
            ) -> bool { false }
            unsafe extern "C" fn noop_call(
                _: usize, _: usize, _: usize,
                _: Option<pengvin_mod::hooks::HookCallback>,
                _: Option<pengvin_mod::hooks::HookCallback>,
                _: usize, _: *const u64, _: bool,
            ) -> bool { false }
            extern "C" fn noop_tramp(_: usize) -> usize { 0 }
            unsafe extern "C" fn noop_stub(_: *const u8, _: usize) -> usize { 0 }

            let dst = DetourState::new();
            let ctx = (&raw const dst) as usize;
            let make = |size: u32, dctx: usize| {
                let mut raw = make_host(size, 0);
                raw.hooks = HooksApi {
                    ctx,
                    stage_patch: noop_patch,
                    stage_entry: noop_entry,
                    stage_call: noop_call,
                    install_detour: l_install,
                    remove_detour: l_remove,
                    trampoline_for: noop_tramp,
                    alloc_near_stub: noop_stub,
                };
                raw.detours = DetoursApi {
                    ctx: dctx,
                    install: d_install,
                    remove: d_remove,
                    set_enabled: d_set_enabled,
                    set_target_enabled: d_set_target_enabled,
                };
                raw
            };

            let exp = [0x41u8, 0x57, 0x41, 0x56, 0x41];
            let mut orig = 0usize;
            let mut handle = 0u64;
            let mut kind = 0i32;

            // 1. ABI 1.6+ success path
            let raw_full = make(size_of::<HostApi>() as u32, ctx);
            let h_full = unsafe { Host::from_raw(&*raw_full) }.unwrap();
            let rc = unsafe {
                detour_install_with(h_full, FAKE_BASE + 0x100, exp.as_ptr(), exp.len(), 0x2000, &mut orig, &mut handle, &mut kind)
            };
            assert_eq!(rc, 0);
            assert_eq!(orig, 0x1_5000_0000);
            assert_eq!(handle, 0x42);
            assert_eq!(kind, DETOUR_KIND_CHAIN);
            assert_eq!(dst.last_desc_size.get(), DetourDesc::SIZE_V1_6);
            assert_eq!(dst.last_desc_flags.get(), 0);
            assert_eq!(dst.legacy_installs.get(), 0);
            assert_eq!(detour_remove_with(h_full, FAKE_BASE + 0x100, handle, kind), 0);
            assert_eq!(dst.chain_removes.get(), 1);
            assert_eq!(dst.last_handle.get(), 0x42);

            // 2. ABI 1.6+ refusal MUST NOT fall back to HooksApi::install_detour
            dst.chain_rc.set(HOOK_BYTES_DIFFER);
            let rc = unsafe {
                detour_install_with(h_full, FAKE_BASE + 0x100, exp.as_ptr(), exp.len(), 0x2000, &mut orig, &mut handle, &mut kind)
            };
            assert_eq!(rc, HOOK_BYTES_DIFFER as i32);
            assert_eq!(kind, DETOUR_KIND_NONE);
            assert_eq!(dst.legacy_installs.get(), 0);

            // 3. ABI 1.2-1.5 host (short table, no detours) falls back to HooksApi::install_detour
            let v1_4_size = std::mem::offset_of!(HostApi, register_command) as u32;
            let raw_old = make(v1_4_size, ctx);
            let h_old = unsafe { Host::from_raw(&*raw_old) }.unwrap();
            let rc = unsafe {
                detour_install_with(h_old, FAKE_BASE + 0x100, exp.as_ptr(), exp.len(), 0x2000, &mut orig, &mut handle, &mut kind)
            };
            assert_eq!(rc, 0);
            assert_eq!(orig, 0x1_6000_0000);
            assert_eq!(handle, 0);
            assert_eq!(kind, DETOUR_KIND_LEGACY);
            assert_eq!(dst.legacy_installs.get(), 1);
            assert_eq!(detour_remove_with(h_old, FAKE_BASE + 0x100, handle, kind), 0);
            assert_eq!(dst.legacy_removes.get(), 1);

            // 4. ABI 1.6+ host with detours.ctx == 0 falls back cleanly
            let raw_noctx = make(size_of::<HostApi>() as u32, 0);
            let h_noctx = unsafe { Host::from_raw(&*raw_noctx) }.unwrap();
            let rc = unsafe {
                detour_install_with(h_noctx, FAKE_BASE + 0x100, exp.as_ptr(), exp.len(), 0x2000, &mut orig, &mut handle, &mut kind)
            };
            assert_eq!(rc, 0);
            assert_eq!(kind, DETOUR_KIND_LEGACY);
            assert_eq!(dst.legacy_installs.get(), 2);
        }

        #[test]
        fn find_pattern_reports_real_match_count_via_natives_ext() {
            use pengvin_mod::ext::NativesExtApi;

            unsafe extern "C" fn mock_count(_: usize) -> usize { 0 }
            unsafe extern "C" fn mock_name(_: usize, _: u64, _: *mut u8, _: usize) -> usize { 0 }
            unsafe extern "C" fn mock_find_all(
                ctx: usize,
                _start: usize,
                _len: usize,
                _pat: pengvin_mod::Utf8,
                out: *mut usize,
                cap: usize,
            ) -> usize {
                let total = ctx;
                if cap > 0 && total > 0 {
                    unsafe { *out = FAKE_BASE + 0x1234 };
                }
                total
            }

            let mut raw = make_host(size_of::<HostApi>() as u32, 0);
            raw.natives_ext = NativesExtApi {
                ctx: 3,
                count: mock_count,
                name_of: mock_name,
                find_pattern_all: mock_find_all,
            };
            let h = unsafe { Host::from_raw(&*raw) }.unwrap();
            assert_eq!(find_pattern_with(h, "48 8B 05", true), (FAKE_BASE + 0x1234, 3));
            assert_eq!(find_pattern_with(h, "48 8B 05", false), (0, 0));

            // ctx == 0 falls back to memory.find_pattern (which returns 0 in mock).
            raw.natives_ext.ctx = 0;
            let h_fb = unsafe { Host::from_raw(&*raw) }.unwrap();
            assert_eq!(find_pattern_with(h_fb, "48 8B 05", true), (0, 0));
        }
    }
}
