//! The game is told when its controller goes away, as a console tells it.
//!
//! On a console GTA VI pauses with its "controller disconnected" screen when the pad it is played with goes. Under
//! larp's layers it never does, because they keep a gamepad in front of the game at all times: VODKA gives the game
//! one gamepad that is "connected from the start to the end" (its `gameinput.rs`), and larp-more-better answers a
//! pad's leaving, in the same poll, with a stand-in gamepad for the keyboard. That suits a PC, where the keyboard
//! plays through that gamepad, and not a pad that was switched off under a game left running.
//!
//! With `report_disconnect` the mod stands between the game and the layer's GameInput (the Xbox input API the game
//! is written for; its objects are laid out as the public `GameInput.h` has them), and while the last DualSense is
//! gone the game has no gamepad:
//!
//! - the game's one import from `gameinput.dll`, `GameInputCreate`, is answered by [`create`], which asks the
//!   layer and puts our methods over seven of the input object's (the object stays the layer's);
//! - the game's device callbacks are registered with the layer as ours ([`on_device`]), which pass the layer's
//!   news on, so the mod knows the game's callbacks, its devices and what it was told of each ([`Book`]);
//! - [`hold`]: every gamepad the game has is reported disconnected to it, as the layer itself would report one
//!   (status 0 after connected); until [`release`] the layer's news of gamepads is kept back, readings of a
//!   gamepad fail and its status reads as a disconnected device's do (the devices the game hears of get our status
//!   method over theirs), and the keyboard is left alone;
//! - [`release`]: the gamepads the layer has by then are reported connected.
//!
//! `pad` holds when its last DualSense is gone and releases when one is back, or when anything is pressed on the
//! gamepad the layer has ([`touched`]: its keyboard stand-in, another pad), so the game is never left without
//! input.
//!
//! What the game does with a disconnected gamepad is its own: this was written without seeing that code, from the
//! layers' sources (VODKA v0.7.7, larp-more-better v0.6.3) and the API's documentation. Tried in the game, it
//! pauses with its own screen, as on a console.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
    PAGE_READWRITE, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::hook;

/// GameInput's gamepad kind, its "connected" status bit and the two errors of a reading, as documented.
const GAMEPAD: u32 = 0x4_0000;
const CONNECTED: u32 = 0x1;
const DEVICE_DISCONNECTED: i32 = 0x838A_0001_u32 as i32;
const READING_NOT_FOUND: i32 = 0x838A_0003_u32 as i32;

/// `IGameInput`: how many methods it has, and the ones used here.
const METHODS: usize = 22;
const TIMESTAMP: usize = 3;
const CURRENT: usize = 4;
const NEXT: usize = 5;
const PREVIOUS: usize = 6;
const TEMPORAL: usize = 7;
const REGISTER_DEVICE: usize = 9;
const STOP: usize = 12;
const UNREGISTER: usize = 13;
/// `IGameInputDevice`: how many methods it has, `GetDeviceInfo` with `supportedInput` in what it returns, and
/// `GetDeviceStatus`.
const DEVICE_METHODS: usize = 21;
const DEVICE_INFO: usize = 3;
const SUPPORTED_INPUT: usize = 0x68;
const DEVICE_STATUS: usize = 4;
/// `IGameInputReading::Release` and `GetGamepadState`.
const READING_RELEASE: usize = 2;
const READING_GAMEPAD: usize = 22;

/// A device as one of the game's callbacks knows it: what the layer last said of it, and what the game was told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Known {
    key: usize,
    device: usize,
    pad: bool,
    layer: u32,
    game: u32,
}

/// News for the game: its callback `key`, about `device`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tell {
    pub key: usize,
    pub device: usize,
    pub current: u32,
    pub previous: u32,
}

/// What the game knows of its devices, callback by callback, and whether its gamepads are kept back.
#[derive(Default)]
pub struct Book {
    known: Vec<Known>,
    held: bool,
}

impl Book {
    pub const fn new() -> Book {
        Book { known: Vec::new(), held: false }
    }

    /// News of the layer's for callback `key`: what of it goes on to the game. A gamepad's is kept while they are
    /// held back.
    pub fn event(&mut self, key: usize, device: usize, pad: bool, current: u32, previous: u32) -> Option<Tell> {
        let at = match self.known.iter().position(|k| k.key == key && k.device == device) {
            Some(at) => at,
            None => {
                self.known.push(Known { key, device, pad, layer: 0, game: 0 });
                self.known.len() - 1
            }
        };
        let known = &mut self.known[at];
        known.layer = current;
        if self.held && known.pad {
            return None;
        }
        known.game = current;
        Some(Tell { key, device, current, previous })
    }

    /// The gamepads are held back from now: each one the game has as connected is to be reported disconnected.
    pub fn hold(&mut self) -> Vec<Tell> {
        self.held = true;
        let gone = |k: &mut Known| {
            let tell = Tell { key: k.key, device: k.device, current: 0, previous: k.game };
            k.game = 0;
            tell
        };
        self.known.iter_mut().filter(|k| k.pad && k.game & CONNECTED != 0).map(gone).collect()
    }

    /// They are the game's again: each one the layer has as connected and the game does not is to be reported.
    pub fn release(&mut self) -> Vec<Tell> {
        self.held = false;
        let back = |k: &mut Known| {
            let tell = Tell { key: k.key, device: k.device, current: k.layer, previous: k.game };
            k.game = k.layer;
            tell
        };
        self.known.iter_mut().filter(|k| k.pad && k.layer & CONNECTED != 0 && k.game & CONNECTED == 0).map(back).collect()
    }

    /// The game took callback `key` back.
    pub fn forget(&mut self, key: usize) {
        self.known.retain(|k| k.key != key);
    }

    /// Whether `device` is a gamepad, if it was ever in the news.
    pub fn pad(&self, device: usize) -> Option<bool> {
        self.known.iter().find(|k| k.device == device).map(|k| k.pad)
    }
}

/// A reading of `kind` from a device (`pad`: whether it is a gamepad; `None`: from any) while the gamepads are
/// `held` back: the kinds left to ask the layer for, or the error a console gives for a disconnected gamepad.
fn kept(held: bool, kind: u32, pad: Option<bool>) -> Result<u32, i32> {
    match pad {
        _ if !held => Ok(kind),
        Some(true) => Err(DEVICE_DISCONNECTED),
        Some(false) => Ok(kind),
        None if kind & !GAMEPAD == 0 => Err(READING_NOT_FOUND),
        None => Ok(kind & !GAMEPAD),
    }
}

/// Whether a gamepad state shows the pad in use: a button, a trigger pulled a quarter, a stick pushed half way.
fn pressed(buttons: u32, axes: &[f32; 6]) -> bool {
    buttons != 0 || axes[..2].iter().any(|&pull| pull > 0.25) || axes[2..].iter().any(|&push| push.abs() > 0.5)
}

/// The slot of an image that holds its import of `GameInputCreate` (ordinal 1 of `gameinput.dll`), as an offset
/// from the image's base. `read(offset, length)` reads the image as it is mapped.
///
/// A layer loads the game as a library of its own making, whose import directory is moved onto the terminator of
/// the import descriptors, so that Windows binds nothing and the layer binds every slot itself (larp's
/// `prepare.rs`). The descriptors are still there, in front of the terminator, and are read backwards from it; an
/// image whose directory is as the linker left it is read forwards.
pub fn import_slot(read: &dyn Fn(usize, usize) -> Option<Vec<u8>>) -> hook::Result<usize> {
    let word = |at: usize| read(at, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let header = || {
        let nt = word(0x3C).filter(|_| read(0, 2).as_deref() == Some(&b"MZ"[..]))?;
        let optional = nt + 24;
        (read(nt, 4)? == b"PE\0\0" && read(optional, 2)? == [0x0B, 0x02] && word(optional + 0x6C)? >= 2)
            .then(|| Some((word(optional + 0x38)?, word(optional + 0x70 + 8)?)))?
    };
    let (size, directory) = header().ok_or("the game's image has no header to read its imports from")?;
    // An import descriptor: its library's name, its lookup table and its slots.
    let descriptor = |at: usize| {
        let (lookup, name, slots) = (word(at)?, word(at + 12)?, word(at + 16)?);
        if name == 0 || name >= size || slots == 0 || slots >= size || lookup >= size {
            return None;
        }
        let text = read(name, 64.min(size - name))?;
        let text = &text[..text.iter().position(|&b| b == 0)?];
        (!text.is_empty() && text.iter().all(u8::is_ascii_graphic))
            .then(|| (String::from_utf8_lossy(text).to_ascii_lowercase(), lookup, slots))
    };
    let forwards = (0..4096).map(|i| directory + 20 * i).map_while(|at| descriptor(at));
    let backwards = (1..4096).map_while(|i| directory.checked_sub(20 * i)).map_while(|at| descriptor(at));
    let (_, lookup, slots) = forwards
        .chain(backwards)
        .find(|(name, ..)| name == "gameinput.dll")
        .ok_or("the game's image imports nothing from gameinput.dll")?;
    // Its imports: by ordinal 1 (as titles import it) or by name.
    let wanted = |entry: u64| {
        entry == 1 << 63 | 1
            || entry >> 63 == 0 && read(entry as usize + 2, 16).is_some_and(|name| name == b"GameInputCreate\0")
    };
    for i in 0..256 {
        let at = if lookup != 0 { lookup } else { slots } + 8 * i;
        let entry = read(at, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default())).unwrap_or(0);
        if entry == 0 {
            break;
        }
        // Without a lookup table the slots are all there is, and bound they name nothing: the first is taken.
        if lookup == 0 || wanted(entry) {
            return Ok(slots + 8 * i);
        }
    }
    Err("the game's import from gameinput.dll is not GameInputCreate".into())
}

/// One device callback of the game's, registered with the layer as ours.
struct Record {
    callback: usize,
    context: usize,
    token: AtomicU64,
    live: AtomicBool,
}

impl Record {
    fn key(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }
}

type Create = extern "system" fn(*mut usize) -> i32;
type Timestamp = extern "system" fn(usize) -> u64;
type Reading = extern "system" fn(usize, u32, usize, *mut usize) -> i32;
type Relative = extern "system" fn(usize, usize, u32, usize, *mut usize) -> i32;
type Temporal = extern "system" fn(usize, u64, usize, *mut usize) -> i32;
type DeviceCallback = extern "system" fn(u64, usize, usize, u64, u32, u32);
type Register = extern "system" fn(usize, usize, u32, u32, u32, usize, usize, *mut u64) -> i32;

/// The layer's `GameInputCreate`, its input object once the game asked for it, and that object's own methods.
static THEIR_CREATE: AtomicUsize = AtomicUsize::new(0);
static OBJECT: AtomicUsize = AtomicUsize::new(0);
static THEIRS: [AtomicUsize; METHODS] = [const { AtomicUsize::new(0) }; METHODS];
/// The methods the game calls from then on: the layer's, with ours over seven of them. An array of addresses, as
/// the game reads it.
static OURS: [AtomicUsize; METHODS] = [const { AtomicUsize::new(0) }; METHODS];
/// The same for the layer's devices, which share one table of methods (at `THEIR_DEVICES`): theirs, and ours with
/// the status over it.
static THEIR_DEVICES: AtomicUsize = AtomicUsize::new(0);
static THEIR_DEVICE: [AtomicUsize; DEVICE_METHODS] = [const { AtomicUsize::new(0) }; DEVICE_METHODS];
static OUR_DEVICE: [AtomicUsize; DEVICE_METHODS] = [const { AtomicUsize::new(0) }; DEVICE_METHODS];
static BOOK: Mutex<Book> = Mutex::new(Book::new());
/// As the book's `held`, for the readings, which ask on every frame.
static HELD: AtomicBool = AtomicBool::new(false);
static RECORDS: Mutex<Vec<&'static Record>> = Mutex::new(Vec::new());

fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

fn records() -> MutexGuard<'static, Vec<&'static Record>> {
    RECORDS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The layer's own method `method` of its input object.
fn theirs<T>(method: usize) -> T {
    let address = THEIRS[method].load(Ordering::Acquire);
    assert!(size_of::<T>() == size_of::<usize>() && address != 0);
    // SAFETY: `T` is the type of that method (each caller names it as `GameInput.h` has it); set by `adopt`
    // before the game has the object.
    unsafe { std::mem::transmute_copy(&address) }
}

/// Method `method` of the object at `object`, which begins with the address of its methods.
///
/// # Safety
/// `object` is an object of the layer's and `T` the type of that method.
unsafe fn method<T>(object: usize, method: usize) -> T {
    // SAFETY: the caller's.
    unsafe {
        let methods = *(object as *const *const usize);
        std::mem::transmute_copy(&*methods.add(method))
    }
}

/// Whether `device` (one of the layer's) is a gamepad: as it was in the news, or else as it says itself.
fn is_pad(device: usize) -> bool {
    if device == 0 {
        return false;
    }
    if let Some(pad) = book().pad(device) {
        return pad;
    }
    // SAFETY: a device the layer handed out; `GetDeviceInfo` returns its description, which lives as long as it.
    unsafe {
        let info = method::<extern "system" fn(usize) -> *const u8>(device, DEVICE_INFO)(device);
        !info.is_null() && info.add(SUPPORTED_INPUT).cast::<u32>().read_unaligned() & GAMEPAD != 0
    }
}

/// A device's status: a gamepad's is "not connected" while they are held back.
extern "system" fn device_status(this: usize) -> u32 {
    if HELD.load(Ordering::Acquire) && is_pad(this) {
        return 0;
    }
    let address = THEIR_DEVICE[DEVICE_STATUS].load(Ordering::Acquire);
    // SAFETY: the layer's own method, read by `adopt_device` before this one stood over it.
    let status: extern "system" fn(usize) -> u32 = unsafe { std::mem::transmute(address) };
    status(this)
}

/// Puts our status method over a device of the layer's the game hears of. A device whose methods are not the ones
/// first seen is left as it is.
fn adopt_device(device: usize) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let ours = OUR_DEVICE.as_ptr() as usize;
    let Some(theirs) = hook::peek::<8>(device).map(usize::from_le_bytes).filter(|&theirs| theirs != ours) else { return };
    if THEIR_DEVICES.load(Ordering::Acquire) == 0 {
        let Some(methods) = hook::peek::<{ DEVICE_METHODS * 8 }>(theirs) else { return };
        for (i, method) in methods.chunks_exact(8).enumerate() {
            let method = usize::from_le_bytes(method.try_into().unwrap_or_default());
            THEIR_DEVICE[i].store(method, Ordering::Release);
            OUR_DEVICE[i].store(if i == DEVICE_STATUS { device_status as *const () as usize } else { method }, Ordering::Release);
        }
        THEIR_DEVICES.store(theirs, Ordering::Release);
    }
    if THEIR_DEVICES.load(Ordering::Acquire) == theirs {
        let _ = hook::patch(device, &theirs.to_le_bytes(), &ours.to_le_bytes());
    }
}

fn fail(out: *mut usize, error: i32) -> i32 {
    if !out.is_null() {
        // SAFETY: checked; the game passes room for a pointer.
        unsafe { out.write(0) };
    }
    error
}

fn held_for(device: usize) -> Option<bool> {
    (device != 0).then(|| is_pad(device))
}

extern "system" fn current_reading(this: usize, kind: u32, device: usize, out: *mut usize) -> i32 {
    let held = HELD.load(Ordering::Acquire);
    match kept(held, kind, if held { held_for(device) } else { None }) {
        Ok(kind) => theirs::<Reading>(CURRENT)(this, kind, device, out),
        Err(error) => fail(out, error),
    }
}

fn relative(which: usize, this: usize, reference: usize, kind: u32, device: usize, out: *mut usize) -> i32 {
    let held = HELD.load(Ordering::Acquire);
    match kept(held, kind, if held { held_for(device) } else { None }) {
        Ok(kind) => theirs::<Relative>(which)(this, reference, kind, device, out),
        Err(error) => fail(out, error),
    }
}

extern "system" fn next_reading(this: usize, reference: usize, kind: u32, device: usize, out: *mut usize) -> i32 {
    relative(NEXT, this, reference, kind, device, out)
}

extern "system" fn previous_reading(this: usize, reference: usize, kind: u32, device: usize, out: *mut usize) -> i32 {
    relative(PREVIOUS, this, reference, kind, device, out)
}

extern "system" fn temporal_reading(this: usize, time: u64, device: usize, out: *mut usize) -> i32 {
    if HELD.load(Ordering::Acquire) && is_pad(device) {
        return fail(out, DEVICE_DISCONNECTED);
    }
    theirs::<Temporal>(TEMPORAL)(this, time, device, out)
}

/// The layer's news of a device, for the game's callback behind `context`: passed on, unless it is a gamepad's
/// while they are held back.
extern "system" fn on_device(token: u64, context: usize, device: usize, timestamp: u64, current: u32, previous: u32) {
    // SAFETY: the context `register_device` gave the layer: a record, which is never freed.
    let record = unsafe { &*(context as *const Record) };
    record.token.store(token, Ordering::Release);
    adopt_device(device);
    let pad = is_pad(device);
    let tell = book().event(record.key(), device, pad, current, previous);
    crate::log!(
        "controller disconnect: the layer's {} {device:#x}: status {previous:#x} -> {current:#x}{}",
        if pad { "gamepad" } else { "device" },
        if tell.is_some() { "" } else { " (kept from the game)" }
    );
    if let Some(tell) = tell
        && record.live.load(Ordering::Acquire)
    {
        // SAFETY: the game's callback and context, as it registered them; called as the layer would have.
        let callback: DeviceCallback = unsafe { std::mem::transmute(record.callback) };
        callback(token, record.context, device, timestamp, tell.current, tell.previous);
    }
}

extern "system" fn register_device(
    this: usize,
    device: usize,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: usize,
    callback: usize,
    out: *mut u64,
) -> i32 {
    let register: Register = theirs(REGISTER_DEVICE);
    if callback == 0 {
        return register(this, device, kind, status, enumeration, context, callback, out);
    }
    // Never freed: the layer may call it after the game took the callback back.
    let record: &'static Record =
        Box::leak(Box::new(Record { callback, context, token: AtomicU64::new(0), live: AtomicBool::new(true) }));
    records().push(record);
    crate::log!("controller disconnect: the game asks for news of devices (kinds {kind:#x}, status {status:#x})");
    // The layer reports the devices that are there before it returns, through `on_device`.
    let result = register(this, device, kind, status, enumeration, record.key(), on_device as *const () as usize, out);
    if result < 0 {
        record.live.store(false, Ordering::Release);
    } else if !out.is_null() {
        // SAFETY: checked; the layer wrote the callback's token there.
        record.token.store(unsafe { out.read() }, Ordering::Release);
    }
    result
}

/// The game takes the callback with `token` back: it is not called again, and its devices are forgotten.
fn retire(token: u64) {
    for record in records().iter().filter(|r| r.token.load(Ordering::Acquire) == token) {
        record.live.store(false, Ordering::Release);
        book().forget(record.key());
    }
}

extern "system" fn stop_callback(this: usize, token: u64) {
    retire(token);
    theirs::<extern "system" fn(usize, u64)>(STOP)(this, token);
}

extern "system" fn unregister_callback(this: usize, token: u64, timeout: u64) -> bool {
    retire(token);
    theirs::<extern "system" fn(usize, u64, u64) -> bool>(UNREGISTER)(this, token, timeout)
}

/// Puts our methods over the layer's input object, once, before the game has it.
fn adopt(object: usize) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let ours = OURS.as_ptr() as usize;
    let Some(theirs) = hook::peek::<8>(object).map(usize::from_le_bytes) else { return };
    if theirs == ours || OBJECT.load(Ordering::Acquire) != 0 {
        return;
    }
    let Some(methods) = hook::peek::<{ METHODS * 8 }>(theirs) else {
        crate::log!("controller disconnect: the input object's methods cannot be read; the game is not told");
        return;
    };
    for (i, method) in methods.chunks_exact(8).enumerate() {
        let method = usize::from_le_bytes(method.try_into().unwrap_or_default());
        THEIRS[i].store(method, Ordering::Release);
        OURS[i].store(method, Ordering::Release);
    }
    for (i, method) in [
        (CURRENT, current_reading as *const () as usize),
        (NEXT, next_reading as *const () as usize),
        (PREVIOUS, previous_reading as *const () as usize),
        (TEMPORAL, temporal_reading as *const () as usize),
        (REGISTER_DEVICE, register_device as *const () as usize),
        (STOP, stop_callback as *const () as usize),
        (UNREGISTER, unregister_callback as *const () as usize),
    ] {
        OURS[i].store(method, Ordering::Release);
    }
    match hook::patch(object, &theirs.to_le_bytes(), &ours.to_le_bytes()) {
        Ok(()) => {
            OBJECT.store(object, Ordering::Release);
            crate::log!("controller disconnect: the game's input object is in hand");
        }
        Err(_) => crate::log!("controller disconnect: the input object cannot be written to; the game is not told"),
    }
}

/// `GameInputCreate`, as the game imports it: the layer's answer, with our methods over its object.
extern "system" fn create(out: *mut usize) -> i32 {
    // SAFETY: the layer's function, which stood in the game's import slot (`install`).
    let theirs: Create = unsafe { std::mem::transmute(THEIR_CREATE.load(Ordering::Acquire)) };
    let result = theirs(out);
    if result >= 0 && !out.is_null() {
        // SAFETY: checked; the layer wrote its object's address there.
        match unsafe { out.read() } {
            0 => {}
            object => adopt(object),
        }
    }
    result
}

/// `length` bytes at `at`, if they can be read.
fn read(at: usize, length: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0u8; length];
    // SAFETY: our own process, into a buffer of that length; memory that is not there fails the call.
    let read = unsafe {
        ReadProcessMemory(GetCurrentProcess(), at as *const _, bytes.as_mut_ptr().cast(), length, std::ptr::null_mut())
    };
    (read != 0).then_some(bytes)
}

/// Whether `address` is in code that is there.
fn code(address: usize) -> bool {
    // SAFETY: a plain query into a structure of ours; an address that is no memory fails it.
    unsafe {
        let mut region: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(address as *const _, &mut region, size_of::<MEMORY_BASIC_INFORMATION>()) != 0
            && region.State == MEM_COMMIT
            && region.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
    }
}

/// Puts `new` into the slot at `slot` if it still holds `old`.
fn set(slot: usize, old: usize, new: usize) -> hook::Result<bool> {
    // SAFETY: a slot of the mapped image, eight bytes on one page, made writable for the exchange and put back.
    unsafe {
        let mut before = 0;
        if VirtualProtect(slot as *const _, 8, PAGE_READWRITE, &mut before) == 0 {
            return Err(format!("the import slot {slot:#x} cannot be made writable"));
        }
        let swapped = AtomicUsize::from_ptr(slot as *mut usize).compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire).is_ok();
        VirtualProtect(slot as *const _, 8, before, &mut before);
        Ok(swapped)
    }
}

/// How long the layer is given to bind the game's imports once the image is mapped.
const BIND_WAIT: Duration = Duration::from_secs(10);

/// Answers the game's import of `GameInputCreate` with [`create`]. The slot is taken once the layer has bound it
/// (a layer that maps the game after its mods binds a moment after the image appears), and before the game runs.
pub fn install(base: usize) -> hook::Result {
    let slot = base + import_slot(&|at, length| read(base + at, length))?;
    let since = std::time::Instant::now();
    loop {
        let bound = hook::peek::<8>(slot).map(usize::from_le_bytes).ok_or("the import slot cannot be read")?;
        if bound == create as *const () as usize {
            return Err("placed already".into());
        }
        if code(bound) {
            THEIR_CREATE.store(bound, Ordering::Release);
            if set(slot, bound, create as *const () as usize)? {
                return Ok(());
            }
        } else if since.elapsed() > BIND_WAIT {
            return Err("the layer did not bind the game's import of gameinput.dll".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Whether the game's input object is in hand, so that it can be told.
pub fn ready() -> bool {
    OBJECT.load(Ordering::Acquire) != 0
}

/// Whether the gamepads are held back from the game.
pub fn held() -> bool {
    HELD.load(Ordering::Acquire)
}

/// Calls the game's callbacks with `tells`, as the layer calls them (not under a lock of ours: they call back).
fn tell(tells: Vec<Tell>) -> usize {
    let (records, object) = (records().clone(), OBJECT.load(Ordering::Acquire));
    let now = if object != 0 && !tells.is_empty() { theirs::<Timestamp>(TIMESTAMP)(object) } else { 0 };
    let mut told = 0;
    for tell in tells {
        let Some(record) = records.iter().find(|r| r.key() == tell.key && r.live.load(Ordering::Acquire)) else {
            continue;
        };
        // SAFETY: the game's callback and context, as it registered them; called as the layer calls it.
        let callback: DeviceCallback = unsafe { std::mem::transmute(record.callback) };
        callback(record.token.load(Ordering::Acquire), record.context, tell.device, now, tell.current, tell.previous);
        told += 1;
    }
    told
}

/// The game's gamepads are gone: it is told so, and they are held back. How many it was told of.
pub fn hold() -> usize {
    let tells = {
        let mut book = book();
        HELD.store(true, Ordering::Release);
        book.hold()
    };
    tell(tells)
}

/// The gamepads the layer has are the game's again. How many it was told of.
pub fn release() -> usize {
    let tells = {
        let mut book = book();
        HELD.store(false, Ordering::Release);
        book.release()
    };
    tell(tells)
}

/// Whether anything is pressed on a gamepad the layer has (its stand-in for the keyboard is one).
pub fn touched() -> bool {
    #[repr(C)]
    #[derive(Default)]
    struct State {
        buttons: u32,
        axes: [f32; 6],
    }
    let object = OBJECT.load(Ordering::Acquire);
    let mut reading = 0;
    if object == 0 || theirs::<Reading>(CURRENT)(object, GAMEPAD, 0, &mut reading) != 0 || reading == 0 {
        return false;
    }
    let mut state = State::default();
    // SAFETY: a reading the layer just gave us a reference to, which is given back.
    unsafe {
        let got = method::<extern "system" fn(usize, *mut State) -> bool>(reading, READING_GAMEPAD)(reading, &mut state);
        method::<extern "system" fn(usize) -> u32>(reading, READING_RELEASE)(reading);
        got && pressed(state.buttons, &state.axes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAD: usize = 0x1000;
    const STAND_IN: usize = 0x2000;
    const KEYS: usize = 0x3000;

    #[test]
    fn the_book_passes_news_on_until_the_gamepads_are_held_back() {
        let mut book = Book::new();
        let tell = |key, device, current, previous| Some(Tell { key, device, current, previous });
        // Two callbacks hear of the pad, one of them of the keyboard too.
        assert_eq!(book.event(1, PAD, true, 3, 0), tell(1, PAD, 3, 0));
        assert_eq!(book.event(1, KEYS, false, 3, 0), tell(1, KEYS, 3, 0));
        assert_eq!(book.event(2, PAD, true, 3, 0), tell(2, PAD, 3, 0));
        assert_eq!((book.pad(PAD), book.pad(KEYS), book.pad(STAND_IN)), (Some(true), Some(false), None));
        // Held back: both callbacks hear the pad is gone, nobody hears of the keyboard.
        assert_eq!(book.hold(), [Tell { key: 1, device: PAD, current: 0, previous: 3 }, Tell { key: 2, device: PAD, current: 0, previous: 3 }]);
        assert!(book.hold().is_empty(), "told once");
        // The layer's news of gamepads is kept (its own word of the pad's leaving, a stand-in arriving); the
        // keyboard's goes through.
        assert_eq!(book.event(1, PAD, true, 0, 3), None);
        assert_eq!(book.event(1, STAND_IN, true, 3, 0), None);
        assert_eq!(book.event(1, KEYS, false, 0, 3), tell(1, KEYS, 0, 3));
        // Released: the game hears of the gamepads the layer has by then, and of no other.
        assert_eq!(book.release(), [Tell { key: 2, device: PAD, current: 3, previous: 0 }, Tell { key: 1, device: STAND_IN, current: 3, previous: 0 }]);
        assert!(book.release().is_empty());
        // And news goes through again.
        assert_eq!(book.event(1, STAND_IN, true, 0, 3), tell(1, STAND_IN, 0, 3));
        assert_eq!(book.event(1, PAD, true, 3, 0), tell(1, PAD, 3, 0));
        // A callback taken back is told nothing more.
        book.forget(1);
        assert_eq!(book.hold(), [Tell { key: 2, device: PAD, current: 0, previous: 3 }]);
    }

    #[test]
    fn a_pad_that_came_back_while_held_is_reported_on_release() {
        let mut book = Book::new();
        book.event(1, PAD, true, 3, 0);
        book.hold();
        assert_eq!(book.event(1, PAD, true, 0, 3), None);
        assert_eq!(book.event(1, PAD, true, 3, 0), None);
        assert_eq!(book.release(), [Tell { key: 1, device: PAD, current: 3, previous: 0 }]);
        // A gamepad that was never connected for the game is not reported gone.
        let mut book = Book::new();
        book.event(1, PAD, true, 0, 0);
        assert!(book.hold().is_empty() && book.release().is_empty());
    }

    #[test]
    fn readings_of_gamepads_fail_only_while_held_back() {
        let keyboard = 0x10;
        for kind in [GAMEPAD, keyboard, GAMEPAD | keyboard] {
            for pad in [None, Some(true), Some(false)] {
                assert_eq!(kept(false, kind, pad), Ok(kind));
            }
        }
        assert_eq!(kept(true, GAMEPAD, Some(true)), Err(DEVICE_DISCONNECTED));
        assert_eq!(kept(true, GAMEPAD | keyboard, Some(true)), Err(DEVICE_DISCONNECTED));
        assert_eq!(kept(true, keyboard, Some(false)), Ok(keyboard));
        assert_eq!(kept(true, GAMEPAD, None), Err(READING_NOT_FOUND));
        assert_eq!(kept(true, GAMEPAD | keyboard, None), Ok(keyboard));
        assert_eq!(kept(true, keyboard, None), Ok(keyboard));
    }

    #[test]
    fn the_methods_are_where_gameinput_has_them() {
        // Offsets into the objects' method tables, as GameInput.h declares the interfaces and as the layers' own
        // tables are commented (VODKA v0.7.7 and larp-more-better v0.6.3, `gameinput.rs`: INPUT, DEVICE, READING).
        let input = [TIMESTAMP, CURRENT, NEXT, PREVIOUS, TEMPORAL, REGISTER_DEVICE, STOP, UNREGISTER];
        assert_eq!(input.map(|method| method * 8), [0x18, 0x20, 0x28, 0x30, 0x38, 0x48, 0x60, 0x68]);
        assert_eq!((METHODS * 8, READING_RELEASE * 8, READING_GAMEPAD * 8), (0xB0, 0x10, 0xB0));
        assert_eq!((DEVICE_METHODS * 8, DEVICE_INFO * 8, DEVICE_STATUS * 8), (0xA8, 0x18, 0x20));
        // `supportedInput` in GameInputDeviceInfo, behind two 32-byte device ids at 0x20, the family and the
        // capabilities; the gamepad kind and the errors as documented.
        assert_eq!(SUPPORTED_INPUT, 0x20 + 32 + 32 + 4 + 4);
        assert_eq!((GAMEPAD, CONNECTED), (0x0004_0000, 1));
        assert_eq!((DEVICE_DISCONNECTED as u32, READING_NOT_FOUND as u32), (0x838A_0001, 0x838A_0003));
    }

    #[test]
    fn a_pad_counts_as_touched_by_a_button_a_trigger_or_a_stick() {
        assert!(!pressed(0, &[0.0; 6]));
        assert!(!pressed(0, &[0.25, 0.1, 0.5, -0.5, 0.3, -0.2]), "a resting pad");
        assert!(pressed(0x4, &[0.0; 6]));
        assert!(pressed(0, &[0.0, 0.3, 0.0, 0.0, 0.0, 0.0]));
        assert!(pressed(0, &[0.0, 0.0, 0.0, -0.6, 0.0, 0.0]));
        assert!(pressed(0, &[0.0, 0.0, 0.0, 0.0, 0.9, 0.0]));
    }

    const SLOT: usize = 0x820;

    /// An image with three libraries' imports, `gameinput.dll` the `place`th of them: its header, the descriptors at
    /// 0x400, names, lookup tables and slots. `prepared`: with the import directory on the descriptors' terminator,
    /// as larp's layers load the game; `by_name`: the import named, not by ordinal.
    fn image_with(prepared: bool, by_name: bool, place: usize) -> Vec<u8> {
        let mut image = vec![0u8; 0x2000];
        let mut put = |at: usize, bytes: &[u8]| image[at..at + bytes.len()].copy_from_slice(bytes);
        let (nt, optional) = (0x80usize, 0x98usize);
        put(0, b"MZ");
        put(0x3C, &(nt as u32).to_le_bytes());
        put(nt, b"PE\0\0");
        put(optional, &[0x0B, 0x02]);
        put(optional + 0x38, &0x2000u32.to_le_bytes());
        put(optional + 0x6C, &16u32.to_le_bytes());
        let directory: u32 = if prepared { 0x400 + 3 * 20 } else { 0x400 };
        put(optional + 0x70 + 8, &directory.to_le_bytes());
        put(optional + 0x70 + 12, &(if prepared { 20u32 } else { 80 }).to_le_bytes());
        let mut libraries = vec![(0x600u32, &b"KERNEL32.dll"[..], 0x700u32, 0x800u32), (0x640, &b"xgameruntime.dll"[..], 0x740, 0x840)];
        libraries.insert(place, (0x620, &b"GameInput.dll"[..], 0x720, SLOT as u32));
        for (i, (name, text, lookup, slots)) in libraries.into_iter().enumerate() {
            let at = 0x400 + 20 * i;
            put(at, &lookup.to_le_bytes());
            put(at + 12, &name.to_le_bytes());
            put(at + 16, &slots.to_le_bytes());
            put(name as usize, text);
        }
        // In front of the descriptors: something that is none (a name far outside the image).
        put(0x400 - 20 + 12, &0x7FFF_0000u32.to_le_bytes());
        put(0x900, b"\x05\x00GetTickCount\0");
        put(0x920, b"\x01\x00GameInputCreate\0");
        let ordinal = |n: u64| (1u64 << 63 | n).to_le_bytes();
        put(0x700, &0x900u64.to_le_bytes());
        put(0x720, &if by_name { 0x920u64.to_le_bytes() } else { ordinal(1) });
        put(0x740, &ordinal(5));
        put(0x748, &ordinal(7));
        // The slots, as the file has them: a copy of the lookup tables.
        for (lookup, slots) in [(0x700, 0x800), (0x720, SLOT), (0x740, 0x840)] {
            image.copy_within(lookup..lookup + 16, slots);
        }
        image
    }

    fn image(prepared: bool, by_name: bool) -> Vec<u8> {
        image_with(prepared, by_name, 1)
    }

    fn reader(image: &[u8]) -> impl Fn(usize, usize) -> Option<Vec<u8>> + '_ {
        move |at, length| image.get(at..at.checked_add(length)?).map(<[u8]>::to_vec)
    }

    #[test]
    fn the_import_slot_is_found_in_a_prepared_image_and_in_a_plain_one() {
        for prepared in [true, false] {
            for by_name in [false, true] {
                // First, in the middle, and last: right in front of the terminator a prepared image points at.
                for place in 0..3 {
                    let found = import_slot(&reader(&image_with(prepared, by_name, place)));
                    assert_eq!(found, Ok(SLOT), "{prepared} {by_name} {place}");
                }
            }
        }
        // Another import of that library's is not taken for it.
        let mut other = image(true, false);
        other[0x720] = 2;
        assert!(import_slot(&reader(&other)).is_err());
        // No such library, no header, an image cut short: an error, and nothing read past the end.
        let mut none = image(true, false);
        none[0x620..0x62D].copy_from_slice(b"GameOutpt.dll");
        assert!(import_slot(&reader(&none)).is_err());
        assert!(import_slot(&reader(&[0u8; 0x2000])).is_err());
        assert!(import_slot(&reader(&image(true, false)[..0x410])).is_err());
        assert!(import_slot(&reader(&[])).is_err());
    }

    // A layer and a game to stand between: an input object with 22 methods, two gamepads and a keyboard, readings,
    // and a game's callback that writes down what it is told.

    #[repr(C)]
    struct Device {
        methods: *const [usize; DEVICE_METHODS],
        info: [u8; 0x70],
    }
    #[repr(C)]
    struct FakeReading {
        methods: *const [usize; 25],
    }

    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    /// The layer's side: the callback and context it was given, the calls it got (method, kind, device), what its
    /// pad shows, and how many readings were given back.
    static REGISTERED: Mutex<(usize, usize)> = Mutex::new((0, 0));
    static CALLS: Mutex<Vec<(usize, u32, usize)>> = Mutex::new(Vec::new());
    static BUTTONS: AtomicUsize = AtomicUsize::new(0);
    static RELEASED: AtomicUsize = AtomicUsize::new(0);
    static DEVICES: AtomicUsize = AtomicUsize::new(0);
    static READING_METHODS: AtomicUsize = AtomicUsize::new(0);
    /// The game's side: what its callback was told (token, context, device, time, current, previous).
    static TOLD: Mutex<Vec<(u64, usize, usize, u64, u32, u32)>> = Mutex::new(Vec::new());
    const TOKEN: u64 = 77;
    const CONTEXT: usize = 0xC0FFEE;

    fn devices() -> &'static [Device; 3] {
        // SAFETY: leaked by the test before anything asks.
        unsafe { &*(DEVICES.load(Ordering::Acquire) as *const [Device; 3]) }
    }
    fn device(index: usize) -> usize {
        std::ptr::from_ref(&devices()[index]) as usize
    }

    extern "system" fn layer_create(out: *mut usize) -> i32 {
        // SAFETY: the test's room for a pointer.
        unsafe { out.write(LAYER_OBJECT.load(Ordering::Acquire)) };
        0
    }
    static LAYER_OBJECT: AtomicUsize = AtomicUsize::new(0);
    extern "system" fn layer_other(_: usize) -> usize {
        0xBEEF
    }
    extern "system" fn layer_timestamp(_: usize) -> u64 {
        4242
    }
    extern "system" fn layer_current(_: usize, kind: u32, device: usize, out: *mut usize) -> i32 {
        CALLS.lock().unwrap().push((CURRENT, kind, device));
        let reading = Box::leak(Box::new(FakeReading { methods: READING_METHODS.load(Ordering::Acquire) as *const _ }));
        // SAFETY: the caller's room for a pointer.
        unsafe { out.write(std::ptr::from_mut(reading) as usize) };
        0
    }
    extern "system" fn layer_next(_: usize, _: usize, kind: u32, device: usize, _: *mut usize) -> i32 {
        CALLS.lock().unwrap().push((NEXT, kind, device));
        5
    }
    extern "system" fn layer_previous(_: usize, _: usize, kind: u32, device: usize, _: *mut usize) -> i32 {
        CALLS.lock().unwrap().push((PREVIOUS, kind, device));
        6
    }
    extern "system" fn layer_temporal(_: usize, _: u64, device: usize, _: *mut usize) -> i32 {
        CALLS.lock().unwrap().push((TEMPORAL, 0, device));
        7
    }
    /// Registers, writes the token and then reports the devices that are there (the pad and the keyboard), as
    /// the layers do.
    extern "system" fn layer_register(_: usize, _: usize, kind: u32, _: u32, _: u32, context: usize, callback: usize, out: *mut u64) -> i32 {
        CALLS.lock().unwrap().push((REGISTER_DEVICE, kind, 0));
        *REGISTERED.lock().unwrap() = (callback, context);
        // SAFETY: the caller's room for a token.
        unsafe { out.write(TOKEN) };
        layer_says(device(0), 3, 0);
        layer_says(device(2), 3, 0);
        0
    }
    extern "system" fn layer_stop(_: usize, token: u64) {
        CALLS.lock().unwrap().push((STOP, token as u32, 0));
    }
    extern "system" fn layer_unregister(_: usize, token: u64, _: u64) -> bool {
        CALLS.lock().unwrap().push((UNREGISTER, token as u32, 0));
        true
    }
    extern "system" fn device_info(this: usize) -> *const u8 {
        // SAFETY: one of the test's devices.
        unsafe { (*(this as *const Device)).info.as_ptr() }
    }
    extern "system" fn device_connected(_: usize) -> u32 {
        3
    }
    /// A device's status, asked as the game asks it: through the device's own methods.
    fn status(device: usize) -> u32 {
        // SAFETY: one of the test's devices and its status method.
        unsafe { method::<extern "system" fn(usize) -> u32>(device, DEVICE_STATUS)(device) }
    }
    extern "system" fn reading_release(_: usize) -> u32 {
        RELEASED.fetch_add(1, Ordering::Relaxed);
        0
    }
    extern "system" fn reading_gamepad(_: usize, out: *mut [u32; 7]) -> bool {
        // SAFETY: the caller's room for a gamepad state.
        unsafe { out.write([BUTTONS.load(Ordering::Relaxed) as u32, 0, 0, 0, 0, 0, 0]) };
        true
    }
    extern "system" fn game_callback(token: u64, context: usize, device: usize, time: u64, current: u32, previous: u32) {
        TOLD.lock().unwrap().push((token, context, device, time, current, previous));
    }
    /// The layer's news of a device, to whoever registered with it.
    fn layer_says(device: usize, current: u32, previous: u32) {
        let (callback, context) = *REGISTERED.lock().unwrap();
        // SAFETY: the callback the layer was given: ours.
        let callback: DeviceCallback = unsafe { std::mem::transmute(callback) };
        callback(TOKEN, context, device, 10, current, previous);
    }
    fn told() -> Vec<(u64, usize, usize, u64, u32, u32)> {
        std::mem::take(&mut *TOLD.lock().unwrap())
    }
    fn calls() -> Vec<(usize, u32, usize)> {
        std::mem::take(&mut *CALLS.lock().unwrap())
    }

    #[test]
    fn the_game_is_told_its_gamepads_are_gone_and_back_through_the_layers_own_object() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let keyboard = 0x10u32;
        // The layer: its methods, its object, its devices (a pad, a stand-in pad, a keyboard), its readings.
        let mut methods = [layer_other as *const () as usize; METHODS];
        for (i, method) in [
            (TIMESTAMP, layer_timestamp as *const () as usize),
            (CURRENT, layer_current as *const () as usize),
            (NEXT, layer_next as *const () as usize),
            (PREVIOUS, layer_previous as *const () as usize),
            (TEMPORAL, layer_temporal as *const () as usize),
            (REGISTER_DEVICE, layer_register as *const () as usize),
            (STOP, layer_stop as *const () as usize),
            (UNREGISTER, layer_unregister as *const () as usize),
        ] {
            methods[i] = method;
        }
        let methods: &'static [usize; METHODS] = Box::leak(Box::new(methods));
        let object: &'static mut [usize; 2] = Box::leak(Box::new([methods.as_ptr() as usize, 0]));
        let object = std::ptr::from_mut(object) as usize;
        LAYER_OBJECT.store(object, Ordering::Release);
        let mut device_methods = [layer_other as *const () as usize; DEVICE_METHODS];
        device_methods[DEVICE_INFO] = device_info as *const () as usize;
        device_methods[DEVICE_STATUS] = device_connected as *const () as usize;
        let device_methods: &'static [usize; DEVICE_METHODS] = Box::leak(Box::new(device_methods));
        let of = |kind: u32| {
            let mut info = [0u8; 0x70];
            info[SUPPORTED_INPUT..SUPPORTED_INPUT + 4].copy_from_slice(&kind.to_le_bytes());
            Device { methods: device_methods, info }
        };
        DEVICES.store(Box::leak(Box::new([of(GAMEPAD), of(GAMEPAD), of(keyboard)])).as_ptr() as usize, Ordering::Release);
        let (pad, stand_in, keys) = (device(0), device(1), device(2));
        let mut reading_methods = [layer_other as *const () as usize; 25];
        reading_methods[READING_RELEASE] = reading_release as *const () as usize;
        reading_methods[READING_GAMEPAD] = reading_gamepad as *const () as usize;
        READING_METHODS.store(Box::leak(Box::new(reading_methods)).as_ptr() as usize, Ordering::Release);

        // The game's image, mapped but not bound: the slot holds what the file has, and nothing is placed until
        // the layer has bound it.
        let bytes = image(true, false);
        let mapped: &'static mut [u64] = Box::leak(vec![0u64; bytes.len() / 8].into_boxed_slice());
        // SAFETY: as many bytes as the words hold; the words give the slots their alignment.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.as_mut_ptr().cast::<u8>(), bytes.len()) };
        let base = mapped.as_ptr() as usize;
        let slot = (base + SLOT) as *mut usize;
        let binder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            // SAFETY: the leaked image's slot; `install` only reads it until it is bound.
            unsafe { AtomicUsize::from_ptr((base + SLOT) as *mut usize).store(layer_create as *const () as usize, Ordering::Release) };
        });
        assert_eq!(install(base), Ok(()));
        binder.join().unwrap();
        // SAFETY: the leaked image's slot.
        let imported = unsafe { slot.read() };
        assert_eq!(imported, create as *const () as usize);
        assert_eq!(install(base), Err("placed already".into()));
        assert!(!ready() && !touched() && hold() == 0 && release() == 0, "nothing before the game asked");

        // The game: asks for the input object (twice gets the same), which is the layer's, with our methods over
        // seven of its own and the others as they were.
        // SAFETY: the address the game would call through its import slot.
        let game_create: Create = unsafe { std::mem::transmute(imported) };
        let mut input = 0;
        assert_eq!((game_create(&mut input), input), (0, object));
        assert_eq!((game_create(&mut input), input), (0, object));
        assert!(ready());
        // SAFETY: the object begins with the address of its methods.
        let ours = unsafe { &*(*(object as *const *const [usize; METHODS])) };
        let changed: Vec<usize> = (0..METHODS).filter(|&i| ours[i] != methods[i]).collect();
        assert_eq!(changed, [CURRENT, NEXT, PREVIOUS, TEMPORAL, REGISTER_DEVICE, STOP, UNREGISTER]);
        let method = |i: usize| ours[i];
        // SAFETY (each transmute below): the method's type, as GameInput has it.
        let register: Register = unsafe { std::mem::transmute(method(REGISTER_DEVICE)) };
        let current: Reading = unsafe { std::mem::transmute(method(CURRENT)) };
        let next: Relative = unsafe { std::mem::transmute(method(NEXT)) };
        let previous: Relative = unsafe { std::mem::transmute(method(PREVIOUS)) };
        let temporal: Temporal = unsafe { std::mem::transmute(method(TEMPORAL)) };
        let unregister: extern "system" fn(usize, u64, u64) -> bool = unsafe { std::mem::transmute(method(UNREGISTER)) };

        // It registers its callback: the layer is given ours, reports the pad and the keyboard, and the game
        // hears both with its own context and the layer's token.
        let mut token = 0;
        assert_eq!(register(object, 0, GAMEPAD | keyboard, 1, 1, CONTEXT, game_callback as *const () as usize, &mut token), 0);
        assert_eq!(token, TOKEN);
        let (to, with) = *REGISTERED.lock().unwrap();
        assert!(to == on_device as *const () as usize && with != CONTEXT);
        assert_eq!(told(), [(TOKEN, CONTEXT, pad, 10, 3, 0), (TOKEN, CONTEXT, keys, 10, 3, 0)]);
        assert_eq!(calls(), [(REGISTER_DEVICE, GAMEPAD | keyboard, 0)]);
        // The devices it heard of have our status method over theirs and the layer's other methods; one it has
        // not heard of is untouched. All say what the layer says.
        // SAFETY: the test's devices, which begin with the address of their methods.
        let table = |device: usize| unsafe { *(device as *const *const [usize; DEVICE_METHODS]) };
        assert!(table(pad) == table(keys) && table(pad) != table(stand_in) && std::ptr::eq(table(stand_in), device_methods));
        // SAFETY: the table just read.
        let differing: Vec<usize> = (0..DEVICE_METHODS).filter(|&i| unsafe { (*table(pad))[i] } != device_methods[i]).collect();
        assert_eq!(differing, [DEVICE_STATUS]);
        assert_eq!((status(pad), status(stand_in), status(keys)), (3, 3, 3));

        // Readings go to the layer as they are asked.
        let mut out = 0xDEAD;
        assert_eq!(current(object, GAMEPAD, pad, &mut out), 0);
        assert_eq!((next(object, 1, GAMEPAD, 0, &mut out), previous(object, 1, keyboard, keys, &mut out), temporal(object, 9, pad, &mut out)), (5, 6, 7));
        assert_eq!(calls(), [(CURRENT, GAMEPAD, pad), (NEXT, GAMEPAD, 0), (PREVIOUS, keyboard, keys), (TEMPORAL, 0, pad)]);

        // Nothing pressed, then a button on the layer's gamepad; each look gives its reading back.
        let before = RELEASED.load(Ordering::Relaxed);
        assert!(!touched());
        BUTTONS.store(0x4, Ordering::Relaxed);
        assert!(touched());
        BUTTONS.store(0, Ordering::Relaxed);
        assert_eq!(RELEASED.load(Ordering::Relaxed) - before, 2);
        assert_eq!(calls(), [(CURRENT, GAMEPAD, 0), (CURRENT, GAMEPAD, 0)]);

        // The last DualSense goes: the game hears its pad is disconnected, at the layer's time, and not of the
        // keyboard.
        assert_eq!(hold(), 1);
        assert!(held());
        assert_eq!(told(), [(TOKEN, CONTEXT, pad, 4242, 0, 3)]);
        // The layer's own news of gamepads is kept from it (larp-more-better: the pad's leaving, its stand-in);
        // the keyboard's is not.
        layer_says(pad, 0, 3);
        layer_says(stand_in, 3, 0);
        assert!(told().is_empty());
        layer_says(keys, 0, 3);
        layer_says(keys, 3, 0);
        assert_eq!(told(), [(TOKEN, CONTEXT, keys, 10, 0, 3), (TOKEN, CONTEXT, keys, 10, 3, 0)]);
        // A gamepad's status is "not connected" (the stand-in's too, now that the layer spoke of it); the
        // keyboard's is the layer's.
        assert_eq!((status(pad), status(stand_in), status(keys)), (0, 0, 3));
        // Readings of a gamepad fail as a disconnected device's, without the layer; the keyboard's go on.
        out = 0xDEAD;
        assert_eq!((current(object, GAMEPAD, pad, &mut out), out), (DEVICE_DISCONNECTED, 0));
        out = 0xDEAD;
        assert_eq!((current(object, GAMEPAD, stand_in, &mut out), out), (DEVICE_DISCONNECTED, 0));
        out = 0xDEAD;
        assert_eq!((current(object, GAMEPAD, 0, &mut out), out), (READING_NOT_FOUND, 0));
        assert_eq!((next(object, 1, GAMEPAD, pad, &mut out), previous(object, 1, GAMEPAD, 0, &mut out)), (DEVICE_DISCONNECTED, READING_NOT_FOUND));
        assert_eq!(temporal(object, 9, pad, &mut out), DEVICE_DISCONNECTED);
        assert!(calls().is_empty());
        assert_eq!(current(object, GAMEPAD | keyboard, 0, &mut out), 0);
        assert_eq!((next(object, 1, keyboard, keys, &mut out), temporal(object, 9, keys, &mut out)), (5, 7));
        assert_eq!(calls(), [(CURRENT, keyboard, 0), (NEXT, keyboard, keys), (TEMPORAL, 0, keys)]);
        // Our own look for a touch still reaches the layer's gamepad.
        BUTTONS.store(0x1, Ordering::Relaxed);
        assert!(touched());
        BUTTONS.store(0, Ordering::Relaxed);
        assert_eq!(calls(), [(CURRENT, GAMEPAD, 0)]);

        // Back: the game hears of the gamepad the layer has by now (its stand-in; the pad is still away), and
        // readings go to the layer again.
        assert_eq!(release(), 1);
        assert!(!held());
        assert_eq!(told(), [(TOKEN, CONTEXT, stand_in, 4242, 3, 0)]);
        assert_eq!((status(pad), status(stand_in), status(keys)), (3, 3, 3));
        layer_says(stand_in, 0, 3);
        layer_says(pad, 3, 0);
        assert_eq!(told(), [(TOKEN, CONTEXT, stand_in, 10, 0, 3), (TOKEN, CONTEXT, pad, 10, 3, 0)]);
        assert_eq!(current(object, GAMEPAD, pad, &mut out), 0);
        assert_eq!(calls(), [(CURRENT, GAMEPAD, pad)]);

        // The game takes its callback back: the layer hears it, and the game is told nothing more.
        assert!(unregister(object, TOKEN, 0));
        assert_eq!(calls(), [(UNREGISTER, TOKEN as u32, 0)]);
        assert_eq!(hold(), 0);
        layer_says(keys, 0, 3);
        assert!(told().is_empty());
        assert_eq!(release(), 0);
    }
}
