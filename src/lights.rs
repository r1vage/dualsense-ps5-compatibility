//! The light bar and the player lights. Two sources: the game's own PS5 light effects ([`set_game`], from
//! `title.rs`), which win while they last, and the indicator ([`set_indicator`], from `game.rs`). What they make is
//! put into every DualSense state report: ours, and the layer's on their way to the pad (`layer.rs`), so a layer's own
//! light bar never fights it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::indicator::Lights;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub rgb: Option<[u8; 3]>,
    pub leds: Option<u8>,
}

struct State {
    game: Option<[u8; 3]>,
    indicator: Lights,
    sent: Shown,
}

static STATE: Mutex<State> = Mutex::new(State { game: None, indicator: Lights { rgb: None, leds: None }, sent: Shown { rgb: None, leds: None } });
static PLAYER_ONE: AtomicBool = AtomicBool::new(false);
/// With the PS5 feel: dark until something sets a colour, as on the PS5.
static DARK: AtomicBool = AtomicBool::new(false);

fn lock() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The player 1 light of the PS5 feel, and its dark bar (`ps5_lightbar`: the PS5's own light bar, which the PS5 feel
/// can leave to the layer).
pub fn set_feel(player_one: bool, dark: bool) {
    PLAYER_ONE.store(player_one, Ordering::Relaxed);
    DARK.store(dark, Ordering::Relaxed);
}

fn shown(s: &State) -> Shown {
    let rgb = s
        .game
        .or(s.indicator.rgb.map(|c| [(c >> 16) as u8, (c >> 8) as u8, c as u8]))
        .or(DARK.load(Ordering::Relaxed).then_some([0, 0, 0]));
    let leds = s.indicator.leds.or(PLAYER_ONE.load(Ordering::Relaxed).then_some(0x04));
    Shown { rgb, leds }
}

pub fn current() -> Shown {
    shown(&lock())
}

/// Sends the lights to the pads when they changed.
fn update(f: impl FnOnce(&mut State)) {
    let now = {
        let mut s = lock();
        f(&mut s);
        let now = shown(&s);
        if now == s.sent {
            return;
        }
        s.sent = now;
        now
    };
    crate::pad::send_lights(now);
}

/// The game's own PS5 light colour; `None` when it puts its default back (the indicator shows again).
pub fn set_game(rgb: Option<[u8; 3]>) {
    update(|s| s.game = rgb);
}

pub fn set_indicator(l: Lights) {
    update(|s| s.indicator = l);
}

/// Writes `lights` into a DualSense state report's common part (`e[0]` its first flag byte).
pub fn apply(e: &mut [u8], lights: Shown) {
    if e.len() < 47 {
        return;
    }
    if let Some([r, g, b]) = lights.rgb {
        e[1] |= 0x04;
        e[38] |= 0x02;
        e[41] = 0x02;
        e[44] = r;
        e[45] = g;
        e[46] = b;
    }
    if let Some(leds) = lights.leds {
        e[1] |= 0x10;
        e[43] = leds;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_games_colour_wins_and_stars_win_over_player_one() {
        let s = State { game: Some([1, 2, 3]), indicator: Lights { rgb: Some(0x20D69A), leds: Some(0x0A) }, sent: Shown::default() };
        assert_eq!(shown(&s), Shown { rgb: Some([1, 2, 3]), leds: Some(0x0A) });
        let s = State { game: None, ..s };
        assert_eq!(shown(&s).rgb, Some([0x20, 0xD6, 0x9A]));
        let mut e = [0u8; 47];
        apply(&mut e, Shown { rgb: Some([9, 8, 7]), leds: Some(0x04) });
        assert_eq!((e[1], e[38], e[41], e[43], e[44], e[45], e[46]), (0x14, 0x02, 0x02, 0x04, 9, 8, 7));
    }

    #[test]
    fn the_ps5_feel_can_leave_the_bar_to_the_layer() {
        let none = State { game: None, indicator: Lights { rgb: None, leds: None }, sent: Shown::default() };
        set_feel(true, false);
        assert_eq!(shown(&none), Shown { rgb: None, leds: Some(0x04) });
        let mut e = [0u8; 47];
        apply(&mut e, shown(&none));
        assert_eq!((e[1], e[38], e[41], e[44], e[45], e[46]), (0x10, 0, 0, 0, 0, 0), "the bar is left out of the report");
        let indicator = State { indicator: Lights { rgb: Some(0x102030), leds: None }, ..none };
        assert_eq!(shown(&indicator).rgb, Some([0x10, 0x20, 0x30]), "the indicator still shows");
        set_feel(true, true);
        assert_eq!(shown(&State { game: None, indicator: Lights { rgb: None, leds: None }, sent: Shown::default() }).rgb, Some([0, 0, 0]));
    }
}
