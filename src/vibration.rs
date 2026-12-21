//! The game's Vibration & Haptics Strength (`game_vibration`).
//!
//! The title scales its own effects by the setting, but at 0 it still mixes the `PadHaptics` sounds, and still hands
//! a layer motor levels and trigger effects (VODKA and larp-more-better then mute those themselves). So at 0 the
//! game's haptics are not played here, and neither are the layer's motors in them. The pad's speaker goes on: it is
//! no vibration.
//!
//! The setting is a u32, 0 to 10, at +0x230 of the settings block that `frame_settings_mgr_apply(manager, block,
//! flag)` (title +0x1d70c40) makes current. That function is the only writer of the current block: the boot preset
//! and every change in the menus go through it, so seeing its calls is knowing the setting. (Both from VODKA's
//! `larp-hle/src/settings.rs` and `larp-game/src/hooks.rs`, which read it the same way: "confirmed at all 11
//! positions in 1.0.2.1".)
//!
//! The layers that offer their own graphics settings detour that function themselves, and a second detour of ours on
//! the same bytes would race theirs: whichever came second would find other code there and give up, the layer on
//! its settings. So nothing is written over the function's code. The jump the layer put at its entry is made to go
//! through [`applied`] instead, which reads the setting and goes on to where the jump went. The layer may place its
//! jump after this mod is loaded (VODKA loads mods before it maps the game), so the entry is looked at until the
//! game runs. A layer that leaves the function alone gets nothing placed, and the log says so: there `haptics=0`
//! in the ini is the way to turn the haptics off.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::hook;

// --- pure: begin ---
/// The first bytes of `frame_settings_mgr_apply` as the game has them: push r15, r14, r13, r12, rsi, rdi, rbp, rbx.
pub const ENTRY: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];
/// Where the setting is in a settings block, and the most it can be.
pub const STRENGTH_AT: usize = 0x230;
pub const STRENGTH_MAX: u32 = 10;

/// What stands at the function's entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// The game's own code: no layer has hooked it (yet).
    Stock,
    /// A layer's `jmp rel32`, to this address (VODKA's and larp-more-better's detours: a relay of theirs).
    Near(usize),
    /// A layer's `jmp [rip+0]`, to this address.
    Far(usize),
    /// Something else.
    Other,
}

/// Reads the 14 bytes found at `at`.
pub fn entry(at: usize, bytes: &[u8; 14]) -> Entry {
    if bytes[..ENTRY.len()] == ENTRY {
        Entry::Stock
    } else if bytes[0] == 0xE9 {
        let rel = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        Entry::Near((at + 5).wrapping_add_signed(rel as isize))
    } else if bytes[..6] == [0xFF, 0x25, 0, 0, 0, 0] {
        let mut to = [0u8; 8];
        to.copy_from_slice(&bytes[6..]);
        Entry::Far(u64::from_le_bytes(to) as usize)
    } else {
        Entry::Other
    }
}

/// Whether a block's setting mutes the haptics; `None` for a value the setting cannot have (not ours to go by).
pub fn mutes(strength: u32) -> Option<bool> {
    (strength <= STRENGTH_MAX).then_some(strength == 0)
}
// --- pure: end ---

/// `frame_settings_mgr_apply`.
const APPLY: usize = 0x1d7_0c40;

/// Where the layer's jump went.
static NEXT: AtomicUsize = AtomicUsize::new(0);
static MUTED: AtomicBool = AtomicBool::new(false);
/// The setting last seen, plus one (0: none yet).
static SEEN: AtomicU32 = AtomicU32::new(0);

/// Whether the game's setting is 0: its haptics, and the layer's motors in them, are not to be played.
pub fn muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}

/// A settings block's value.
fn note(strength: u32) {
    let Some(mute) = mutes(strength) else { return };
    if SEEN.swap(strength + 1, Ordering::AcqRel) != strength + 1 {
        MUTED.store(mute, Ordering::Release);
        if mute {
            crate::haptics::clear();
        }
        crate::log!(
            "game's Vibration & Haptics Strength: {strength}{}",
            if mute { " (haptics and the motors in them are silent)" } else { "" }
        );
    }
}

/// In the way of the layer's hook of `frame_settings_mgr_apply(manager, block, flag)`.
extern "system" fn applied(manager: usize, block: usize, flag: u32) -> u64 {
    if block != 0 {
        // SAFETY: the title's settings block (0x6F8 bytes), which it is about to read whole on this thread.
        note(unsafe { std::ptr::read_unaligned((block + STRENGTH_AT) as *const u32) });
    }
    // SAFETY: where the layer's jump went, which takes the function's own arguments.
    let next: extern "system" fn(usize, usize, u32) -> u64 = unsafe { std::mem::transmute(NEXT.load(Ordering::Acquire)) };
    next(manager, block, flag)
}

/// The 14 bytes at `at`, once two looks a moment apart agree (a layer may be writing its jump right now).
fn settled(at: usize) -> [u8; 14] {
    // SAFETY: inside the mapped image.
    let look = || unsafe { std::ptr::read_unaligned(at as *const [u8; 14]) };
    let mut bytes = look();
    loop {
        std::thread::sleep(Duration::from_millis(1));
        let again = look();
        if again == bytes {
            return bytes;
        }
        bytes = again;
    }
}

/// Sends a layer's jump at `at` through [`applied`]. `Ok(false)`: no layer's jump is there (yet).
fn place(at: usize) -> hook::Result<bool> {
    let bytes = settled(at);
    let through = applied as extern "system" fn(usize, usize, u32) -> u64 as usize;
    match entry(at, &bytes) {
        Entry::Stock => Ok(false),
        Entry::Near(to) => {
            // Before the jump can reach us.
            NEXT.store(to, Ordering::Release);
            hook::near_jump(at, &[bytes[0], bytes[1], bytes[2], bytes[3], bytes[4]], through).map(|()| true)
        }
        Entry::Far(to) => {
            NEXT.store(to, Ordering::Release);
            hook::patch(at + 6, &bytes[6..], &(through as u64).to_le_bytes()).map(|()| true)
        }
        Entry::Other => Err(format!("{at:#x} is not the expected code")),
    }
}

const READ: &str = "game's vibration setting: read on its way through the layer's hook of the game's settings";

/// Has the game's setting read, now or as soon as the layer has hooked the game's settings.
pub fn install(base: usize) {
    let at = base + APPLY;
    match place(at) {
        Ok(true) => crate::log!("{READ}"),
        Ok(false) => {
            std::thread::spawn(move || wait(at));
        }
        Err(e) => crate::log!("game's vibration setting: not read: {e}"),
    }
}

/// Looks at the entry until a layer's jump is there. Layers place theirs before the game runs, so once its mixer
/// does, none will come.
fn wait(at: usize) {
    let since = Instant::now();
    let mut refused = 0;
    loop {
        match place(at) {
            Ok(true) => return crate::log!("{READ}"),
            Ok(false) => {}
            // The bytes changed between the look and the write: once more, a few times.
            Err(_) if refused < 20 => refused += 1,
            Err(e) => return crate::log!("game's vibration setting: not read: {e}"),
        }
        if crate::haptics::mixing() || since.elapsed() > Duration::from_secs(600) {
            return crate::log!(
                "game's vibration setting: not read: this layer leaves the game's settings function alone, so there is \
                 no hook of its to go through; haptics=0 in the ini turns the haptics off"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- pure tests: begin ---
    #[test]
    fn the_entry_is_the_games_code_a_layers_jump_or_neither() {
        let at = 0x7ff6_41d7_0c40usize;
        let mut stock = [0x48u8; 14];
        stock[..12].copy_from_slice(&ENTRY);
        assert_eq!(entry(at, &stock), Entry::Stock);
        // VODKA's detour: `jmp rel32` to a relay within reach, then traps over the rest of the displaced bytes.
        let mut near = [0xCCu8; 14];
        near[0] = 0xE9;
        near[1..5].copy_from_slice(&0x1234_5678i32.to_le_bytes());
        assert_eq!(entry(at, &near), Entry::Near(at + 5 + 0x1234_5678));
        near[1..5].copy_from_slice(&(-0x40i32).to_le_bytes());
        assert_eq!(entry(at, &near), Entry::Near(at + 5 - 0x40));
        // An absolute jump, as this mod's own hooks are.
        let mut far = [0u8; 14];
        far[..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
        far[6..].copy_from_slice(&0x0000_7ffa_1122_3344u64.to_le_bytes());
        assert_eq!(entry(at, &far), Entry::Far(0x7ffa_1122_3344));
        // `jmp [rip+8]` is not that form, and neither is other code.
        far[2] = 8;
        assert_eq!(entry(at, &far), Entry::Other);
        assert_eq!(entry(at, &[0x90; 14]), Entry::Other);
    }

    #[test]
    fn only_zero_mutes_and_what_is_no_setting_is_not_gone_by() {
        assert_eq!(mutes(0), Some(true));
        assert_eq!(mutes(1), Some(false));
        assert_eq!(mutes(10), Some(false));
        assert_eq!(mutes(11), None);
        assert_eq!(mutes(u32::MAX), None);
    }
    // --- pure tests: end ---

    /// A layer's handler: what it was called with.
    static CALLED: AtomicUsize = AtomicUsize::new(0);
    extern "system" fn layers_hook(manager: usize, block: usize, flag: u32) -> u64 {
        CALLED.store(manager + block + flag as usize, Ordering::Release);
        77
    }

    #[test]
    fn a_layers_jump_goes_through_us_and_on_to_the_layer() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        // SAFETY: a page of ours standing in for the function's entry.
        let page = unsafe { VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        // The game's own code: nothing placed.
        unsafe { std::ptr::copy_nonoverlapping(ENTRY.as_ptr(), page as *mut u8, ENTRY.len()) };
        assert_eq!(place(page), Ok(false));
        assert_eq!(unsafe { *(page as *const [u8; 12]) }, ENTRY);
        // A layer's absolute jump to its handler.
        let layer = layers_hook as extern "system" fn(usize, usize, u32) -> u64 as usize;
        unsafe { std::ptr::copy_nonoverlapping(hook::jump(layer).as_ptr(), page as *mut u8, 14) };
        assert_eq!(place(page), Ok(true));
        // A settings block with the setting at 0, then at 7.
        let mut block = vec![0u8; 0x6F8];
        let entry: extern "system" fn(usize, usize, u32) -> u64 = unsafe { std::mem::transmute(page) };
        assert_eq!(entry(1000, block.as_ptr() as usize, 3), 77);
        assert_eq!(CALLED.load(Ordering::Acquire), 1000 + block.as_ptr() as usize + 3);
        assert!(muted());
        block[STRENGTH_AT..STRENGTH_AT + 4].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(entry(1, block.as_ptr() as usize, 0), 77);
        assert!(!muted());
        // A value the setting cannot have changes nothing.
        block[STRENGTH_AT..STRENGTH_AT + 4].copy_from_slice(&0xFFFF_0000u32.to_le_bytes());
        entry(1, block.as_ptr() as usize, 0);
        assert!(!muted());

        // A layer's near jump to a relay of its own beside the function (as VODKA's detours are).
        let relay = page + 0x100;
        unsafe { std::ptr::copy_nonoverlapping(hook::jump(layer).as_ptr(), relay as *mut u8, 14) };
        let near = page + 0x40;
        let mut code = [0xCCu8; 12];
        code[0] = 0xE9;
        code[1..5].copy_from_slice(&((relay as i64 - (near + 5) as i64) as i32).to_le_bytes());
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), near as *mut u8, code.len()) };
        assert_eq!(place(near), Ok(true));
        block[STRENGTH_AT..STRENGTH_AT + 4].copy_from_slice(&0u32.to_le_bytes());
        let entry: extern "system" fn(usize, usize, u32) -> u64 = unsafe { std::mem::transmute(near) };
        CALLED.store(0, Ordering::Release);
        assert_eq!(entry(5, block.as_ptr() as usize, 1), 77);
        assert_eq!(CALLED.load(Ordering::Acquire), 5 + block.as_ptr() as usize + 1);
        assert!(muted());
        // Still a near jump, and the traps after it untouched.
        assert_eq!(unsafe { *(near as *const u8) }, 0xE9);
        assert_eq!(unsafe { *((near + 5) as *const [u8; 7]) }, [0xCC; 7]);
    }
}
