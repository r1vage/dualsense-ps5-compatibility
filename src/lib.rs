//! DualSense PS5: what the PS5 build of GTA VI does with a DualSense and the Xbox build (1.0.2.1) does not, for
//! the PC layers that run the Xbox build (VODKA, larp, VIctory, darner). A DLL the layer loads from `mods`
//! before it maps the game; settings in `dualsense-ps5.ini` beside it, what it did in `dualsense-ps5.log`.

#![allow(clippy::missing_safety_doc)]

pub mod band;
pub mod config;
pub mod engine;
pub mod game;
pub mod haptics;
pub mod hook;
pub mod idle;
pub mod image;
pub mod indicator;
pub mod input;
pub mod layer;
pub mod layers;
pub mod lights;
pub mod limiter;
pub mod link;
pub mod log;
pub mod opus;
pub mod pad;
pub mod reports;
pub mod rumble;
pub mod sonar;
pub mod speaker;
pub mod synth;
pub mod title;
pub mod vibration;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{DisableThreadLibraryCalls, GetModuleFileNameW};
use windows_sys::Win32::System::Environment::SetEnvironmentVariableW;
use windows_sys::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};

/// `mov edx, joaat("Haptics_XBOX_Gain")` in the audio settings' constructor (the `PadHaptics` group's gain,
/// 0 dB), and the same for `Haptics_PS5_Gain` (+20 dB).
pub const GAIN_NAME: usize = 0x5ad_0dd4;
pub const XBOX_GAIN: [u8; 5] = [0xba, 0x1b, 0x18, 0x13, 0xf6];
pub const PS5_GAIN: [u8; 5] = [0xba, 0x79, 0xf1, 0x2a, 0xe4];

static FEEL: AtomicBool = AtomicBool::new(false);
/// Whether the mod drives the light bar: not with `ps5_lightbar` and `lightbar` both off ([`dualsense_ps5_lights`]).
static LIGHTS: AtomicBool = AtomicBool::new(true);

/// For the layer: 1 while haptics stream to a pad, over USB or Bluetooth (its reports should then leave the two
/// vibration-emulation bits clear while its motors are still).
#[unsafe(no_mangle)]
pub extern "C" fn dualsense_ps5_streaming() -> u8 {
    haptics::streaming().into()
}

/// For the layer: 0. It used to be 1 while haptics sounded, for the layer to still its motors; the mod now plays
/// them in the haptics, so a layer's motors are welcome at any time.
#[unsafe(no_mangle)]
pub extern "C" fn dualsense_ps5_playing() -> u8 {
    0
}

/// 1.0.0's names of the two above.
#[unsafe(no_mangle)]
pub extern "C" fn dualsense_ps5_bt_streaming() -> u8 {
    dualsense_ps5_streaming()
}

#[unsafe(no_mangle)]
pub extern "C" fn dualsense_ps5_bt_playing() -> u8 {
    0
}

/// For the layer: 1 when the PS5 feel is on (light bar dark until the game sets a colour, as on the PS5).
#[unsafe(no_mangle)]
pub extern "C" fn dualsense_ps5_feel() -> u8 {
    FEEL.load(Ordering::Relaxed).into()
}

/// For the layer: 1 when this mod drives the light bar and player lights (the game's own PS5 colours, the indicator
/// and the PS5 feel's dark bar); the layer then leaves them alone. 0 with `ps5_lightbar` and `lightbar` both off: the
/// bar is the layer's (the PS5 feel's player 1 light stays the mod's).
#[unsafe(no_mangle)]
pub extern "C" fn dualsense_ps5_lights() -> u8 {
    LIGHTS.load(Ordering::Relaxed).into()
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: HMODULE, reason: u32, _: *mut core::ffi::c_void) -> i32 {
    match reason {
        DLL_PROCESS_ATTACH => {
            // SAFETY: our own module.
            unsafe { DisableThreadLibraryCalls(module) };
            let dir = folder(module);
            let ini = std::fs::read_to_string(dir.join("dualsense-ps5.ini"));
            let config = ini.as_deref().map(config::Config::parse).unwrap_or_default();
            LIGHTS.store(config.ps5_lightbar || config.lights.on, Ordering::Relaxed);
            if config.haptics {
                // The layer maps the game after its mods load, and only then reads this: VODKA's own USB haptics
                // stay off, so the haptics play once.
                // SAFETY: two terminated names.
                unsafe { SetEnvironmentVariableW(w("LARP_DS_HAPTICS").as_ptr(), w("0").as_ptr()) };
            }
            let m = module as usize;
            std::thread::spawn(move || start(m as HMODULE, dir, ini.is_ok(), config));
        }
        DLL_PROCESS_DETACH => pad::release(),
        _ => {}
    }
    1
}

/// The folder this DLL is in.
fn folder(module: HMODULE) -> PathBuf {
    let mut name = [0u16; 1024];
    // SAFETY: a buffer of ours, its length in characters.
    let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    PathBuf::from(String::from_utf16_lossy(&name[..n])).parent().map(PathBuf::from).unwrap_or_default()
}

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn start(module: HMODULE, dir: PathBuf, ini: bool, config: config::Config) {
    log::open(&dir.join("dualsense-ps5.log"));
    log!("dualsense-ps5 {}: {config:?}{}", env!("CARGO_PKG_VERSION"), if ini { "" } else { " (no ini, defaults)" });
    let seen = (config.haptics || config.speaker || config.lights.on)
        && match layer::install() {
            Ok(()) => {
                log!("layer's DualSense reports: seen; while haptics stream, their motors play in the haptics");
                true
            }
            Err(e) => {
                log!("layer's DualSense reports: not seen: {e}");
                false
            }
        };
    let keep = seen && config.lights.on;
    if keep {
        log!("light bar and player lights: sent again every 3 s (lightbar=1), so a colour another program left goes");
    }
    if config.lights.on {
        game::start(module, config.lights);
    }
    if config.idle_timeout > 0 {
        log!("pad: a Bluetooth pad not touched for {} min is switched off", config.idle_timeout);
    }
    if config.ps5_feel && !config.ps5_lightbar {
        log!("light bar: the layer's (ps5_lightbar=0), but for what the indicator shows");
    }
    let dark = config.ps5_feel && config.ps5_lightbar;
    pad::watch(config.ps5_feel, dark, keep, config.idle_timeout, config.report_disconnect);
    let since = Instant::now();
    let base = loop {
        if let Some(base) = image::find() {
            break base;
        }
        if since.elapsed() > Duration::from_secs(300) {
            log!("the game was not found in 5 minutes; nothing placed");
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    log!("game image at {base:#x}, after {:.3} s", since.elapsed().as_secs_f32());
    if config.report_disconnect {
        // On its own: a layer that maps the game after its mods binds the game's imports a moment later, and the
        // rest is not to wait for that.
        std::thread::spawn(move || match input::install(base) {
            Ok(()) => log!("controller disconnect: the game's import of GameInputCreate is answered here; it is told when the last DualSense goes"),
            Err(e) => log!("controller disconnect: not placed: {e}"),
        });
    }
    place(base, config);
}

fn place(base: usize, config: config::Config) {
    let report = |what: &str, result: hook::Result| match result {
        Ok(()) => log!("{what}: as on the PS5"),
        Err(e) => log!("{what}: not placed: {e}"),
    };
    let mut gain_db = config.haptics_gain_db.unwrap_or(8.0);
    if config.ps5_feel {
        let gain = hook::patch(base + GAIN_NAME, &XBOX_GAIN, &PS5_GAIN);
        // The title now mixes at the PS5's gain, so ours is left at unity.
        if gain.is_ok() && config.haptics_gain_db.is_none() {
            gain_db = 0.0;
        }
        // SAFETY (each install): the mapped game, before the parts they hook run.
        report("haptic strength", gain);
        report("engine haptics", unsafe { engine::install(base) });
        report("shake and impact rumble", unsafe { rumble::install(base) });
        if config.haptics && config.haptics_layers {
            report("haptics layers", layers::install(base));
        }
        FEEL.store(true, Ordering::Relaxed);
    }
    if config.ps5_lightbar {
        report("the game's light bar effects", unsafe { title::install(base) });
    } else {
        log!("the game's light bar effects: left to the layer (ps5_lightbar=0)");
    }
    if config.speed_limiter {
        report("adaptive speed limiter", unsafe { limiter::install(base) });
    }
    haptics::LOG_BURSTS.store(config.log_haptics, Ordering::Relaxed);
    haptics::RUMBLE_SYNTH.store(config.rumble_synth, Ordering::Relaxed);
    haptics::BT_MIN_RATE.store(config.bluetooth_min_rate, Ordering::Relaxed);
    if config.haptics || config.speaker {
        let mixer = haptics::install(base, config.haptics, gain_db, config.ps5_feel);
        let hooked = mixer.is_ok();
        report(if config.haptics { "haptics" } else { "mixer tap for the speaker" }, mixer);
        if hooked && config.rumble_synth {
            log!("layer's motors in the haptics: as VODKA plays them (rumble_synth)");
        }
        if hooked && config.haptics && config.game_vibration {
            vibration::install(base);
        }
        speaker::set_volume(config.speaker_volume);
        if config.speaker && hooked {
            report("controller speaker", unsafe { speaker::install(base) });
        }
    }
}
