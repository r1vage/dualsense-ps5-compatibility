//! The layer's own DualSense reports (motors, adaptive triggers, light bar), seen on their way to the pad through
//! the `WriteFile` its executable imports.
//!
//! A DualSense either rumbles (a report with the vibration-emulation bits) or plays haptics (an all-zero report puts
//! it back), never both: rumble mode mutes the haptics and the speaker. So while haptics stream to a pad, the pad is
//! never let into rumble mode. Every layer report goes out without those bits and without motors, and the motors
//! are played in the haptics instead ([`motors`]), as the PS5 mixes rumble into them. Trigger effects and the light
//! bar go through as the layer sent them.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::Devices::HumanInterfaceDevice::{HIDD_ATTRIBUTES, HidD_GetAttributes};
use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, GetLastError, HANDLE};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::core::BOOL;

use crate::reports::crc32;
use crate::{haptics, hook, pad};

type WriteFileFn = unsafe extern "system" fn(HANDLE, *const u8, u32, *mut u32, *mut OVERLAPPED) -> BOOL;

static REAL: AtomicUsize = AtomicUsize::new(0);
/// The motors the layer last asked for: heavy (left) in the high byte, light (right) in the low one.
static MOTORS: AtomicU32 = AtomicU32::new(0);
/// The last DualSense report the layer wrote that said something of its motors, as it wrote it, and whether it was
/// for Bluetooth.
static LAST: Mutex<Option<(Vec<u8>, bool)>> = Mutex::new(None);

/// Where a DualSense state report's flags start, and whether it is the Bluetooth one (USB 0x02, Bluetooth 0x31).
fn flags_at(report: &[u8]) -> Option<(usize, bool)> {
    match report {
        [0x02, ..] if report.len() >= 48 => Some((1, false)),
        [0x31, _, 0x10, ..] if report.len() >= 78 => Some((3, true)),
        _ => None,
    }
}

/// The layer's motors, 0 to 1: (heavy, light).
pub fn motors() -> (f32, f32) {
    let m = MOTORS.load(Ordering::Relaxed);
    (f32::from((m >> 8) as u8) / 255.0, f32::from(m as u8) / 255.0)
}

/// The vibration-emulation bits: in the first flags byte, and the second form's in the flags at +38.
const RUMBLE: u8 = 0x03;
const RUMBLE_V2: u8 = 0x04;

/// What a layer report (from its flags on) says of the motors: `Some(heavy << 8 | light)` when it sets them, `Some(0)`
/// for an all-zero report (some layers stop rumble so, not with a flagged stop), `None` when it says nothing of them
/// (a light bar or trigger update): the motors run on as they were. Read as one stop, such an update used to end
/// the rumble played in the haptics. (After yadavsachinX's fork of this mod, `output.rs`.)
fn motor_request(e: &[u8]) -> Option<u32> {
    if e[0] & RUMBLE == 0 && e[38] & RUMBLE_V2 == 0 {
        return e[..47].iter().all(|&b| b == 0).then_some(0);
    }
    Some(u32::from(e[3]) << 8 | u32::from(e[2]))
}

/// While the speaker plays, a layer report's audio settings (its routing, 0x80, and speaker volume, 0x20) are made
/// ours, so a layer that sends its own (the pad's headphone path) does not take the speaker away mid-call. The other
/// audio settings go through. (After yadavsachinX's fork, as above.) True if anything was changed.
fn keep_speaker(e: &mut [u8]) -> bool {
    if e[0] & 0xA0 == 0 {
        return false;
    }
    if e[0] & 0x20 != 0 {
        e[5] = 0x64;
    }
    if e[0] & 0x80 != 0 {
        e[7] = (e[7] & !0x30) | 0x30 | 0x08;
    }
    true
}

/// `report` with the flag bits in `clear` and the motors cleared (on Bluetooth with its CRC made again).
fn without(report: &[u8], clear: u8) -> Option<Vec<u8>> {
    let (at, bluetooth) = flags_at(report)?;
    let mut r = report.to_vec();
    r[at] &= !clear;
    r[at + 38] &= !RUMBLE_V2;
    r[at + 2] = 0;
    r[at + 3] = 0;
    if bluetooth {
        let crc = crc32(&[&[0xA2], &r[..74]]);
        r[74..78].copy_from_slice(&crc.to_le_bytes());
    }
    Some(r)
}

/// `report` without motors or vibration-emulation bits.
pub fn quiet(report: &[u8]) -> Option<Vec<u8>> {
    without(report, RUMBLE)
}

fn is_dualsense(handle: HANDLE) -> bool {
    // SAFETY: plain data.
    let mut a: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    a.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    // SAFETY: a handle the layer is writing to; a handle that is no HID device fails.
    unsafe { HidD_GetAttributes(handle, &mut a) && a.VendorID == 0x054C && matches!(a.ProductID, 0x0CE6 | 0x0DF2) }
}

unsafe extern "system" fn write_file(h: HANDLE, buf: *const u8, len: u32, written: *mut u32, ov: *mut OVERLAPPED) -> BOOL {
    // SAFETY: set before this was placed.
    let real: WriteFileFn = unsafe { std::mem::transmute(REAL.load(Ordering::Acquire)) };
    if !buf.is_null() && len >= 48 {
        // SAFETY: the caller's buffer of `len` bytes.
        let report = unsafe { std::slice::from_raw_parts(buf, len as usize) };
        if let Some((at, bluetooth)) = flags_at(report)
            && is_dualsense(h)
        {
            let request = motor_request(&report[at..]);
            let on = request.is_some_and(|m| m != 0);
            if let Some(m) = request {
                MOTORS.store(m, Ordering::Relaxed);
                *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((report.to_vec(), bluetooth));
            }
            if haptics::LOG_BURSTS.load(std::sync::atomic::Ordering::Relaxed) {
                crate::log!(
                    "layer report: flags {:02x} {:02x}, motors {}{}",
                    report[at], report[at + 1],
                    request.map_or("unchanged".to_string(), |m| format!("heavy {} light {}", m >> 8, m & 0xFF)),
                    if haptics::streaming() && on { " (sent without rumble)" } else { "" }
                );
            }
            let mut out = if haptics::streaming() && request.is_some() { quiet(report) } else { None };
            if pad::speaker_active() {
                let mut r = out.take().unwrap_or_else(|| report.to_vec());
                let kept = keep_speaker(&mut r[at..]);
                if kept && bluetooth {
                    let crc = crc32(&[&[0xA2], &r[..74]]);
                    r[74..78].copy_from_slice(&crc.to_le_bytes());
                }
                if kept || r != report {
                    out = Some(r);
                }
            }
            // Ours (the light bar and player lights) over the layer's.
            let lights = crate::lights::current();
            if lights != crate::lights::Shown::default() {
                let r = out.get_or_insert_with(|| report.to_vec());
                crate::lights::apply(&mut r[at..], lights);
                if bluetooth {
                    let crc = crc32(&[&[0xA2], &r[..74]]);
                    r[74..78].copy_from_slice(&crc.to_le_bytes());
                }
            }
            if let Some(q) = out {
                // SAFETY: the caller's arguments, with our buffer.
                return unsafe { write_now(real, h, &q, written, ov) };
            }
        }
    }
    // SAFETY: the caller's arguments as they came.
    unsafe { real(h, buf, len, written, ov) }
}

/// Writes `r`, which is gone when this returns, so an overlapped write is waited for (at most 100 ms) first.
unsafe fn write_now(real: WriteFileFn, h: HANDLE, r: &[u8], written: *mut u32, ov: *mut OVERLAPPED) -> BOOL {
    // SAFETY: the caller's handle and overlapped, our buffer.
    unsafe {
        let ok = real(h, r.as_ptr(), r.len() as u32, written, ov);
        if ok != 0 || ov.is_null() || GetLastError() != ERROR_IO_PENDING {
            return ok;
        }
        let mut n = 0;
        if GetOverlappedResultEx(h, ov, &mut n, 100, 0) != 0 {
            if !written.is_null() {
                *written = n;
            }
            return 1;
        }
        CancelIoEx(h, ov);
        GetOverlappedResult(h, ov, &mut n, 1);
        0
    }
}

/// When a haptics stream ends: the layer's last report again, if its motors run (the pad rumbles again), without
/// its trigger effects (they are on the pad already).
pub fn stream_ended() {
    let Some((report, bluetooth)) = LAST.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return;
    };
    let Some((at, _)) = flags_at(&report) else { return };
    if report[at] & 0x03 != 0 && (report[at + 2] != 0 || report[at + 3] != 0) {
        let mut r = report;
        r[at] &= !0x0C;
        if bluetooth {
            let crc = crc32(&[&[0xA2], &r[..74]]);
            r[74..78].copy_from_slice(&crc.to_le_bytes());
        }
        pad::send_raw(bluetooth, &r);
    }
}

/// Puts [`write_file`] in the game process's main module's import of `WriteFile` (the layer's executable).
pub fn install() -> hook::Result {
    // SAFETY: the main module is mapped; the PE headers and import table are read as Windows laid them out.
    unsafe {
        let exe = GetModuleHandleW(std::ptr::null()) as usize;
        let nt = exe + *((exe + 0x3C) as *const u32) as usize;
        // PE32+: the data directories start 112 bytes into the optional header; imports are the second.
        let imports = *((nt + 24 + 112 + 8) as *const u32) as usize;
        if imports == 0 {
            return Err("the layer imports nothing".into());
        }
        let mut desc = exe + imports;
        loop {
            let (names, slots) = (*(desc as *const u32) as usize, *((desc + 16) as *const u32) as usize);
            if names == 0 && slots == 0 {
                return Err("the layer does not import WriteFile".into());
            }
            let names = exe + if names != 0 { names } else { slots };
            for i in 0.. {
                let thunk = *((names + i * 8) as *const u64);
                if thunk == 0 {
                    break;
                }
                if thunk >> 63 != 0 {
                    continue;
                }
                let name = std::ffi::CStr::from_ptr((exe + thunk as u32 as usize + 2) as *const _);
                if name.to_bytes() == b"WriteFile" {
                    return place(exe + slots + i * 8);
                }
            }
            desc += 20;
        }
    }
}

/// The import slot is read-only once Windows filled it: made writable for the one store, then put back.
unsafe fn place(slot: usize) -> hook::Result {
    // SAFETY: a slot of the main module's import table.
    unsafe {
        let mut was = 0;
        if VirtualProtect(slot as *const _, 8, PAGE_READWRITE, &mut was) == 0 {
            return Err(format!("{slot:#x} could not be made writable ({})", GetLastError()));
        }
        let cell = &*(slot as *const AtomicUsize);
        REAL.store(cell.load(Ordering::Acquire), Ordering::Release);
        cell.store(write_file as WriteFileFn as usize, Ordering::Release);
        VirtualProtect(slot as *const _, 8, was, &mut was);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_clears_only_the_vibration_bits_and_motors() {
        let mut usb = vec![0u8; 48];
        usb[..5].copy_from_slice(&[0x02, 0x03 | 0x04 | 0x08, 0x15, 0x80, 0xFF]);
        usb[11] = 0x21; // a right-trigger effect
        let q = quiet(&usb).unwrap();
        assert_eq!(&q[..5], &[0x02, 0x0C, 0x15, 0, 0]);
        assert_eq!(q[11], 0x21);

        let mut bt = vec![0u8; 78];
        bt[..7].copy_from_slice(&[0x31, 0, 0x10, 0x07, 0x04, 0x40, 0x40]);
        let q = quiet(&bt).unwrap();
        assert_eq!(&q[3..7], &[0x04, 0x04, 0, 0]);
        assert_eq!(q[74..78], crc32(&[&[0xA2], &q[..74]]).to_le_bytes());
        assert!(quiet(&[0x05; 48]).is_none());
    }

    #[test]
    fn an_update_that_says_nothing_of_the_motors_leaves_them_running() {
        let mut e = [0u8; 47];
        assert_eq!(motor_request(&e), Some(0)); // all zero: a stop
        e[0] = 0x0C; // trigger effects only
        e[1] = 0x14; // light bar
        assert_eq!(motor_request(&e), None);
        e[0] |= 0x03;
        e[2..4].copy_from_slice(&[10, 200]);
        assert_eq!(motor_request(&e), Some(200 << 8 | 10));
        e[0] &= !0x03;
        e[38] = 0x04; // the second form's bit alone
        assert_eq!(motor_request(&e), Some(200 << 8 | 10));
    }

    #[test]
    fn the_speaker_keeps_its_path_and_volume_against_a_layer_report() {
        let mut e = [0u8; 47];
        e[0] = 0x80 | 0x20 | 0x10; // routing, speaker volume, headphone volume
        e[4] = 0x33; // headphone volume: goes through
        e[5] = 0x10;
        e[7] = 0x01; // the layer's path (headphones), a microphone bit kept
        assert!(keep_speaker(&mut e));
        assert_eq!((e[4], e[5], e[7]), (0x33, 0x64, 0x39));
        let mut none = [0u8; 47];
        none[0] = 0x0C;
        assert!(!keep_speaker(&mut none));
        assert_eq!(none[5], 0);
    }

    #[test]
    fn the_write_file_slot_is_replaced_in_a_read_only_page() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READONLY, VirtualAlloc};
        // SAFETY: a page of ours.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            *(page as *mut usize) = 0x1234;
            let mut was = 0;
            VirtualProtect(page as *const _, 4096, PAGE_READONLY, &mut was);
            place(page).unwrap();
            assert_eq!(*(page as *const usize), write_file as WriteFileFn as usize);
            assert_eq!(REAL.load(Ordering::Relaxed), 0x1234);
        }
    }
}
