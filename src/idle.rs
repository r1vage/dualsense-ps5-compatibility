//! A pad nobody touches is switched off, as a console does it.
//!
//! A PS5 switches a controller off that has not been used for the time chosen in its settings ("Set Time Until
//! Controllers Turn Off"). A PC does not: a DualSense on Bluetooth stays on until its battery is empty, and the
//! remappers that would switch it off let go of the pad while the game runs. With `idle_timeout` in the
//! ini, the mod reads each Bluetooth pad's input reports through a handle of its own and, once nothing on the pad
//! was touched for that many minutes, ends the pad's Bluetooth link, which switches the pad off (the PS button
//! brings it back). A pad on a cable is left alone.
//!
//! This file is what can be said without Windows: whether a report shows the pad in use, the clock, and the pad's
//! Bluetooth address. The handle, the reading and the radio are in `pad`.

use std::time::{Duration, Instant};

/// How far a stick may rest from its centre (of 127) and a trigger from released (of 255) and still count as let
/// go: worn sticks drift, and a trigger does not always come all the way back.
const STICK_REST: u8 = 32;
const TRIGGER_REST: u8 = 32;

fn held(sticks: &[u8], triggers: &[u8]) -> bool {
    sticks.iter().any(|&axis| axis.abs_diff(0x80) > STICK_REST) || triggers.iter().any(|&pull| pull > TRIGGER_REST)
}

/// Whether an input report shows the pad in use: a button, the D-pad or the touch pad pressed, a finger on the touch
/// pad, a stick off its centre or a trigger pulled. Its motion sensors are not asked (a pad on a table next to a
/// loudspeaker moves). `None`: not an input report known here.
pub fn in_use(report: &[u8], bluetooth: bool) -> Option<bool> {
    // The pad's state in its full report: USB 0x01, Bluetooth 0x31 with one more byte in front.
    let state = match (*report.first()?, bluetooth) {
        (0x01, false) if report.len() >= 41 => &report[1..],
        (0x31, true) if report.len() >= 42 => &report[2..],
        // Bluetooth before anyone asked the pad for its full reports: sticks, D-pad and buttons, triggers.
        (0x01, true) if report.len() >= 10 => {
            let buttons = report[5] & 0x0F != 8 || report[5] & 0xF0 != 0 || report[6] & !0x0C != 0 || report[7] & 0x03 != 0;
            return Some(buttons || held(&report[1..5], &report[8..10]));
        }
        _ => return None,
    };
    // Sticks, triggers, a counter; the D-pad (8: let go) and the four shapes; shoulders, Create, Options and the
    // stick clicks (but the triggers' own two bits, which the trigger bytes say better); PS, touch pad click, mute
    // and the Edge's four; then, behind the motion sensors, the two touch points (bit 7: no finger).
    let buttons = state[7] & 0x0F != 8 || state[7] & 0xF0 != 0 || state[8] & !0x0C != 0 || state[9] != 0;
    let touched = state[32] & 0x80 == 0 || state[36] & 0x80 == 0;
    Some(buttons || touched || held(&state[..4], &state[4..6]))
}

/// How long a pad has been left alone.
pub struct Rest {
    since: Instant,
}

impl Rest {
    pub fn new(now: Instant) -> Rest {
        Rest { since: now }
    }

    /// The pad was used, or nothing is known of it: the time starts again.
    pub fn used(&mut self, now: Instant) {
        self.since = now;
    }

    /// Whether the pad was left alone for `limit` (zero: never).
    pub fn over(&self, now: Instant, limit: Duration) -> bool {
        !limit.is_zero() && now.saturating_duration_since(self.since) >= limit
    }
}

/// A Bluetooth address from the serial number Windows gives a Bluetooth HID device: twelve hex digits in the order
/// the address is written, separators allowed. As Windows' Bluetooth calls take it: the first byte written is the
/// highest.
pub fn address(serial: &str) -> Option<u64> {
    let mut digits = serial.trim().chars().filter(|c| !matches!(c, ':' | '-'));
    let mut address = 0u64;
    for _ in 0..12 {
        address = address << 4 | u64::from(digits.next()?.to_digit(16)?);
    }
    (digits.next().is_none() && address != 0).then_some(address)
}

/// The same from the pad's pairing report (feature report 0x09: its own address in bytes 1 to 6, last byte first).
pub fn pairing_address(report: &[u8]) -> Option<u64> {
    let bytes: [u8; 6] = report.get(1..7)?.try_into().ok()?;
    let address = bytes.iter().rev().fold(0u64, |address, &byte| address << 8 | u64::from(byte));
    (report[0] == 0x09 && address != 0).then_some(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full input report of a pad at rest: sticks centred, triggers out, D-pad let go, no finger on the touch pad.
    fn at_rest(bluetooth: bool) -> (Vec<u8>, usize) {
        let (mut r, state) = if bluetooth { (vec![0u8; 78], 2) } else { (vec![0u8; 64], 1) };
        r[0] = if bluetooth { 0x31 } else { 0x01 };
        r[state..state + 4].fill(0x80);
        r[state + 7] = 0x08;
        r[state + 32] = 0x80;
        r[state + 36] = 0x80;
        // What changes all the time on a pad lying still: the counter, the sensors and their time, the battery.
        r[state + 6] = 0x5A;
        r[state + 15..state + 31].fill(0x33);
        r[state + 52] = 0x1A;
        (r, state)
    }

    #[test]
    fn a_pad_at_rest_is_not_in_use_and_every_control_is() {
        for bluetooth in [false, true] {
            let (rest, s) = at_rest(bluetooth);
            assert_eq!(in_use(&rest, bluetooth), Some(false));
            let with = |at: usize, value: u8| {
                let mut r = rest.clone();
                r[s + at] = value;
                in_use(&r, bluetooth)
            };
            // Sticks: a worn one that rests off its centre is let go, one pushed is held.
            for axis in 0..4 {
                assert_eq!(with(axis, 0x80 + 32), Some(false));
                assert_eq!(with(axis, 0x80 - 32), Some(false));
                assert_eq!(with(axis, 0x80 + 33), Some(true));
                assert_eq!(with(axis, 0x00), Some(true));
            }
            // Triggers, by their own bytes and not by the bits that say "pulled at all".
            assert_eq!((with(4, 32), with(4, 33), with(5, 0xFF)), (Some(false), Some(true), Some(true)));
            assert_eq!(with(8, 0x0C), Some(false));
            // The D-pad (0: up), the shapes, the shoulders and the rest, PS, touch pad click, mute, the Edge's.
            assert_eq!((with(7, 0x00), with(7, 0x28), with(8, 0x01), with(8, 0x80)), (Some(true), Some(true), Some(true), Some(true)));
            assert_eq!((with(9, 0x01), with(9, 0x02), with(9, 0x04), with(9, 0x40)), (Some(true), Some(true), Some(true), Some(true)));
            // A finger on the touch pad, first or second.
            assert_eq!((with(32, 0x05), with(36, 0x7F)), (Some(true), Some(true)));
        }
    }

    #[test]
    fn the_short_bluetooth_report_is_read_and_others_are_not() {
        let rest = [0x01, 0x80, 0x80, 0x80, 0x80, 0x08, 0, 0xFC, 0, 0];
        assert_eq!(in_use(&rest, true), Some(false), "its counter is not a button");
        for (at, value) in [(1, 0xFF), (4, 0x10), (5, 0x02), (5, 0x18), (6, 0x20), (7, 0x01), (8, 0x80), (9, 0x21)] {
            let mut r = rest;
            r[at] = value;
            assert_eq!(in_use(&r, true), Some(true), "byte {at}");
        }
        // Other reports, and reports cut short: not known.
        assert_eq!(in_use(&[0x31; 78], false), None);
        assert_eq!(in_use(&[0x31; 41], true), None);
        assert_eq!(in_use(&[0x01; 40], false), None);
        assert_eq!(in_use(&[0x05; 78], true), None);
        assert_eq!(in_use(&[], true), None);
    }

    #[test]
    fn the_rest_is_over_after_the_limit_and_never_without_one() {
        let start = Instant::now();
        let mut rest = Rest::new(start);
        let limit = Duration::from_secs(600);
        assert!(!rest.over(start + Duration::from_secs(599), limit));
        assert!(rest.over(start + Duration::from_secs(600), limit));
        assert!(!rest.over(start + Duration::from_secs(100_000), Duration::ZERO));
        rest.used(start + Duration::from_secs(590));
        assert!(!rest.over(start + Duration::from_secs(1189), limit));
        assert!(rest.over(start + Duration::from_secs(1190), limit));
        // A clock that reads earlier than the last use: not over.
        assert!(!rest.over(start, limit));
    }

    #[test]
    fn the_address_is_read_as_windows_takes_it() {
        assert_eq!(address("A0AB51112233"), Some(0xA0AB_5111_2233));
        assert_eq!(address("a0:ab:51:11:22:33"), Some(0xA0AB_5111_2233));
        assert_eq!(address(" a0-ab-51-11-22-33 "), Some(0xA0AB_5111_2233));
        assert_eq!(address("A0AB5111223"), None);
        assert_eq!(address("A0AB511122334"), None);
        assert_eq!(address("A0AB5111223G"), None);
        assert_eq!(address("000000000000"), None);
        assert_eq!(address(""), None);
        // The pairing report holds it the other way round.
        let mut pairing = [0u8; 20];
        pairing[..7].copy_from_slice(&[0x09, 0x33, 0x22, 0x11, 0x51, 0xAB, 0xA0]);
        assert_eq!(pairing_address(&pairing), Some(0xA0AB_5111_2233));
        assert_eq!(pairing_address(&pairing[..6]), None);
        assert_eq!(pairing_address(&[0u8; 20]), None);
        assert_eq!(pairing_address(&[0x05, 1, 2, 3, 4, 5, 6]), None);
    }
}
