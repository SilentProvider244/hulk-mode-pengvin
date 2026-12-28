//! The key that turns you into the Hulk and back: a PengVIn hotkey, so it can be changed in
//! PengVIn's settings and no other mod's key is taken from it.
use crate::host::{self, guarded};
use pengvin_mod::{
    Host,
    actions::{ActionId, KeyChord},
    input::{MOD_CTRL, MOD_SHIFT, VK_G},
};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};

static ID: AtomicU32 = AtomicU32::new(0);
static ASKED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn pressed(_user: usize, _id: ActionId) {
    ASKED.store(true, Release);
}

/// During `pengvin_mod_entry` only: PengVIn takes no hotkeys later.
pub fn register(host: &Host) {
    let id = host
        .actions()
        .action("hulk", "Turn into the Hulk and back")
        .description("On foot. On a pad, L3 + D-pad right does the same.")
        .default_key(KeyChord::new(VK_G, MOD_CTRL | MOD_SHIFT))
        .on_trigger(pressed, 0);
    match id {
        Some(id) => ID.store(id, Release),
        None => host::log("PengVIn did not take the hotkey: only L3 + D-pad right turns you into the Hulk"),
    }
}

/// Whether the hotkey was pressed since the last look.
#[unsafe(no_mangle)]
pub extern "C" fn hulk_turn_asked() -> bool {
    ASKED.swap(false, AcqRel)
}

/// The hotkey as PengVIn writes it, nul-terminated. Its length, 0 without a key.
///
/// # Safety
/// `out` has `cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hulk_turn_key(out: *mut u8, cap: i32) -> i32 {
    let cap = usize::try_from(cap).unwrap_or(0);
    if out.is_null() || cap == 0 {
        return 0;
    }
    let name = guarded(String::new(), || {
        let id = ID.load(Acquire);
        let Some(h) = host::host().filter(|_| id != 0) else { return String::new() };
        let ext = h.actions_ext();
        match ext.get_binding(id) {
            Some((key, _)) if key.is_bound() => ext.format_binding(id).unwrap_or_default(),
            _ => String::new(),
        }
    });
    let name = if name.len() < cap { name } else { String::new() };
    // SAFETY: the caller's promise; `name` and its nul fit.
    unsafe {
        out.copy_from_nonoverlapping(name.as_ptr(), name.len());
        out.add(name.len()).write(0);
    }
    name.len() as i32
}
