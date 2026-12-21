//! The DualSense pads plugged in or paired. They are looked for once at the start, then only when Windows says a
//! HID device came or went (no polling). The mod opens each a second time (the layer keeps reading it through its
//! own handle) to send its own reports.

use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CR_SUCCESS,
    CM_Register_Notification, HCMNOTIFICATION, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature,
    HidD_GetHidGuid, HidD_GetPreparsedData, HidD_GetSerialNumberString, HidP_GetCaps,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, DeviceIoControl, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::Threading::CreateEventW;

use crate::idle::{self, Rest};
use crate::reports::{Audio, state_report};

/// One open DualSense.
pub struct Pad {
    path: Vec<u16>,
    handle: HANDLE,
    event: HANDLE,
    pub bluetooth: bool,
    /// How long a write to it is.
    pub length: usize,
    /// How long one of its input reports is (0: not told).
    input: usize,
    /// On Bluetooth: its address, if it told one.
    address: Option<u64>,
    writing: Mutex<()>,
}

// SAFETY: the handles are used under `writing`.
unsafe impl Send for Pad {}
unsafe impl Sync for Pad {}

impl Pad {
    /// Writes one report, waiting at most 100 ms for it.
    pub fn send(&self, report: &[u8]) -> bool {
        let _one = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: plain data; only the event is set.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = self.event;
        let mut put = 0;
        // SAFETY: the report and `overlapped` outlive the write: every way out waits for it to end.
        unsafe {
            let started = WriteFile(self.handle, report.as_ptr(), report.len() as u32, std::ptr::null_mut(), &mut overlapped);
            if started == 0 && GetLastError() != ERROR_IO_PENDING {
                return false;
            }
            if GetOverlappedResultEx(self.handle, &overlapped, &mut put, 100, 0) != 0 {
                return true;
            }
            CancelIoEx(self.handle, &overlapped);
            GetOverlappedResult(self.handle, &overlapped, &mut put, 1);
        }
        false
    }

    /// Whether it is still there.
    pub fn connected(&self) -> bool {
        lock().iter().any(|pad| pad.path == self.path)
    }

    fn send_state(&self, audio: Audio) {
        let lights = crate::lights::current();
        if audio != Audio::Untouched || lights != crate::lights::Shown::default() {
            self.send(&state_report(self.bluetooth, self.length, audio, lights));
        }
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        // SAFETY: ours; no write is pending once `send` returned.
        unsafe {
            CloseHandle(self.event);
            CloseHandle(self.handle);
        }
    }
}

/// What a look for a pad's next input report found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Input {
    /// One came.
    Report,
    /// None yet.
    Quiet,
    /// The read failed: the pad is gone, or its reports cannot be read here.
    Gone,
}

/// Reads a pad's input reports through our own handle, to see how its Bluetooth link is doing ([`crate::link`]).
/// Windows gives every open handle of a HID device its own copy of the reports, so the layer misses none.
pub struct Reader<'a> {
    /// The pad's handle, or with `apart` one that is this reader's alone.
    handle: HANDLE,
    apart: bool,
    event: HANDLE,
    overlapped: Box<OVERLAPPED>,
    buffer: Vec<u8>,
    /// A read is under way.
    pending: bool,
    pad: PhantomData<&'a Pad>,
}

impl Reader<'static> {
    /// A reader with a handle of its own to `pad`: no other reader takes reports from it, and it takes none from
    /// the one that watches the link. The reports that wait on it are left: at most as many as Windows keeps, the
    /// newest ones.
    fn apart(pad: &Pad) -> Option<Reader<'static>> {
        if pad.input == 0 {
            return None;
        }
        let mut name = pad.path.clone();
        name.push(0);
        // SAFETY: a terminated path; an unnamed manual-reset event of ours; both are closed with the reader.
        unsafe {
            let handle = CreateFileW(
                name.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE {
                return None;
            }
            let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
            if event.is_null() {
                CloseHandle(handle);
                return None;
            }
            let overlapped = Box::new(std::mem::zeroed());
            Some(Reader { handle, apart: true, event, overlapped, buffer: vec![0; pad.input], pending: false, pad: PhantomData })
        }
    }
}

impl<'a> Reader<'a> {
    /// `None` if the pad told no input report length or Windows gives no event.
    pub fn new(pad: &'a Pad) -> Option<Reader<'a>> {
        if pad.input == 0 {
            return None;
        }
        // SAFETY: an unnamed manual-reset event of ours.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return None;
        }
        // SAFETY: plain data; set before each read.
        let overlapped = Box::new(unsafe { std::mem::zeroed() });
        let mut reader =
            Reader { handle: pad.handle, apart: false, event, overlapped, buffer: vec![0; pad.input], pending: false, pad: PhantomData };
        // The reports that waited on our handle until now are not the link's rate: at most as many as Windows keeps.
        for _ in 0..512 {
            if reader.next(0) != Input::Report {
                break;
            }
        }
        Some(reader)
    }

    /// The report [`next`](Self::next) last said came.
    fn report(&self) -> &[u8] {
        &self.buffer
    }

    /// Waits up to `wait_ms` for the next input report (0: only looks).
    pub fn next(&mut self, wait_ms: u32) -> Input {
        // SAFETY: the buffer and `overlapped` are ours and outlive the read: it is ended before they go (`drop`).
        unsafe {
            if !self.pending {
                *self.overlapped = std::mem::zeroed();
                self.overlapped.hEvent = self.event;
                let done = ReadFile(
                    self.handle,
                    self.buffer.as_mut_ptr(),
                    self.buffer.len() as u32,
                    std::ptr::null_mut(),
                    &mut *self.overlapped,
                );
                if done != 0 {
                    return Input::Report;
                }
                if GetLastError() != ERROR_IO_PENDING {
                    return Input::Gone;
                }
                self.pending = true;
            }
            let mut got = 0;
            if GetOverlappedResultEx(self.handle, &*self.overlapped, &mut got, wait_ms, 0) != 0 {
                self.pending = false;
                return if got == 0 { Input::Gone } else { Input::Report };
            }
            match GetLastError() {
                WAIT_TIMEOUT | ERROR_IO_INCOMPLETE => Input::Quiet,
                _ => {
                    self.pending = false;
                    Input::Gone
                }
            }
        }
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // SAFETY: ours; a read still under way is cancelled and waited for before its buffer goes.
        unsafe {
            if self.pending {
                let mut got = 0;
                CancelIoEx(self.handle, &*self.overlapped);
                GetOverlappedResult(self.handle, &*self.overlapped, &mut got, 1);
            }
            CloseHandle(self.event);
            if self.apart {
                CloseHandle(self.handle);
            }
        }
    }
}

static PADS: Mutex<Vec<Arc<Pad>>> = Mutex::new(Vec::new());
static PRESENT: AtomicBool = AtomicBool::new(false);
/// After how many seconds without a touch a Bluetooth pad is switched off (0: never).
static IDLE_AFTER: AtomicU32 = AtomicU32::new(0);
/// Whether the light bar and player lights are sent again every few seconds ([`keep_lights`]).
static KEEP_LIGHTS: AtomicBool = AtomicBool::new(false);
/// Whether the game is told when the last DualSense goes ([`Gone`]).
static REPORT: AtomicBool = AtomicBool::new(false);
/// The audio the pads were last told ([`Audio`] as u8), and whether the speaker ever played.
static AUDIO: AtomicU8 = AtomicU8::new(0);
static EVER: AtomicBool = AtomicBool::new(false);

fn lock() -> std::sync::MutexGuard<'static, Vec<Arc<Pad>>> {
    PADS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a DualSense is connected.
pub fn present() -> bool {
    PRESENT.load(Ordering::Relaxed)
}

/// The first DualSense on Bluetooth.
pub fn bluetooth() -> Option<Arc<Pad>> {
    lock().iter().find(|p| p.bluetooth).cloned()
}

/// Whether the pads were last told to play on their speaker.
pub fn speaker_active() -> bool {
    AUDIO.load(Ordering::Acquire) == Audio::Speaker as u8
}

/// Puts every pad's sound on its speaker, or gives it its own path back.
pub fn speaker(on: bool) {
    let audio = if on { Audio::Speaker } else { Audio::Restored };
    if on {
        EVER.store(true, Ordering::Relaxed);
    } else if !EVER.load(Ordering::Relaxed) {
        return;
    }
    if AUDIO.swap(audio as u8, Ordering::AcqRel) != audio as u8 {
        let pads: Vec<_> = lock().clone();
        for pad in pads {
            pad.send_state(audio);
        }
    }
}

/// Puts the pads on one link in haptics mode: an all-zero report (but the player light), which leaves rumble mode.
/// Sent once as a haptics stream starts.
pub fn to_haptics(bluetooth: bool) {
    let pads: Vec<_> = lock().iter().filter(|p| p.bluetooth == bluetooth).cloned().collect();
    for pad in pads {
        pad.send(&state_report(pad.bluetooth, pad.length, Audio::Untouched, crate::lights::current()));
    }
}

/// Sends a report of the layer's to the pads on one link, sized as each takes them.
/// The light bar and player lights to every pad, on their own.
pub fn send_lights(lights: crate::lights::Shown) {
    let pads: Vec<_> = lock().clone();
    for pad in pads {
        pad.send(&state_report(pad.bluetooth, pad.length, Audio::Untouched, lights));
    }
}

pub fn send_raw(bluetooth: bool, report: &[u8]) {
    let pads: Vec<_> = lock().iter().filter(|p| p.bluetooth == bluetooth).cloned().collect();
    for pad in pads {
        let mut r = report.to_vec();
        r.resize(pad.length.max(r.len()), 0);
        pad.send(&r);
    }
}

/// On the way out: the pads' own sound path back, if the speaker ever played.
pub fn release() {
    if EVER.load(Ordering::Relaxed)
        && let Ok(pads) = PADS.try_lock()
    {
        for pad in pads.iter() {
            if pad.writing.try_lock().is_ok() {
                pad.send(&state_report(pad.bluetooth, pad.length, Audio::Restored, crate::lights::Shown::default()));
            }
        }
    }
}

/// Bumped each time the pads may have changed (a HID device came or went), with its waiters.
static CHANGED: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
/// Whether Windows tells us of devices coming and going; without it, a look every few seconds.
static NOTIFIED: AtomicBool = AtomicBool::new(false);

fn changed() {
    *CHANGED.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    CHANGED.1.notify_all();
}

/// Waits until the pads may have changed since `seen` (a value this returned before; 0 at first), and returns the
/// new value. With `timeout`, or without Windows' notifications, returns after a few seconds anyway.
pub fn wait_change(seen: u64, timeout: bool) -> u64 {
    let guard = CHANGED.0.lock().unwrap_or_else(|e| e.into_inner());
    let still = |now: &mut u64| *now == seen;
    let guard = if NOTIFIED.load(Ordering::Relaxed) && !timeout {
        CHANGED.1.wait_while(guard, still).unwrap_or_else(|e| e.into_inner())
    } else {
        CHANGED.1.wait_timeout_while(guard, Duration::from_secs(3), still).unwrap_or_else(|e| e.into_inner()).0
    };
    *guard
}

/// Windows' word that a HID device came or went.
unsafe extern "system" fn device_event(
    _: HCMNOTIFICATION,
    _: *const core::ffi::c_void,
    _: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    changed();
    0
}

/// How often the pads are minded: their input looked at for the idle time, and every [`KEEP`]th time their light
/// bar and player lights sent again.
const MIND: Duration = Duration::from_millis(250);
const KEEP: u32 = 12;

/// A pad as [`mind`] has it.
struct Minded {
    pad: Arc<Pad>,
    /// Its input for the idle time, through a handle that is only this one's.
    reader: Option<Reader<'static>>,
    rest: Rest,
    /// What was said of it in the log once: that its input cannot be read, and a report not known here.
    unread: bool,
    unknown: bool,
}

/// The light bar and player lights of every pad sent again, as the mod has them (dark, the game's colour, the
/// indicator).
///
/// For whoever else lights the bar after the mod's reports: a remapper that lets go of the pad only once the game is
/// up (one with a profile that stops it for the game, and again each time the game's window comes back to the
/// front) leaves its own colour on it, and the mod sends its lights only when they change. A report of ours without
/// the motors would end a rumble of the layer's, so none is sent while its motors run, unless haptics stream (then
/// they play there). Lights that changed in the same moment are sent after it.
fn keep_lights(pads: &[Arc<Pad>]) {
    let still = crate::haptics::streaming() || crate::layer::motors() == (0.0, 0.0);
    let lights = crate::lights::current();
    if !KEEP_LIGHTS.load(Ordering::Relaxed) || !still || lights.rgb.is_none() {
        return;
    }
    for pad in pads {
        pad.send(&state_report(pad.bluetooth, pad.length, Audio::Untouched, lights));
    }
    let now = crate::lights::current();
    if now != lights {
        for pad in pads {
            pad.send(&state_report(pad.bluetooth, pad.length, Audio::Untouched, now));
        }
    }
}

/// For how many looks in a row no DualSense must be open before the game is told (a second: a pad that is listed
/// anew, as when its link changes, is gone for less).
const GONE: u32 = 4;

/// Tells the game when the last DualSense is gone, and when it has a gamepad again (`crate::input`).
#[derive(Default)]
struct Gone {
    /// A DualSense was open since the game was last told, and for how many looks none has been.
    had: bool,
    missing: u32,
    said: bool,
}

impl Gone {
    fn look(&mut self) {
        let present = PRESENT.load(Ordering::Relaxed);
        self.missing = if present { 0 } else { self.missing.saturating_add(1) };
        if crate::input::held() {
            // Back with a DualSense, or with anything pressed on what else the layer has as a gamepad (its
            // keyboard stand-in, another pad): nobody is left in front of a game that takes no input.
            if present || crate::input::touched() {
                let told = crate::input::release();
                crate::log!(
                    "controller disconnect: {}: the game is told of {told} gamepad(s) connected",
                    if present { "a DualSense is back" } else { "another input is in use" }
                );
            }
        } else if self.had && self.missing == GONE {
            self.had = false;
            if !crate::input::ready() {
                if !std::mem::replace(&mut self.said, true) {
                    crate::log!("controller disconnect: the last DualSense is gone, but the game's input object was never seen; the game is not told");
                }
            } else if crate::input::touched() {
                crate::log!("controller disconnect: the last DualSense is gone while another input is in use; the game is not told");
            } else {
                let told = crate::input::hold();
                crate::log!("controller disconnect: the last DualSense is gone: the game is told of {told} gamepad(s) disconnected");
            }
        }
        self.had |= present;
    }
}

/// Minds the pads, for good: every three seconds their light bar and player lights are sent again ([`keep_lights`]),
/// a Bluetooth pad nobody touched for the idle time is switched off, and the game is told when the last DualSense
/// is gone ([`Gone`]).
fn mind() {
    let mut minded: Vec<Minded> = Vec::new();
    let mut gone = Gone::default();
    let mut turn = 0u32;
    loop {
        std::thread::sleep(MIND);
        turn = turn.wrapping_add(1);
        let pads: Vec<Arc<Pad>> = lock().clone();
        if turn % KEEP == 0 {
            keep_lights(&pads);
        }
        if REPORT.load(Ordering::Relaxed) {
            gone.look();
        }
        let limit = Duration::from_secs(IDLE_AFTER.load(Ordering::Relaxed).into());
        if limit.is_zero() {
            continue;
        }
        minded.retain(|m| pads.iter().any(|p| Arc::ptr_eq(p, &m.pad)));
        for pad in pads {
            if pad.bluetooth && pad.address.is_some() && !minded.iter().any(|m| Arc::ptr_eq(&m.pad, &pad)) {
                let reader = Reader::apart(&pad);
                let unread = reader.is_none();
                if unread {
                    crate::log!("pad: this pad's input cannot be read a second time, so it is not switched off when idle");
                }
                minded.push(Minded { pad, reader, rest: Rest::new(Instant::now()), unread, unknown: false });
            }
        }
        for m in &mut minded {
            let Some(address) = m.pad.address else { continue };
            if m.reader.is_none() && !m.unread && turn % KEEP == 0 {
                m.reader = Reader::apart(&m.pad);
            }
            // What came since the last look. The pad counts as used if any report shows it so, and also where
            // nothing can be told (no reader, no report, a report not known here): it is switched off only on what
            // was seen of it.
            let (mut reports, mut used, mut gone) = (0, false, false);
            if let Some(reader) = m.reader.as_mut() {
                while reports < 64 {
                    match reader.next(0) {
                        Input::Report => {
                            reports += 1;
                            let seen = idle::in_use(reader.report(), true);
                            used |= seen != Some(false);
                            if seen.is_none() && !m.unknown {
                                m.unknown = true;
                                let id = reader.report().first().copied().unwrap_or(0);
                                crate::log!("pad: an input report not known here (0x{id:02x}); while such come, the pad counts as in use");
                            }
                        }
                        Input::Quiet => break,
                        Input::Gone => {
                            gone = true;
                            break;
                        }
                    }
                }
            }
            if gone {
                m.reader = None;
            }
            let now = Instant::now();
            if used || reports == 0 {
                m.rest.used(now);
            } else if m.rest.over(now, limit) {
                let minutes = limit.as_secs() / 60;
                if switch_off(address) {
                    crate::log!("pad: not touched for {minutes} min: the Bluetooth pad is switched off");
                } else {
                    crate::log!("pad: not touched for {minutes} min, but no Bluetooth radio of this PC ended its link; it stays on");
                }
                // Either way the time starts again: a pad that stays on is asked once more after it.
                m.rest.used(now);
            }
        }
    }
}

/// Ends the Bluetooth link to the pad at `address`, which switches the pad off: asked of each Bluetooth radio of
/// this PC until one does it (`IOCTL_BTH_DISCONNECT_DEVICE`, as remappers do). Windows' Bluetooth library is
/// loaded here, when first needed, so that the mod loads without it.
fn switch_off(address: u64) -> bool {
    const DISCONNECT: u32 = 0x0041_000C;
    type First = unsafe extern "system" fn(*const u32, *mut HANDLE) -> HANDLE;
    type Next = unsafe extern "system" fn(HANDLE, *mut HANDLE) -> i32;
    type Close = unsafe extern "system" fn(HANDLE) -> i32;
    let name: Vec<u16> = "bluetoothapis.dll".encode_utf16().chain([0]).collect();
    // SAFETY: Windows' own library by a terminated name, from its system folder only; its three radio calls with
    // the arguments Windows documents (the search parameters are one u32, their own size); every handle they give
    // is closed. The library stays loaded.
    unsafe {
        let library = LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if library.is_null() {
            return false;
        }
        let (Some(first), Some(next), Some(close)) = (
            GetProcAddress(library, c"BluetoothFindFirstRadio".as_ptr().cast()),
            GetProcAddress(library, c"BluetoothFindNextRadio".as_ptr().cast()),
            GetProcAddress(library, c"BluetoothFindRadioClose".as_ptr().cast()),
        ) else {
            return false;
        };
        let (first, next, close): (First, Next, Close) =
            (std::mem::transmute(first), std::mem::transmute(next), std::mem::transmute(close));
        let size = size_of::<u32>() as u32;
        let mut radio: HANDLE = std::ptr::null_mut();
        let search = first(&size, &mut radio);
        if search.is_null() {
            return false;
        }
        let mut done = false;
        loop {
            let mut returned = 0;
            done |= DeviceIoControl(
                radio,
                DISCONNECT,
                std::ptr::from_ref(&address).cast(),
                size_of::<u64>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            ) != 0;
            CloseHandle(radio);
            if done || next(search, &mut radio) == 0 {
                break;
            }
        }
        close(search);
        done
    }
}

/// Looks for pads now, then each time a HID device comes or goes, for good. `player_one` and `dark`: the PS5 feel's
/// player 1 light and dark light bar. `keep_lights`: the layer's reports are seen (so its motors are known), and the
/// light bar and player lights are sent again every few seconds. `idle_minutes`: after how long without a touch a
/// Bluetooth pad is switched off (0: never). `report`: the game is told when the last DualSense is gone.
pub fn watch(player_one: bool, dark: bool, keep_lights: bool, idle_minutes: u32, report: bool) {
    crate::lights::set_feel(player_one, dark);
    KEEP_LIGHTS.store(keep_lights, Ordering::Relaxed);
    IDLE_AFTER.store(idle_minutes.saturating_mul(60), Ordering::Relaxed);
    REPORT.store(report, Ordering::Relaxed);
    if keep_lights || idle_minutes > 0 || report {
        std::thread::spawn(mind);
    }
    // SAFETY: a filter of ours for the HID interface class; the callback lives as long as the process, and so does
    // the registration (never undone).
    unsafe {
        let mut filter: CM_NOTIFY_FILTER = std::mem::zeroed();
        filter.cbSize = size_of::<CM_NOTIFY_FILTER>() as u32;
        filter.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE;
        HidD_GetHidGuid(&mut filter.u.DeviceInterface.ClassGuid);
        let mut handle: HCMNOTIFICATION = std::ptr::null_mut();
        let ok = CM_Register_Notification(&filter, std::ptr::null(), Some(device_event), &mut handle) == CR_SUCCESS;
        NOTIFIED.store(ok, Ordering::Relaxed);
        if !ok {
            crate::log!("pad: Windows gives no device notifications; looking for pads every 3 s instead");
        }
    }
    std::thread::spawn(|| {
        let mut seen = 0;
        loop {
            // A device that just arrived may need a moment before it opens.
            scan();
            if seen != 0 {
                std::thread::sleep(Duration::from_millis(500));
                scan();
            }
            seen = wait_change(seen, false);
        }
    });
}

fn scan() {
    let paths: Vec<Vec<u16>> = hid_paths()
        .into_iter()
        .filter(|path| {
            let lower = String::from_utf16_lossy(path).to_ascii_lowercase();
            lower.contains("054c") && (lower.contains("0ce6") || lower.contains("0df2"))
        })
        .collect();
    let gone: Vec<Arc<Pad>> = {
        let mut pads = lock();
        let (kept, gone) = pads.drain(..).partition(|pad| paths.contains(&pad.path));
        *pads = kept;
        gone
    };
    for pad in gone {
        crate::log!("pad: a DualSense went away ({})", if pad.bluetooth { "Bluetooth" } else { "USB" });
    }
    for path in paths {
        if lock().iter().any(|pad| pad.path == path) {
            continue;
        }
        if let Some(pad) = open(path) {
            crate::log!("pad: a DualSense is here ({}, reports of {} bytes)", if pad.bluetooth { "Bluetooth" } else { "USB" }, pad.length);
            let pad = Arc::new(pad);
            lock().push(pad.clone());
            let audio = match AUDIO.load(Ordering::Acquire) {
                1 => Audio::Speaker,
                _ => Audio::Untouched,
            };
            pad.send_state(audio);
        }
    }
    let present = !lock().is_empty();
    if PRESENT.swap(present, Ordering::Relaxed) != present {
        changed();
    }
}

fn open(path: Vec<u16>) -> Option<Pad> {
    let mut name = path.clone();
    name.push(0);
    // SAFETY: a terminated path; plain queries into buffers we own; what is opened is closed unless kept.
    unsafe {
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut attributes = HIDD_ATTRIBUTES { Size: size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
        let (mut length, mut input, mut feature) = (0, 0, 0);
        let mut data = 0;
        if HidD_GetAttributes(handle, &mut attributes)
            && attributes.VendorID == 0x054C
            && matches!(attributes.ProductID, 0x0CE6 | 0x0DF2)
            && HidD_GetPreparsedData(handle, &mut data)
        {
            let mut caps = HIDP_CAPS::default();
            if HidP_GetCaps(data, &mut caps) == HIDP_STATUS_SUCCESS {
                length = usize::from(caps.OutputReportByteLength);
                input = usize::from(caps.InputReportByteLength);
                feature = usize::from(caps.FeatureReportByteLength);
            }
            HidD_FreePreparsedData(data);
        }
        let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        if length == 0 || event.is_null() {
            CloseHandle(handle);
            if !event.is_null() {
                CloseHandle(event);
            }
            return None;
        }
        let bluetooth = String::from_utf16_lossy(&path).to_ascii_lowercase().contains("{00001124-");
        // Its Bluetooth address, to end its link when it is left alone: the serial number Windows has for it, or
        // else the pad's own pairing report.
        let address = (bluetooth && IDLE_AFTER.load(Ordering::Relaxed) != 0)
            .then(|| {
                let mut serial = [0u16; 64];
                let named = HidD_GetSerialNumberString(handle, serial.as_mut_ptr().cast(), size_of_val(&serial) as u32);
                let end = serial.iter().position(|&c| c == 0).unwrap_or(serial.len());
                named.then(|| idle::address(&String::from_utf16_lossy(&serial[..end]))).flatten().or_else(|| {
                    let mut pairing = vec![0u8; feature.max(20)];
                    pairing[0] = 0x09;
                    HidD_GetFeature(handle, pairing.as_mut_ptr().cast(), pairing.len() as u32)
                        .then(|| idle::pairing_address(&pairing))
                        .flatten()
                })
            })
            .flatten();
        if bluetooth && IDLE_AFTER.load(Ordering::Relaxed) != 0 && address.is_none() {
            crate::log!("pad: this Bluetooth pad told no address, so it is not switched off when idle");
        }
        Some(Pad { path, handle, event, bluetooth, length, input, address, writing: Mutex::new(()) })
    }
}

/// The device paths of the HID devices present, without terminators.
fn hid_paths() -> Vec<Vec<u16>> {
    let mut paths = Vec::new();
    // SAFETY: plain queries into buffers we own; the list is destroyed before returning.
    unsafe {
        let mut guid = std::mem::zeroed();
        HidD_GetHidGuid(&mut guid);
        let set = SetupDiGetClassDevsW(&guid, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
        if set == INVALID_HANDLE_VALUE as isize {
            return paths;
        }
        for index in 0.. {
            let mut interface =
                SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..std::mem::zeroed() };
            if SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, index, &mut interface) == 0 {
                break;
            }
            let mut size = 0;
            SetupDiGetDeviceInterfaceDetailW(set, &interface, std::ptr::null_mut(), 0, &mut size, std::ptr::null_mut());
            if size == 0 {
                continue;
            }
            // u64s keep the detail's alignment.
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let detail = buffer.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &interface, detail, size, std::ptr::null_mut(), std::ptr::null_mut())
                == 0
            {
                continue;
            }
            let start = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
            let room = (size as usize - std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath)) / 2;
            let wide = std::slice::from_raw_parts(start, room);
            let end = wide.iter().position(|&c| c == 0).unwrap_or(room);
            paths.push(wide[..end].to_vec());
        }
        SetupDiDestroyDeviceInfoList(set);
    }
    paths
}
