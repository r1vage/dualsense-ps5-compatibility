//! The layer's rumble motors as VODKA pull request 518 plays them in the haptics (`rumble_synth`), in place of the
//! steady hum:
//!
//! - over USB ([`Fused`]), two richer voices at the stream's 48 kHz whose pitch rises a little with the motor's
//!   speed, eased in and out, turned down while the game's own haptics are loud so those stay crisp, and bent
//!   toward full scale instead of cut off where the two add up;
//! - over Bluetooth ([`Tones`]), one tone a motor at the pad's 3 kHz, its level the square root of the motor's
//!   speed (a motor at half speed is felt well above half as strong), eased in and out, added after the haptics
//!   were thinned to 3 kHz and bent the same way ([`soft_clip`]).
//!
//! Ported from VODKA pull request 518 (swad231): its `haptics.rs` (larpcity/larp pull request 1909) and
//! `bt_haptics.rs` (larpcity/larp pull request 3351), GPL-3.0.

use std::f32::consts::TAU;

/// `x` as it is up to `knee`, then bent so it reaches full scale only at infinity.
fn bend(x: f32, knee: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    if a <= knee {
        return x;
    }
    let room = 1.0 - knee;
    (knee + room * ((a - knee) / room).tanh()).copysign(x)
}

/// The limiter of the USB voice: flat-topped clipping buzzes on the actuators.
pub fn soft_limit(x: f32) -> f32 {
    bend(x, 0.75)
}

/// The limiter of the Bluetooth tones.
pub fn soft_clip(x: f32) -> f32 {
    bend(x, 0.8)
}

/// The motors over USB, mixed into the game's haptics frame by frame.
pub struct Fused {
    phase_low: f32,
    phase_high: f32,
    phase_high2: f32,
    env_low: f32,
    env_high: f32,
    /// How loud the game's own haptics are, for the ducking.
    pad_env: f32,
}

impl Default for Fused {
    fn default() -> Fused {
        Fused::new()
    }
}

impl Fused {
    /// The stream's rate.
    const RATE: f32 = 48_000.0;
    /// The rumble's level against the haptics (VODKA's `LARP_HAPTICS_RUMBLE_MIX` default).
    pub const MIX: f32 = 0.65;

    pub fn new() -> Fused {
        Fused { phase_low: 0.0, phase_high: 0.0, phase_high2: 0.0, env_low: 0.0, env_high: 0.0, pad_env: 0.0 }
    }

    /// Whether it sounds, or will with these motors (0 to 1).
    pub fn active(&self, heavy: f32, light: f32) -> bool {
        heavy > 0.0 || light > 0.0 || self.env_low >= 1e-4 || self.env_high >= 1e-4
    }

    /// What goes to the actuators for one frame of the game's haptics (`haptic`, before `gain`) with the motors at
    /// `heavy` and `light` (0 to 1). Without rumble the frame is clamped, as without this voice.
    pub fn frame(&mut self, haptic: [f32; 2], gain: f32, heavy: f32, light: f32) -> [f32; 2] {
        // One-pole smoothing at 48 kHz: about 4 ms in, 18 ms out; the haptics' loudness 2 ms in, 50 ms out.
        const ATTACK: f32 = 0.005_195;
        const RELEASE: f32 = 0.001_157;
        const PAD_ATTACK: f32 = 0.010_363;
        const PAD_RELEASE: f32 = 0.000_417;

        self.env_low += (heavy - self.env_low) * if heavy > self.env_low { ATTACK } else { RELEASE };
        self.env_high += (light - self.env_high) * if light > self.env_high { ATTACK } else { RELEASE };
        if self.env_low < 1e-5 && heavy == 0.0 {
            self.env_low = 0.0;
        }
        if self.env_high < 1e-5 && light == 0.0 {
            self.env_high = 0.0;
        }

        let (left, right) = (haptic[0] * gain, haptic[1] * gain);
        let loud = left.abs().max(right.abs());
        self.pad_env += (loud - self.pad_env) * if loud > self.pad_env { PAD_ATTACK } else { PAD_RELEASE };

        if self.env_low < 1e-4 && self.env_high < 1e-4 {
            return [left.clamp(-1.0, 1.0), right.clamp(-1.0, 1.0)];
        }

        // Down to 35 % while the game's haptics are strong, so their transients stay crisp.
        let duck = 1.0 - 0.65 * (self.pad_env / 0.35).clamp(0.0, 1.0);

        // The heavy motor: 52 to 68 Hz and its second harmonic.
        let f_low = 52.0 + 16.0 * self.env_low;
        self.phase_low = (self.phase_low + f_low / Self::RATE).fract();
        let w_low = ((TAU * self.phase_low).sin() + 0.30 * (2.0 * TAU * self.phase_low).sin()) * 0.78;

        // The light motor: 145 to 185 Hz and an overtone at 1.62 times that.
        let f_high = 145.0 + 40.0 * self.env_high;
        self.phase_high = (self.phase_high + f_high / Self::RATE).fract();
        self.phase_high2 = (self.phase_high2 + f_high * 1.62 / Self::RATE).fract();
        let w_high = ((TAU * self.phase_high).sin() + 0.28 * (TAU * self.phase_high2).sin()) * 0.78;

        let (low, high) = (self.env_low * w_low, self.env_high * w_high);
        let scale = Self::MIX * duck;
        // The heavy motor weighted to the left actuator, the light one to the right.
        [soft_limit(left + (low + high * 0.80) * scale), soft_limit(right + (low * 0.85 + high) * scale)]
    }
}

/// The motors over Bluetooth: a tone each at the pad's 3 kHz, the heavy motor on the left actuator.
pub struct Tones {
    phase: [f32; 2],
    level: [f32; 2],
}

impl Default for Tones {
    fn default() -> Tones {
        Tones::new()
    }
}

impl Tones {
    /// The pad's rate.
    const RATE: f32 = 3_000.0;
    const HEAVY_HZ: f32 = 90.0;
    const LIGHT_HZ: f32 = 180.0;
    const ATTACK_MS: f32 = 4.0;
    const RELEASE_MS: f32 = 18.0;
    /// Below this a level counts as silence (half a step of 8 bits).
    const AUDIBLE: f32 = 1.0 / 256.0;

    pub fn new() -> Tones {
        Tones { phase: [0.0; 2], level: [0.0; 2] }
    }

    /// Whether it still sounds.
    pub fn sounding(&self) -> bool {
        self.level.iter().any(|&l| l > Self::AUDIBLE)
    }

    /// The next 3 kHz frame for the motors at `heavy` and `light` (0 to 1): at full speed a tone takes full scale,
    /// as the pad's own rumble emulation drives the actuators hard.
    pub fn next(&mut self, heavy: f32, light: f32) -> [f32; 2] {
        let target = [heavy.clamp(0.0, 1.0).sqrt(), light.clamp(0.0, 1.0).sqrt()];
        let attack = 1.0 - (-1000.0 / (Self::ATTACK_MS * Self::RATE)).exp();
        let release = 1.0 - (-1000.0 / (Self::RELEASE_MS * Self::RATE)).exp();
        let mut out = [0f32; 2];
        for (side, hz) in [Self::HEAVY_HZ, Self::LIGHT_HZ].into_iter().enumerate() {
            let rate = if target[side] > self.level[side] { attack } else { release };
            self.level[side] += (target[side] - self.level[side]) * rate;
            out[side] = self.level[side] * (TAU * self.phase[side]).sin();
            self.phase[side] = (self.phase[side] + hz / Self::RATE).fract();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limiters_are_straight_below_their_knee_and_never_pass_full_scale() {
        assert_eq!(soft_limit(0.0), 0.0);
        assert_eq!(soft_limit(0.75), 0.75);
        assert_eq!(soft_limit(-0.75), -0.75);
        assert_eq!(soft_limit(f32::NAN), 0.0);
        assert_eq!(soft_limit(f32::INFINITY), 0.0);
        let (a, b, c, d) = (soft_limit(0.9), soft_limit(1.25), soft_limit(1.75), soft_limit(4.0));
        assert!(a > 0.75 && a < b && b < c && c < 1.0);
        assert!(d >= c && d <= 1.0);
        assert!((soft_limit(-1.25) + b).abs() < 1e-6);

        assert_eq!(soft_clip(0.5), 0.5);
        assert_eq!(soft_clip(-0.8), -0.8);
        assert!(soft_clip(1.0) > 0.9 && soft_clip(1.0) < 1.0);
        assert!(soft_clip(-100.0) >= -1.0);
        assert!(soft_clip(0.9) < soft_clip(1.2));
    }

    #[test]
    fn the_usb_voice_follows_the_motors_ducks_under_loud_haptics_and_dies_away() {
        let mut voice = Fused::new();
        assert!(!voice.active(0.0, 0.0));
        assert!(voice.active(0.6, 0.0));
        // No rumble: the haptics as without this voice, clamped.
        assert_eq!(voice.frame([0.9, -1.2], 1.0, 0.0, 0.0), [0.9, -1.0]);
        assert_eq!(voice.frame([0.25, 0.25], 2.0, 0.0, 0.0), [0.5, 0.5]);

        // The heavy motor alone: more on the left actuator, some on the right.
        let (mut left, mut right) = (0f32, 0f32);
        for _ in 0..2400 {
            let [l, r] = voice.frame([0.0; 2], 1.0, 0.8, 0.0);
            assert!(l.abs() <= 1.0 && r.abs() <= 1.0);
            left += l * l;
            right += r * r;
        }
        assert!(left > right && right > 1.0, "{left} {right}");

        // Loud haptics turn the rumble down.
        let (mut alone, mut under) = (Fused::new(), Fused::new());
        for _ in 0..1000 {
            alone.frame([0.0; 2], 1.0, 1.0, 1.0);
            under.frame([0.5; 2], 1.0, 1.0, 1.0);
        }
        let (mut alone_peak, mut under_peak) = (0f32, 0f32);
        for _ in 0..480 {
            let ([a, b], [c, d]) = (alone.frame([0.0; 2], 1.0, 1.0, 1.0), under.frame([0.0; 2], 1.0, 1.0, 1.0));
            alone_peak = alone_peak.max(a.abs()).max(b.abs());
            under_peak = under_peak.max(c.abs()).max(d.abs());
        }
        assert!(under_peak < alone_peak * 0.75, "ducked {under_peak}, alone {alone_peak}");

        // The motors stop: it dies away, and then leaves the haptics alone again.
        for _ in 0..12_000 {
            voice.frame([0.0; 2], 1.0, 0.0, 0.0);
        }
        assert!(!voice.active(0.0, 0.0));
        assert_eq!(voice.frame([0.1, -0.1], 1.0, 0.0, 0.0), [0.1, -0.1]);
    }

    #[test]
    fn the_bluetooth_tones_ease_in_and_out_and_keep_each_motor_on_its_side() {
        let mut tones = Tones::new();
        assert!(!tones.sounding());
        let first = tones.next(1.0, 0.0);
        assert!(first[0].abs() < 0.2, "no click at the start: {first:?}");
        let mut peak = [0f32; 2];
        for _ in 0..300 {
            let f = tones.next(1.0, 0.0);
            peak = [peak[0].max(f[0].abs()), peak[1].max(f[1].abs())];
        }
        assert!(peak[0] > 0.6 && peak[0] <= 1.0 + 1e-3, "the heavy motor on the left: {peak:?}");
        assert_eq!(peak[1], 0.0, "nothing on the right");
        // Half speed is felt at about 71 %.
        let mut half = Tones::new();
        let half_peak = (0..600).map(|_| half.next(0.5, 0.0)[0].abs()).fold(0f32, f32::max);
        assert!((half_peak - 0.5f32.sqrt()).abs() < 0.03, "{half_peak}");
        for _ in 0..3_000 {
            tones.next(0.0, 0.0);
        }
        assert!(!tones.sounding(), "it stops once the motors do");
    }
}
