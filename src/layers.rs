//! The PS5's haptics layers (`haptics_layers`, part of the PS5 feel).
//!
//! Each frame the title's category update (`0x14043b7d0`) sets the global audio variable `0x78271aca` to 1.0 when
//! its pad manager says pad haptics are active, else to 0: true on the PS5, false with the Xbox build's manager.
//! 22 "if" sounds and 17 variable curves read it, under COLLISIONS (the crash thump), the vehicles' wheel and
//! surface sounds and VEHICLES_BOATS_WATER; with 0 the Xbox build plays their other branch, the same layer at
//! -100 dB.
//!
//! While haptics stream to a pad, the `jne` after that check is a `jmp` to the 1.0 load, so the Xbox build plays the
//! PS5's layers; when the stream ends the title's bytes go back, as the PS5 sets the variable only with pad haptics
//! on. The two forms differ in one byte, so the title reads one or the other whole.
//!
//! Ported from VODKA pull request 518 (swad231), itself from larpcity/larp pull request 3116 (a-elkaim, GPL-3.0).
//! Addresses are title offsets of game 1.0.2.1; the gate's bytes are compared before each write.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::hook;

/// The `jne` after the title's check of its pad manager, and the same as a `jmp`.
const GATE: usize = 0x43_b9e0;
const SHUT: [u8; 2] = [0x75, 0x06];
const OPEN: [u8; 2] = [0xeb, 0x06];

/// The gate in the image (0: not there, or left alone).
static AT: AtomicUsize = AtomicUsize::new(0);
/// What the gate was last made, so [`sync`] writes only on a change.
static IS_OPEN: AtomicBool = AtomicBool::new(false);
static WRITING: Mutex<()> = Mutex::new(());

/// Finds the gate; [`sync`] opens it while haptics stream.
pub fn install(base: usize) -> hook::Result {
    if !hook::is(base + GATE, &SHUT) {
        return Err(format!("{:#x} is not the expected code", base + GATE));
    }
    AT.store(base + GATE, Ordering::Release);
    Ok(())
}

/// Opens the gate, or puts the title's bytes back. Cheap when nothing changes.
pub fn sync(open: bool) {
    let at = AT.load(Ordering::Acquire);
    if at == 0 || IS_OPEN.load(Ordering::Acquire) == open {
        return;
    }
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if IS_OPEN.load(Ordering::Acquire) == open {
        return;
    }
    let (from, to) = if open { (&SHUT, &OPEN) } else { (&OPEN, &SHUT) };
    match hook::patch(at, from, to) {
        Ok(()) => {
            IS_OPEN.store(open, Ordering::Release);
            if crate::haptics::LOG_BURSTS.load(Ordering::Relaxed) {
                crate::log!("haptics layers: {}", if open { "the PS5's (haptics stream)" } else { "the Xbox build's again" });
            }
        }
        Err(e) => {
            // Someone else changed it: not ours to write any more.
            AT.store(0, Ordering::Release);
            crate::log!("haptics layers: left alone from here on ({e})");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_opens_and_shuts_and_is_left_alone_once_it_is_other_code() {
        assert_eq!(SHUT[1], OPEN[1], "one byte differs, so a running title reads either form whole");
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        // SAFETY: memory of ours standing in for the image, as far as the gate.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), GATE + 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE)
        } as usize;
        assert_ne!(base, 0);
        let at = (base + GATE) as *mut [u8; 2];
        // SAFETY (each read and write of `at`): inside that memory.
        let gate = move || unsafe { at.read() };
        // Not the title's code: not found, and nothing written.
        assert!(install(base).is_err());
        sync(true);
        assert_eq!(gate(), [0, 0]);
        unsafe { at.write(SHUT) };
        install(base).unwrap();
        sync(false);
        assert_eq!(gate(), SHUT);
        sync(true);
        sync(true);
        assert_eq!(gate(), OPEN);
        sync(false);
        assert_eq!(gate(), SHUT);
        // Another mod's bytes there: no write, and none later.
        unsafe { at.write([0x90, 0x90]) };
        sync(true);
        assert_eq!(gate(), [0x90, 0x90]);
        unsafe { at.write(SHUT) };
        sync(true);
        assert_eq!(gate(), SHUT);
    }
}
