//! The DualSense's speaker, as the PS5 build drives it.
//!
//! The PS5 build makes one more mix group than the Xbox build: `Pad`, mono,
//! made and registered just before `PadHaptics` (PS5 `0x2ddb4c0`, its
//! group kept at +0x3cd38 of the mix manager and its index at `0xe7a7dc6`).
//! A sound whose output selector is 6 goes there: the selector's group is
//! `Pad` (both of the routing's lookup tables, `0x9d47694` and `0x9d476c8`),
//! and its send is one mono send at twice the voice's gain, with no pan
//! (`0x1c5eb97`), before the haptics a flagged sound also gets. Each mixer
//! frame the output stage hands the group's 256 samples, clamped to -1..1,
//! to the pad's speaker port (`0x8388301`; the recording: mono, in the first
//! 256 floats of the port's buffer, the phone's sounds, a call, the police
//! radio). Where the pad has no speaker the routing puts selector 6 on
//! selector 2's group, the television's (PS5 and Xbox alike, `0x144de67b0`).
//!
//! The Xbox build makes no `Pad` group, and its routing always takes that
//! fallback; its selector-6 case keeps only the haptics. Here, while a
//! DualSense is open and its USB audio is playing:
//!
//! - `Pad` is made and registered before `PadHaptics`, as on the PS5 (the
//!   call to `PadHaptics`' maker in the audio set-up, `0x141d2dd9d`);
//! - the fallback leaves selector 6 alone (`0x144de69cf`);
//! - the selector's group lookup (`0x144de7250`, called at `0x144de6ab3`)
//!   gives `Pad` for selector 6;
//! - the selector-6 case (`0x144de6bc0`) makes the PS5's send with the
//!   title's own send (`0x144de7800`: group, gain, the voice's sends, the
//!   channel) before the haptics;
//! - the group's frame is taken at the mixer's output step (`haptics`) and
//!   played on the speaker: the pad's 4-channel USB audio, channel 2, with
//!   the pad's output path set to its speaker (`set_report`).
//!
//! As on a PS5, that voice is heard from the pad alone. With the speaker off,
//! not playing or not there, selector 6 goes to the television, as on a PS5
//! whose pad has no speaker.
//! `LARP_DS_SPEAKER=1` turns it on. Over Bluetooth the same ring goes to
//! the pad as Opus (`haptics`).
//!
//! larp-more-better has a pad speaker of its own (over USB only) on three
//! of these sites: the fallback, the selector-6 case and the radio's store.
//! Up to 0.6 it leaves them alone when its DualSense haptics are off; from
//! 0.7 it hooks them at every start and the setting only keeps its player
//! from running, so this mod found other code there and its speaker stayed
//! silent. [`layers`] knows those hooks by their code, and ours are written
//! in their place: the layer's speaker then gets no sound, this one plays.
//! It also hooks the end of `PadHaptics`' maker, to make a `Pad` group of
//! its own; that jump is made the title's again ([`layers_maker`]), so that
//! there is one `Pad`, as on the PS5 and on the other layers.
//!
//! Ported from DualSense PS5 Parity 1.3
//! (github.com/Chris346logo/dualsense-ps5-parity, GPL-3.0-or-later), without
//! its tracing. Addresses are title offsets of game 1.0.2.1; every placement
//! compares the bytes it replaces first.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

use crate::haptics::{
    FRAME, GROUP_BUFFERS, GROUP_CHANNELS, GROUP_COUNT, GROUP_SIZE, GROUPS, MANAGER,
};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The call to `PadHaptics`' maker in the audio set-up.
const MAKERS_CALL: usize = 0x1d2_dd9d;
const MAKERS_CALL_BYTES: [u8; 5] = [0xe8, 0x2e, 0x52, 0xf8, 0x03];
const PAD_HAPTICS_MAKER: usize = 0x5cb_2fd0;
/// The mix manager's group maker and its registration.
const MAKE_GROUP: usize = 0x180_e380;
const REGISTER_GROUP: usize = 0x58f_baa0;
/// The end of `PadHaptics`' maker: its jump to the registration.
const MAKER_END: usize = 0x5cb_302b;
const MAKER_END_BYTES: [u8; 5] = [0xe9, 0x70, 0x8a, 0xc4, 0xff];
/// In the manager: the room for groups (u32, beside the count of groups
/// made), and the registered groups' count (of 18 places from +0x1240).
const GROUP_ROOM: usize = 0x10;
const REGISTERED: usize = 0x12d0;
const REGISTER_ROOM: u32 = 18;

/// The routing's fallback, `mov edi, 2` (the voice's selector 6 made 2),
/// and the jump back into the routing that follows it.
const FALLBACK: usize = 0x4de_69cf;
const FALLBACK_BYTES: [u8; 5] = [0xbf, 0x02, 0x00, 0x00, 0x00];
const FALLBACK_JUMP: [u8; 5] = [0xe9, 0xdf, 0xfd, 0xff, 0xff];
const ROUTING: usize = 0x4de_67b8;
/// The selector's group lookup and its call in the routing.
const LOOKUP: usize = 0x4de_7250;
const LOOKUP_CALL: usize = 0x4de_6ab3;
const LOOKUP_CALL_BYTES: [u8; 5] = [0xe8, 0x98, 0x07, 0x00, 0x00];
/// The routing's `je` to its selector-6 case, and the case.
const SELECTOR_6: usize = 0x4de_6bc0;
const SELECTOR_6_BYTES: [u8; 6] = [0x0f, 0x84, 0xf6, 0x03, 0x00, 0x00];
const SELECTOR_6_CASE: usize = 0x4de_6fbc;
/// The title's single-channel send: group (ecx), gain (xmm1), the voice's
/// sends (r8), the channel (r9d); its first bytes.
const SEND: usize = 0x4de_7800;
const SEND_ENTRY: [u8; 8] = [0x48, 0x83, 0xec, 0x48, 0x83, 0xf9, 0xff, 0x74];

/// The police radio. On PS5 its emitter (`0x140b99f80`) gives the player's
/// own radio sound (mix group `ScannerFE`) effect route 6 behind a menu
/// option; the Xbox build has no option and leaves the default route, so the
/// radio stays on the television. Here is where it stores that sound's mix
/// group, `mov word [r12+0x382], ax`: the route byte is `+0x394` of the same
/// start parameters. The radio heard from police cars in the world is another
/// sound and stays there, as on PS5. Ported from larpcity/larp pull request
/// 3116 (a-elkaim, GPL-3.0).
const RADIO_STORE: usize = 0xb9_a3bd;
const RADIO_STORE_BYTES: [u8; 9] = [0x66, 0x41, 0x89, 0x84, 0x24, 0x82, 0x03, 0x00, 0x00];

/// The most samples kept waiting (50 ms).
const BACKLOG: usize = 2400;

static BASE: AtomicUsize = AtomicUsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// `Pad`: the group and its index (-1 until made).
static GROUP: AtomicUsize = AtomicUsize::new(0);
static GROUP_ID: AtomicI32 = AtomicI32::new(-1);
/// Whether the player is playing the pad's speaker (it can be before `Pad`
/// is made).
static WANTED: AtomicBool = AtomicBool::new(false);
/// Read by the fallback's stub: 1 while selector 6 goes to `Pad`; and
/// whether it ever did.
static ROUTED: AtomicU32 = AtomicU32::new(0);
/// The selector's group lookup in the image, for [`stub`].
static LOOKUP_AT: AtomicUsize = AtomicUsize::new(0);
static SEND_AT: AtomicUsize = AtomicUsize::new(0);
static CASE_AT: AtomicUsize = AtomicUsize::new(0);
static RADIO_BACK: AtomicUsize = AtomicUsize::new(0);
/// The group's samples from the mixer to the player.
static RING: Mutex<VecDeque<f32>> = Mutex::new(VecDeque::new());
/// Our volume on the speaker's sound (linear, as f32 bits), before it is clamped.
static VOLUME: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// `percent` of the game's level on the speaker (ini `speaker_volume`).
pub fn set_volume(percent: u8) {
    VOLUME.store((f32::from(percent.min(100)) / 100.0).to_bits(), Ordering::Relaxed);
}

/// Places the hooks.
///
/// # Safety
/// The image of `the supported build` is mapped at `base` and no title
/// code runs yet.
pub unsafe fn install(base: usize) -> Result<(), String> {
    // The title's code, or larp-more-better's hooks on it.
    let layers = layers(base);
    let (fallback, je) = layers.as_ref().map_or((FALLBACK_BYTES, SELECTOR_6_BYTES), |l| (l.fallback, l.selector_6));
    // All or none: every site is compared before any is written.
    let sites: [(usize, &[u8]); 5] = [
        (MAKERS_CALL, &MAKERS_CALL_BYTES),
        (FALLBACK, &fallback),
        (LOOKUP_CALL, &LOOKUP_CALL_BYTES),
        (SELECTOR_6, &je),
        (SEND, &SEND_ENTRY),
    ];
    for (rva, bytes) in sites {
        // SAFETY: the caller's; mapped code.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, bytes.len()) } != bytes {
            return Err(format!("title+{rva:#x} is not the expected code"));
        }
    }
    BASE.store(base, Ordering::Release);
    LOOKUP_AT.store(base + LOOKUP, Ordering::Release);
    SEND_AT.store(base + SEND, Ordering::Release);
    CASE_AT.store(base + SELECTOR_6_CASE, Ordering::Release);
    lock(&RING).reserve(BACKLOG);
    // SAFETY: the caller's; each site was compared above.
    {
        crate::hook::call_site(base + MAKERS_CALL, &MAKERS_CALL_BYTES, make_groups as *const () as usize)
            .map_err(|e| format!("the group makers: {e}"))?;
        crate::hook::call_stub(base + FALLBACK, &fallback, &fallback_stub())
            .map_err(|e| format!("the routing's fallback: {e}"))?;
        crate::hook::call_site(base + LOOKUP_CALL, &LOOKUP_CALL_BYTES, group_for as *const () as usize)
            .map_err(|e| format!("the group lookup: {e}"))?;
        crate::hook::jump_site(base + SELECTOR_6, &je, selector_6 as *const () as usize)
            .map_err(|e| format!("the selector-6 case: {e}"))?;
    }
    INSTALLED.store(true, Ordering::Release);
    let radio = layers.as_ref().and_then(|l| layers_radio(base + RADIO_STORE, l.page)).unwrap_or(RADIO_STORE_BYTES);
    // On its own: without it the radio stays on the television, and the rest of the speaker works.
    // SAFETY: the caller's; mapped code.
    if let Err(e) = place_radio(base + RADIO_STORE, &radio) {
        crate::log!("speaker: the police radio's hook was not placed, it stays on the television: {e}");
    }
    if let Some(l) = &layers {
        crate::log!("speaker: larp-more-better's own pad speaker was hooked on the routing; this one is in its place");
        match layers_maker(base + MAKER_END, l.page) {
            Ok(true) => {}
            Ok(false) => crate::log!("speaker: the end of PadHaptics' maker is not larp-more-better's hook; left as it is"),
            Err(e) => crate::log!("speaker: larp-more-better still makes a Pad group of its own beside ours: {e}"),
        }
    }
    Ok(())
}

/// larp-more-better's hooks on the routing: what is at the fallback and at
/// the selector-6 `je` now, and the page its stubs are in.
struct Layers {
    fallback: [u8; 5],
    selector_6: [u8; 6],
    page: usize,
}

/// larp-more-better's hooks on the routing (its `hook_pad_speaker`, 0.6.3
/// and 0.7.0), known by their code: at the fallback a `jmp` to its `mov
/// edi, [its selector]; jmp [the routing]`, with the title's own jump still
/// behind it, and the selector-6 `je` aimed into the same page of its stubs.
/// Anything else there is not known, and left as it is.
fn layers(base: usize) -> Option<Layers> {
    let fallback: [u8; 5] = crate::hook::peek(base + FALLBACK)?;
    let selector_6: [u8; 6] = crate::hook::peek(base + SELECTOR_6)?;
    if fallback[0] != 0xe9
        || selector_6[..2] != SELECTOR_6_BYTES[..2]
        || crate::hook::peek(base + FALLBACK + 5) != Some(FALLBACK_JUMP)
    {
        return None;
    }
    let stub = crate::hook::target(base + FALLBACK + 5, &fallback[1..]);
    let page = stub & !0xfff;
    let mut code = [0x8b, 0x3d, 0x1a, 0, 0, 0, 0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    code[12..].copy_from_slice(&((base + ROUTING) as u64).to_le_bytes());
    let case = crate::hook::target(base + SELECTOR_6 + 6, &selector_6[2..]);
    (crate::hook::peek(stub) == Some(code) && case & !0xfff == page).then_some(Layers { fallback, selector_6, page })
}

/// Makes the end of `PadHaptics`' maker the title's again where
/// larp-more-better's jump into the page of its stubs is: from there it
/// makes a `Pad` group of its own, which with ours would be one group more
/// than the PS5 build has. Whether that was there.
fn layers_maker(at: usize, page: usize) -> crate::hook::Result<bool> {
    match crate::hook::peek::<5>(at) {
        Some(now) if now[0] == 0xe9 && crate::hook::target(at + 5, &now[1..]) & !0xfff == page => {
            crate::hook::patch(at, &now, &MAKER_END_BYTES).map(|()| true)
        }
        _ => Ok(false),
    }
}

/// larp-more-better's jump at the radio's store, if that is what is there:
/// a `jmp` into the page of its stubs, then a four-byte no-op.
fn layers_radio(at: usize, page: usize) -> Option<[u8; 9]> {
    let now: [u8; 9] = crate::hook::peek(at)?;
    (now[0] == 0xe9 && now[5..] == [0x0f, 0x1f, 0x40, 0x00] && crate::hook::target(at + 5, &now[1..5]) & !0xfff == page)
        .then_some(now)
}

/// Puts [`police_radio`] in place of the store at `at` (`now`: the title's
/// store, or the layer's jump over it): a jump over the whole instruction
/// (`jump_site` only re-aims a conditional jump).
///
/// # Safety
/// `at` is mapped code that no thread is running.
fn place_radio(at: usize, now: &[u8; 9]) -> crate::hook::Result {
    RADIO_BACK.store(at + RADIO_STORE_BYTES.len(), Ordering::Release);
    // SAFETY: the caller's; the nine bytes are one instruction (or the jump
    // a layer wrote over all of it), compared before they are written, and
    // the hook does the title's store and jumps past it.
    crate::hook::replace(at, now, police_radio as *const () as usize)
}

/// In place of the store of the radio sound's mix group: the same store, and
/// route 6 while the speaker plays. The flags are free here (a `test` sets
/// them again before they are read).
#[unsafe(naked)]
extern "system" fn police_radio() {
    core::arch::naked_asm!(
        "mov word ptr [r12 + 0x382], ax",
        "cmp dword ptr [rip + {routed}], 0",
        "je 2f",
        "mov byte ptr [r12 + 0x394], 6",
        "2:",
        "jmp qword ptr [rip + {back}]",
        routed = sym ROUTED,
        back = sym RADIO_BACK,
    )
}

/// In place of `mov edi, 2`: 6 (the voice's own selector) while selector 6
/// goes to `Pad`, else 2; every other register and the flags as they were.
fn fallback_stub() -> Vec<u8> {
    let mut code = vec![0x50, 0x9c]; // push rax; pushfq
    code.extend_from_slice(&[0x48, 0xb8]); // mov rax, &ROUTED
    code.extend_from_slice(&(&ROUTED as *const AtomicU32 as u64).to_le_bytes());
    code.extend_from_slice(&[0x83, 0x38, 0x00]); // cmp dword [rax], 0
    code.extend_from_slice(&[0xbf, 0x02, 0x00, 0x00, 0x00]); // mov edi, 2
    code.extend_from_slice(&[0x74, 0x05]); // je +5
    code.extend_from_slice(&[0xbf, 0x06, 0x00, 0x00, 0x00]); // mov edi, 6
    code.extend_from_slice(&[0x9d, 0x58, 0xc3]); // popfq; pop rax; ret
    code
}

/// In place of the call to `PadHaptics`' maker: `Pad` first, as the PS5
/// makes it (`0x2ddb4c0`: one channel, then registered), then `PadHaptics`.
extern "system" fn make_groups() {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: the title's mix manager, during its audio set-up, on its
    // thread; its maker and registration with the PS5's arguments.
    unsafe {
        let manager = *((base + MANAGER) as *const usize);
        if manager != 0 {
            let room = *((manager + GROUP_ROOM) as *const u32);
            let made = *((manager + GROUP_COUNT) as *const u32);
            let registered = *((manager + REGISTERED) as *const u32);
            if made < room && registered < REGISTER_ROOM {
                let make: extern "system" fn(usize, *const u8, u32, u8, u8, i32) -> usize =
                    std::mem::transmute(base + MAKE_GROUP);
                let register: extern "system" fn(usize, usize) = std::mem::transmute(base + REGISTER_GROUP);
                let group = make(manager, c"Pad".as_ptr().cast(), 1, 1, 0, -1);
                let groups = *((manager + GROUPS) as *const usize);
                if let Some(id) = index(group, groups) {
                    register(manager, group);
                    group_made(group, id);
                    crate::log!("speaker: the PS5's Pad group made (group {id})");
                }
            } else {
                crate::log!("speaker: no room for the Pad group ({made} of {room} made, {registered} registered); selector 6 stays on the television");
            }
        }
        let original: extern "system" fn() = std::mem::transmute(base + PAD_HAPTICS_MAKER);
        original();
    }
}

/// `Pad` exists from here.
fn group_made(group: usize, id: i32) {
    GROUP.store(group, Ordering::Release);
    GROUP_ID.store(id, Ordering::Release);
    apply();
}

/// A group's index among the manager's groups (`0x144eef150`).
fn index(group: usize, groups: usize) -> Option<i32> {
    let offset = group.checked_sub(groups).filter(|_| groups != 0)?;
    (offset % GROUP_SIZE == 0).then(|| i32::try_from(offset / GROUP_SIZE).ok()).flatten()
}

/// In place of the routing's call to the selector's group lookup: `Pad` for
/// selector 6 while it is routed there, as the PS5's tables give it.
extern "system" fn group_for(engine: usize, selector: u32, flag: u8) -> i32 {
    // SAFETY: the lookup as it was, with its arguments.
    let original: extern "system" fn(usize, u32, u8) -> i32 =
        unsafe { std::mem::transmute(LOOKUP_AT.load(Ordering::Relaxed)) };
    let id = GROUP_ID.load(Ordering::Relaxed);
    if selector == 6 && id >= 0 && ROUTED.load(Ordering::Relaxed) != 0 {
        return id;
    }
    original(engine, selector, flag)
}

/// The routing's selector-6 case, entered from its `je`: when the voice's
/// group (r15d) is `Pad`, the PS5's send, `0x144de7800(Pad, 2 x gain
/// (xmm6), the voice's sends (rdi), channel 0)`; then the case as it was
/// (the haptics of a flagged sound). The send uses only registers the case
/// sets before it reads them; the stack stays 16-aligned for the call.
#[unsafe(naked)]
extern "system" fn selector_6() {
    core::arch::naked_asm!(
        "cmp r15d, dword ptr [rip + {id}]",
        "jne 2f",
        "sub rsp, 0x20",
        "mov ecx, r15d",
        "vaddss xmm1, xmm6, xmm6",
        "mov r8, rdi",
        "xor r9d, r9d",
        "call qword ptr [rip + {send}]",
        "add rsp, 0x20",
        "2:",
        "jmp qword ptr [rip + {case}]",
        id = sym GROUP_ID,
        send = sym SEND_AT,
        case = sym CASE_AT,
    )
}

/// Whether selector 6 goes to `Pad` now, and the report's audio fields: set
/// by the player while it plays the pad's USB audio (the speaker's
/// channel), cleared when it stops.
pub fn route(on: bool) {
    WANTED.store(on, Ordering::Release);
    apply();
}

/// Whether Windows' default output is headphones: the speaker is then left out.
static HEADPHONES: AtomicBool = AtomicBool::new(false);

/// Windows' default output, as the output watcher sees it each second; logged when it changes.
pub fn headphones(on: bool, name: &str) {
    if HEADPHONES.swap(on, Ordering::AcqRel) != on || !OUTPUT_SEEN.swap(true, Ordering::AcqRel) {
        if on {
            crate::log!("speaker: Windows plays on headphones ({name}); calls and the radio stay in them, not on the pad");
        } else {
            crate::log!("speaker: Windows plays on {name}; calls and the radio go to the pad's speaker");
        }
        apply();
    }
}
static OUTPUT_SEEN: AtomicBool = AtomicBool::new(false);

/// Routes selector 6 to `Pad` once it is both wanted and made, and Windows does not play on headphones.
fn apply() {
    let on = WANTED.load(Ordering::Acquire)
        && !HEADPHONES.load(Ordering::Acquire)
        && INSTALLED.load(Ordering::Acquire)
        && GROUP_ID.load(Ordering::Acquire) >= 0;
    if ROUTED.swap(u32::from(on), Ordering::AcqRel) != u32::from(on) {
        if on {
            crate::log!("speaker: selector 6 (phone, calls, radio) on the pad's speaker, as on the PS5");
        } else {
            lock(&RING).clear();
        }
        crate::pad::speaker(on);
    }
}

/// Whether the speaker is playing (the report then carries its fields).
pub fn routed() -> bool {
    ROUTED.load(Ordering::Relaxed) != 0
}

/// At the mixer's output step: whether `group` is `Pad`.
pub fn is_pad(group: usize) -> bool {
    group != 0 && GROUP.load(Ordering::Relaxed) == group
}

/// Copies `Pad`'s frame (channel 1, clamped as the PS5 clamps it) into the
/// ring, while routed.
///
/// # Safety
/// `group` is `Pad`, in its output step.
pub unsafe fn take(group: usize) {
    if !routed() {
        return;
    }
    // SAFETY: the group's first channel buffer, of FRAME floats.
    unsafe {
        if *((group + GROUP_CHANNELS) as *const u32) == 0 {
            return;
        }
        let samples = *((group + GROUP_BUFFERS) as *const *const f32);
        if samples.is_null() {
            return;
        }
        let samples = std::slice::from_raw_parts(samples, FRAME);
        let mut ring = lock(&RING);
        if ring.is_empty() && samples.iter().all(|&s| s == 0.0) {
            return;
        }
        let volume = f32::from_bits(VOLUME.load(Ordering::Relaxed));
        ring.extend(samples.iter().map(|&s| if s.is_finite() { (s * volume).clamp(-1.0, 1.0) } else { 0.0 }));
        let over = ring.len().saturating_sub(BACKLOG);
        if over > 0 {
            ring.drain(..over);
        }
    }
}

/// Fills `out` from the oldest samples, as far as there are: how many.
pub fn drain_into(out: &mut [f32]) -> usize {
    let mut ring = lock(&RING);
    let n = out.len().min(ring.len());
    for (slot, s) in out.iter_mut().zip(ring.drain(..n)) {
        *slot = s;
    }
    n
}

/// Drops what waits.
pub fn clear() {
    lock(&RING).clear();
}

/// Samples waiting.
pub fn queued() -> usize {
    lock(&RING).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

    /// The tests that set the module's statics run one at a time.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    #[test]
    fn the_sites_line_up() {
        // The calls' displacements name the functions they call.
        let target = |site: usize, bytes: &[u8]| {
            (site + 5).wrapping_add_signed(i32::from_le_bytes(bytes[1..5].try_into().unwrap()) as isize)
        };
        assert_eq!(target(MAKERS_CALL, &MAKERS_CALL_BYTES), PAD_HAPTICS_MAKER);
        assert_eq!(target(MAKER_END, &MAKER_END_BYTES), REGISTER_GROUP);
        assert_eq!(target(LOOKUP_CALL, &LOOKUP_CALL_BYTES), LOOKUP);
        let je = (SELECTOR_6 + 6).wrapping_add_signed(i32::from_le_bytes(SELECTOR_6_BYTES[2..].try_into().unwrap()) as isize);
        assert_eq!(je, SELECTOR_6_CASE);
    }

    #[test]
    fn group_indices_as_the_title_counts_them() {
        assert_eq!(index(0x1000 + 3 * GROUP_SIZE, 0x1000), Some(3));
        assert_eq!(index(0x1000, 0x1000), Some(0));
        assert_eq!(index(0x1001, 0x1000), None);
        assert_eq!(index(0x800, 0x1000), None);
        assert_eq!(index(0x1000, 0), None);
    }

    #[test]
    fn the_fallback_stub_fits_a_slot_and_picks_the_selector() {
        let code = fallback_stub();
        assert!(code.len() <= 48);
        assert_eq!(code[..2], [0x50, 0x9c]);
        assert_eq!(code[code.len() - 3..], [0x9d, 0x58, 0xc3]);
        // `je` skips exactly the `mov edi, 6`.
        let je = code.iter().position(|&b| b == 0x74).unwrap();
        assert_eq!(code[je + 1], 5);
        assert_eq!(code[je + 2..je + 7], [0xbf, 0x06, 0, 0, 0]);
    }

    #[test]
    fn routed_once_wanted_and_made() {
        let _one = lock(&ONE_AT_A_TIME);
        // The player starts, and asks, before the title's audio set-up has
        // made `Pad` (1.6 s before, over Bluetooth): routed once it is made.
        INSTALLED.store(true, Ordering::Release);
        route(true);
        assert!(!routed());
        // The police radio's hook, on the title's store in a function of
        // our own: `push r12; mov r12, rcx; mov eax, edx; <store>; pop r12;
        // ret`.
        let code = [&[0x41, 0x54, 0x49, 0x89, 0xcc, 0x89, 0xd0][..], &RADIO_STORE_BYTES, &[0x41, 0x5c, 0xc3]].concat();
        // SAFETY: a new page of ours, never freed; the code is whole.
        let store: extern "system" fn(*mut u8, u32) = unsafe {
            let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast::<u8>(), code.len());
            place_radio(page as usize + 7, &RADIO_STORE_BYTES).expect("the radio's hook");
            std::mem::transmute(page)
        };
        // The mix group is stored as before; the route is 6 only while routed.
        let radio = || {
            let mut start = [0u8; 0x400];
            store(start.as_mut_ptr(), 0x1234);
            assert_eq!(start[0x382..0x384], 0x1234u16.to_le_bytes());
            start[0x394]
        };
        assert_eq!(radio(), 0);

        group_made(0x1000, 3);
        assert!(routed());
        assert_eq!(radio(), 6);
        route(false);
        assert!(!routed());
        assert_eq!(radio(), 0);
        group_made(0x1000, 3);
        assert!(!routed(), "nothing plays: stays on the television");
        INSTALLED.store(false, Ordering::Release);
        GROUP.store(0, Ordering::Release);
        GROUP_ID.store(-1, Ordering::Release);
    }

    #[test]
    fn ours_go_in_place_of_larp_more_betters_hooks() {
        let _one = lock(&ONE_AT_A_TIME);
        // An image of our own with the title's code at the sites.
        // SAFETY: new pages of ours, never freed; every write is inside them.
        let base = unsafe { VirtualAlloc(std::ptr::null(), MAKER_END + 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as usize;
        assert_ne!(base, 0);
        let put = |rva: usize, bytes: &[u8]| unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + rva) as *mut u8, bytes.len()) };
        let rel = |next: usize, to: usize| (i32::try_from(to as i64 - next as i64).unwrap()).to_le_bytes();
        put(MAKERS_CALL, &MAKERS_CALL_BYTES);
        put(LOOKUP_CALL, &LOOKUP_CALL_BYTES);
        put(SEND, &SEND_ENTRY);
        put(FALLBACK, &FALLBACK_BYTES);
        put(FALLBACK + 5, &FALLBACK_JUMP);
        put(SELECTOR_6, &SELECTOR_6_BYTES);
        put(MAKER_END, &MAKER_END_BYTES);
        // The store in a function of our own, as in the test above.
        put(RADIO_STORE - 7, &[&[0x41, 0x54, 0x49, 0x89, 0xcc, 0x89, 0xd0][..], &RADIO_STORE_BYTES, &[0x41, 0x5c, 0xc3]].concat());
        assert_eq!(crate::hook::target(base + FALLBACK + 10, &FALLBACK_JUMP[1..]), base + ROUTING);
        assert!(layers(base).is_none(), "the title's own code is not a layer's");

        // larp-more-better's hooks, as its `hook_pad_speaker` writes them
        // (0.6.3's source; 0.7.0-hotfix2 writes the same): its stubs in one
        // page (here inside the image, to be in a jump's reach), the fallback
        // a `jmp` to `mov edi, [selector]; jmp [the routing]`, the `je`
        // re-aimed, the radio's store a `jmp` and a four-byte no-op, the end
        // of `PadHaptics`' maker a `jmp` to the page's first stub.
        const STUBS: usize = 0x10_0000;
        let (rewrite, slot, radio_stub, select) = (STUBS + 32, STUBS + 64, STUBS + 96, STUBS + 240);
        put(rewrite, &[0x8b, 0x3d, 0x1a, 0, 0, 0, 0xff, 0x25, 0, 0, 0, 0]);
        put(rewrite + 12, &((base + ROUTING) as u64).to_le_bytes());
        put(slot, &2u32.to_le_bytes());
        put(FALLBACK, &[&[0xe9][..], &rel(base + FALLBACK + 5, base + rewrite)].concat());
        put(SELECTOR_6, &[&[0x0f, 0x84][..], &rel(base + SELECTOR_6 + 6, base + select)].concat());
        put(RADIO_STORE, &[&[0xe9][..], &rel(base + RADIO_STORE + 5, base + radio_stub), &[0x0f, 0x1f, 0x40, 0x00]].concat());
        let its_maker = [&[0xe9][..], &rel(base + MAKER_END + 5, base + STUBS)].concat();
        put(MAKER_END, &its_maker);
        // Its radio stub: the title's store, then back.
        put(radio_stub, &[&RADIO_STORE_BYTES[..], &crate::hook::jump(base + RADIO_STORE + 9)].concat());

        // The routing's fallback, run: `push rdi; jmp fallback`, and where
        // the title's jump lands `mov eax, edi; pop rdi; ret`.
        put(ROUTING, &[0x89, 0xf8, 0x5f, 0xc3]);
        let enter = STUBS + 0x800;
        put(enter, &[&[0x57, 0xe9][..], &rel(base + enter + 6, base + FALLBACK)].concat());
        // SAFETY: the code just written; it keeps rdi and the stack.
        let fallback: extern "win64" fn() -> u32 = unsafe { std::mem::transmute(base + enter) };
        // SAFETY: the store's function, as in the test above.
        let store: extern "win64" fn(*mut u8, u32) = unsafe { std::mem::transmute(base + RADIO_STORE - 7) };
        let radio = || {
            let mut start = [0u8; 0x400];
            store(start.as_mut_ptr(), 0x1234);
            assert_eq!(start[0x382..0x384], 0x1234u16.to_le_bytes());
            start[0x394]
        };
        assert_eq!(fallback(), 2, "the layer's hook, its speaker not playing");
        put(slot, &6u32.to_le_bytes());
        assert_eq!(fallback(), 6, "the layer's hook, its speaker playing");
        assert_eq!(radio(), 0);

        let found = layers(base).expect("larp-more-better's hooks are known");
        assert_eq!(found.page, base + STUBS);
        assert!(layers_radio(base + RADIO_STORE, found.page).is_some());
        assert!(layers_radio(base + RADIO_STORE, found.page + 0x1000).is_none(), "a jump to somewhere else is not its");
        // A jump at the fallback to other code than its stub is not known.
        put(rewrite, &[0x8b, 0x3d, 0x1b]);
        assert!(layers(base).is_none());
        assert!(unsafe { install(base) }.is_err(), "and nothing is placed over it");
        assert_eq!(crate::hook::peek(base + MAKERS_CALL), Some(MAKERS_CALL_BYTES), "all or none");
        assert_eq!(&crate::hook::peek::<5>(base + MAKER_END).unwrap()[..], &its_maker[..]);
        put(rewrite, &[0x8b, 0x3d, 0x1a]);

        // SAFETY: the image above; nothing runs in it but this test.
        unsafe { install(base) }.expect("placed over the layer's hooks");
        // Ours decides now, whatever the layer's selector says.
        assert_eq!(fallback(), 2);
        assert_eq!(radio(), 0);
        ROUTED.store(1, Ordering::Release);
        assert_eq!(fallback(), 6);
        assert_eq!(radio(), 6);
        ROUTED.store(0, Ordering::Release);
        put(slot, &2u32.to_le_bytes());
        assert_eq!(fallback(), 2);
        // The sites: a call to our stub with the title's jump behind it, the
        // `je` to ours (or to a relay to it), the radio a jump over all nine.
        let now: [u8; 10] = crate::hook::peek(base + FALLBACK).unwrap();
        assert_eq!((now[0], &now[5..]), (0xe8, &FALLBACK_JUMP[..]));
        let je: [u8; 6] = crate::hook::peek(base + SELECTOR_6).unwrap();
        assert_eq!(je[..2], [0x0f, 0x84]);
        let to = crate::hook::target(base + SELECTOR_6 + 6, &je[2..]);
        let ours = selector_6 as *const () as usize;
        assert!(to == ours || crate::hook::peek(to) == Some(crate::hook::jump(ours)));
        let jump: [u8; 9] = crate::hook::peek(base + RADIO_STORE).unwrap();
        assert_eq!((jump[0], &jump[5..]), (0xe9, &[0xcc; 4][..]));
        // The maker ends as the title's, so the layer makes no `Pad` of its
        // own; a jump there to anywhere else is not the layer's.
        assert_eq!(crate::hook::peek(base + MAKER_END), Some(MAKER_END_BYTES));
        assert_eq!(layers_maker(base + MAKER_END, found.page), Ok(false));
        // Ours are neither the title's code nor the layer's: not placed twice.
        assert!(layers(base).is_none());
        assert!(unsafe { install(base) }.is_err());

        INSTALLED.store(false, Ordering::Release);
        BASE.store(0, Ordering::Release);
    }
}
