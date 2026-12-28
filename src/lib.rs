//! Hulk Mode: Riptide's Hulk (MIT, Dev-gu) as a PengVIn mod of its own.
//!
//! `riptide/` has his moves and the pose engine, `upstream/` the few files of Kerosene (MIT, ACDevkit) they stand on,
//! `mod/` what joins them, and `compat/` and the Rust here are the host layer of PengVIn's Kerosene port.
pub mod api;
pub mod audio;
pub mod draw;
pub mod fibers;
pub mod host;
pub mod keyboard;
pub mod mouse;
pub mod native;
pub mod near;
pub mod pad;
pub mod shipped;
pub mod sound;
pub mod text;
pub mod turn;
pub mod wide;

// The C++ half calls these by name, so they carry `no_mangle`, and a cdylib would export
// them all. Hidden, they still bind inside the library and leave `pengvin_mod_entry` the only
// export (tests/load.rs checks it).
std::arch::global_asm!(
    ".hidden blockGameInput, createTexture, releaseTexture, drawImage, drawRect, drawText, gameInView",
    ".hidden getGameBase, getGameVersion, getHookKey, getHookVersion, getPadState",
    ".hidden keyboardHandlerRegister, keyboardHandlerUnregister, logLine",
    ".hidden nativeCall, nativeExists, nativeInit, nativePush64",
    ".hidden pv_audio_move, pv_audio_play, pv_audio_play_at, pv_audio_playing, pv_audio_shutdown, pv_audio_stop, pv_audio_volume",
    ".hidden pv_capture_key, pv_capture_mode, pv_capture_mouse, pv_capture_status",
    ".hidden pv_check_update, pv_detour_install, pv_detour_remove, pv_enumerate, pv_find_pattern, pv_guard_pad, pv_has_patch_paused, pv_mouse_down, pv_near_alloc",
    ".hidden pv_near_code, pv_near_free, pv_near_seal_rx, pv_pad_family, pv_patch_paused",
    ".hidden pv_persistent, pv_query_region, pv_script_program, pv_startup, pv_take_wheel, pv_tls_block",
    ".hidden pv_uppercase, scriptRegister, scriptUnregister, setHookKey, showNotification",
    ".hidden vhshim_attach, vhshim_data_dir, vhshim_image, vhshim_in_script, vhshim_in_view",
    ".hidden vhshim_stopping, vhshim_title_dir, vhshim_utf8_to_wide, vhshim_wait, vhshim_wide_to_utf8",
    ".hidden vhshim_window_size, hulk_sound, hulk_key_down, hulk_turn_asked, hulk_turn_key",
);

// The C++ is linked into the cdylib only, not into this crate's unit tests.
#[cfg(not(test))]
mod entry {
    use pengvin_mod::{EntryFn, HostApi, ModCallbacks};

    unsafe extern "C" {
        /// `port/kerosene.cpp`: installs the fault guard and attaches the shim. False: refused.
        fn hulk_start(host: *const HostApi, callbacks: *mut ModCallbacks) -> bool;
    }

    const _: EntryFn = pengvin_mod_entry;

    /// # Safety
    /// PengVIn's call: host and callbacks tables valid for the ABI v1 entry call.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn pengvin_mod_entry(
        host: *const HostApi,
        callbacks: *mut ModCallbacks,
    ) -> bool {
        // SAFETY: forwarded directly from the host's ABI v1 entry call.
        let ok = unsafe { hulk_start(host, callbacks) };
        if ok && let Some(h) = crate::host::host() {
            crate::turn::register(&h);
        }
        ok
    }
}
