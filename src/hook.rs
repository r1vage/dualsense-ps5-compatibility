//! Writing into the game's code. Every write first compares the bytes it replaces with the ones the hook was
//! written for (game 1.0.2.1), so another build, or a site another mod or the layer already changed, is left as it
//! is. Writes go through `WriteProcessMemory`, which fails rather than faults if the layer is changing the same
//! page's protection at that moment, and are tried again.

use std::sync::Mutex;

use windows_sys::Win32::System::Diagnostics::Debug::{FlushInstructionCache, ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `jmp [rip+0]`, then the address.
const JUMP: [u8; 6] = [0xFF, 0x25, 0, 0, 0, 0];
const SLOT: usize = 64;
const PAGE: usize = 0x1000;
/// How far from a site a page of ours may lie (a rel32 reaches 2 GiB).
const REACH: usize = 0x6000_0000;

/// Our executable pages near the image and how much of each is used.
static PAGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

pub type Result<T = ()> = std::result::Result<T, String>;

/// A 14-byte absolute jump to `to`.
pub fn jump(to: usize) -> [u8; 14] {
    let mut j = [0u8; 14];
    j[..6].copy_from_slice(&JUMP);
    j[6..].copy_from_slice(&(to as u64).to_le_bytes());
    j
}

/// Whether the code at `at` is `bytes`.
pub fn is(at: usize, bytes: &[u8]) -> bool {
    // SAFETY: every caller passes an address inside the mapped image.
    unsafe { std::slice::from_raw_parts(at as *const u8, bytes.len()) == bytes }
}

/// The `N` bytes at `at`, which need not be memory at all (where a jump found in the game's code goes): `None` if
/// they cannot be read.
pub fn peek<const N: usize>(at: usize) -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    let mut read = 0;
    // SAFETY: our own process; the call fails rather than faults where there is no memory to read.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, bytes.as_mut_ptr().cast(), N, &mut read) };
    (ok != 0 && read == N).then_some(bytes)
}

/// Where the rel32 `rel` of an instruction that ends at `next` goes.
pub fn target(next: usize, rel: &[u8]) -> usize {
    next.wrapping_add_signed(i32::from_le_bytes([rel[0], rel[1], rel[2], rel[3]]) as isize)
}

/// Writes `new` over `old` at `at`, if `old` is what is there.
pub fn patch(at: usize, old: &[u8], new: &[u8]) -> Result {
    if old.len() != new.len() || !is(at, old) {
        return Err(format!("{at:#x} is not the expected code"));
    }
    write(at, new)
}

fn write(at: usize, bytes: &[u8]) -> Result {
    for _ in 0..50 {
        // SAFETY: our own process; the address was checked by the caller.
        let ok = unsafe {
            WriteProcessMemory(GetCurrentProcess(), at as *const _, bytes.as_ptr().cast(), bytes.len(), std::ptr::null_mut())
        };
        if ok != 0 {
            // SAFETY: plain call.
            unsafe { FlushInstructionCache(GetCurrentProcess(), at as *const _, bytes.len()) };
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    Err(format!("{at:#x} could not be written"))
}

/// `SLOT` bytes of ours within rel32 reach of `near`, holding `code`.
fn slot(near: usize, code: &[u8]) -> Result<usize> {
    assert!(code.len() <= SLOT);
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let index = match pages.iter().position(|&(p, used)| p.abs_diff(near) <= REACH && used + SLOT <= PAGE) {
        Some(i) => i,
        None => {
            pages.push((page_near(near).ok_or_else(|| format!("no free page near {near:#x}"))?, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    pages[index].1 += SLOT;
    // SAFETY: our own read-write-execute page.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), (page + used) as *mut u8, code.len()) };
    Ok(page + used)
}

fn page_near(near: usize) -> Option<usize> {
    const GRANULE: usize = 0x1_0000;
    let above = near.next_multiple_of(GRANULE);
    for k in 1..(1usize << 14) {
        for hint in [near.checked_sub(k * GRANULE).map(|a| a & !(GRANULE - 1)), Some(above + k * GRANULE)] {
            let Some(hint) = hint else { continue };
            // SAFETY: a fresh allocation at a free address, or null.
            let p = unsafe { VirtualAlloc(hint as *const _, PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
            if !p.is_null() {
                return Some(p as usize);
            }
        }
    }
    None
}

/// The rel32 that takes a 5-byte jump or call at `at` to `to`, through a relay of ours when `to` is out of reach.
fn reach(at: usize, to: usize) -> Result<i32> {
    let aim = |to: usize| i32::try_from(to as i64 - (at + 5) as i64).ok();
    if let Some(d) = aim(to) {
        return Ok(d);
    }
    let relay = slot(at, &jump(to))?;
    aim(relay).ok_or_else(|| format!("{relay:#x} is out of reach"))
}

/// The function at `at` (first bytes `entry`, whole instructions) jumps to `hook` for good.
pub fn replace(at: usize, entry: &[u8], hook: usize) -> Result {
    if entry.len() < 5 || !is(at, entry) {
        return Err(format!("{at:#x} is not the expected code"));
    }
    let mut new = vec![0xCC; entry.len()];
    new[0] = 0xE9;
    new[1..5].copy_from_slice(&reach(at, hook)?.to_le_bytes());
    write(at, &new)
}

/// The call at `at` (`E8` rel32, `old`) calls `hook` instead.
pub fn call_site(at: usize, old: &[u8; 5], hook: usize) -> Result {
    if old[0] != 0xE8 || !is(at, old) {
        return Err(format!("{at:#x} is not the expected code"));
    }
    let mut new = [0xE8; 5];
    new[1..].copy_from_slice(&reach(at, hook)?.to_le_bytes());
    write(at, &new)
}

/// The jump at `at` (`E9` rel32, `old`) goes to `hook` instead.
pub fn near_jump(at: usize, old: &[u8; 5], hook: usize) -> Result {
    if old[0] != 0xE9 || !is(at, old) {
        return Err(format!("{at:#x} is not the expected code"));
    }
    let mut new = [0xE9; 5];
    new[1..].copy_from_slice(&reach(at, hook)?.to_le_bytes());
    write(at, &new)
}

/// The conditional jump at `at` (`0F 8x` rel32, `old`) goes to `hook` instead, on the same condition.
pub fn jump_site(at: usize, old: &[u8; 6], hook: usize) -> Result {
    if old[0] != 0x0F || old[1] & 0xF0 != 0x80 || !is(at, old) {
        return Err(format!("{at:#x} is not the expected code"));
    }
    let mut new = *old;
    new[2..].copy_from_slice(&reach(at + 1, hook)?.to_le_bytes());
    write(at, &new)
}

/// A call to `stub` (position-independent code ending in `ret`) over the instructions `old` at `at`.
pub fn call_stub(at: usize, old: &[u8], stub: &[u8]) -> Result {
    if old.len() < 5 || !is(at, old) {
        return Err(format!("{at:#x} is not the expected code"));
    }
    let to = slot(at, stub)?;
    let mut new = vec![0x90; old.len()];
    new[0] = 0xE8;
    new[1..5].copy_from_slice(&i32::try_from(to as i64 - (at + 5) as i64).map_err(|e| e.to_string())?.to_le_bytes());
    write(at, &new)
}

/// Runs the function at `at` whose first `prologue` bytes (position independent) are about to be overwritten:
/// a copy of them and a jump back. If a layer's `jmp [rip+0]` is there already, its target.
pub fn trampoline(at: usize, prologue: &[u8]) -> Result<usize> {
    if is(at, &JUMP) {
        // SAFETY: the 8 bytes after the jump, in the image.
        return Ok(unsafe { std::ptr::read_unaligned((at + 6) as *const usize) });
    }
    if !is(at, prologue) {
        return Err(format!("{at:#x} is not the expected code"));
    }
    let mut code = prologue.to_vec();
    code.extend_from_slice(&jump(at + prologue.len()));
    slot(at, &code)
}

/// Puts a 14-byte jump to `hook` at `at`, over `len` bytes (the rest no-ops).
pub fn enter(at: usize, len: usize, hook: usize) -> Result {
    let mut new = vec![0x90; len];
    new[..14].copy_from_slice(&jump(hook));
    write(at, &new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_are_written_only_over_their_code() {
        // A page of ours: `mov eax, 1; ret`, padded.
        let code = slot(jump as usize, &[0xB8, 1, 0, 0, 0, 0xC3, 0x90, 0x90]).unwrap();
        assert!(patch(code, &[0xB8, 2, 0, 0, 0], &[0xB8, 3, 0, 0, 0]).is_err());
        patch(code, &[0xB8, 1, 0, 0, 0], &[0xB8, 7, 0, 0, 0]).unwrap();
        // SAFETY: our code, `mov eax, 7; ret`.
        let f: extern "system" fn() -> u32 = unsafe { std::mem::transmute(code) };
        assert_eq!(f(), 7);
    }

    #[test]
    fn a_jump_is_followed_only_into_memory() {
        // A page of ours, and a jump in it to its own first bytes.
        let code = slot(jump as *const () as usize, &[0xB8, 1, 0, 0, 0, 0xC3]).unwrap();
        let at = code + 16;
        patch(at, &[0; 5], &[0xE9, 0xEB, 0xFF, 0xFF, 0xFF]).unwrap();
        let rel: [u8; 5] = peek(at).unwrap();
        assert_eq!(target(at + 5, &rel[1..]), code);
        assert_eq!(peek::<6>(code), Some([0xB8, 1, 0, 0, 0, 0xC3]));
        // No memory there (the first page of the address space never is): not read, and no fault.
        assert_eq!(peek::<4>(16), None);
        assert_eq!(target(0x1000, &[0xF0, 0xFF, 0xFF, 0xFF]), 0xFF0);
    }
}
