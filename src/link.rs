//! Whether a Bluetooth link can carry the haptics stream (`bluetooth_min_rate`).
//!
//! A DualSense on a good link sends 250 or more input reports a second. A link far below that (seen: about 33 a
//! second, in steps of ~30 ms, on a USB adapter that keeps the pad on a power-saving schedule) has no room for the
//! stream's reports either: they crowd the pad's input out, and its controls drop every time it vibrates. So the
//! input reports of a connection's first [`Check::SPAN`] are counted before haptics stream over it ([`Check`]), and
//! while they stream the input is watched ([`Watch`]): if it stops, so does the stream. A pad that is not streamed
//! to keeps its own rumble.
//!
//! Ported from VODKA pull request 518 (swad231), where the layer's own reader does the counting; here a second
//! reader of ours does ([`crate::pad::Reader`]).

use std::time::{Duration, Instant};

/// What [`Check`] makes of the link.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// Not long enough yet.
    Pending,
    /// Input reports a second, at or above the minimum.
    Fast(f64),
    /// Input reports a second, below the minimum.
    Slow(f64),
}

/// How often the pad's input reports arrive at the start of a connection.
#[derive(Default)]
pub struct Check {
    first: Option<Instant>,
    reports: u32,
}

impl Check {
    pub const SPAN: Duration = Duration::from_secs(2);
    /// The fewest input reports a second the stream is tried on, unless the ini says otherwise.
    pub const MIN_RATE: u32 = 100;

    pub fn new() -> Check {
        Check::default()
    }

    /// Whether any report came.
    pub fn seen(&self) -> bool {
        self.first.is_some()
    }

    /// One more input report at `now`; the verdict once [`Self::SPAN`] passed since the first.
    pub fn report(&mut self, now: Instant, min_rate: f64) -> Verdict {
        let first = *self.first.get_or_insert(now);
        self.reports = self.reports.saturating_add(1);
        let span = now.saturating_duration_since(first);
        if span < Self::SPAN {
            return Verdict::Pending;
        }
        // Intervals between reports over the time they took.
        Self::verdict(f64::from(self.reports - 1) / span.as_secs_f64(), min_rate)
    }

    /// Without a report at `now`: a link whose reports stopped coming, or come so rarely that none closed the span,
    /// is judged by those it brought once twice the span passed.
    pub fn overdue(&self, now: Instant, min_rate: f64) -> Verdict {
        match self.first {
            Some(first) if now.saturating_duration_since(first) >= Self::SPAN * 2 => {
                let span = now.saturating_duration_since(first);
                Self::verdict(f64::from(self.reports.saturating_sub(1)) / span.as_secs_f64(), min_rate)
            }
            _ => Verdict::Pending,
        }
    }

    fn verdict(rate: f64, min_rate: f64) -> Verdict {
        if rate >= min_rate { Verdict::Fast(rate) } else { Verdict::Slow(rate) }
    }
}

/// The pad's input while the stream plays.
pub struct Watch {
    last: Instant,
}

impl Watch {
    /// Input silent this long while the stream writes: the link cannot carry both.
    pub const STALL: Duration = Duration::from_millis(150);

    pub fn new(now: Instant) -> Watch {
        Watch { last: now }
    }

    /// An input report came at `now`.
    pub fn seen(&mut self, now: Instant) {
        self.last = now;
    }

    /// Whether the input has been silent for [`Self::STALL`] at `now`.
    pub fn stalled(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last) >= Self::STALL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The verdict for a report every `every`, and how long it took.
    fn run(every: Duration) -> (Verdict, Duration) {
        let start = Instant::now();
        let (mut check, mut at) = (Check::new(), start);
        loop {
            match check.report(at, f64::from(Check::MIN_RATE)) {
                Verdict::Pending => at += every,
                verdict => return (verdict, at - start),
            }
        }
    }

    #[test]
    fn a_slow_link_is_told_from_a_fast_one_after_two_seconds() {
        // A good link: a report every 4 ms, 250 a second.
        let (verdict, took) = run(Duration::from_millis(4));
        assert!(matches!(verdict, Verdict::Fast(rate) if (rate - 250.0).abs() < 1.0), "{verdict:?}");
        assert!(took >= Check::SPAN && took < Check::SPAN + Duration::from_millis(10));
        // The adapter VODKA #518 saw: one every ~30 ms, 33 a second.
        let (verdict, _) = run(Duration::from_millis(30));
        assert!(matches!(verdict, Verdict::Slow(rate) if (rate - 33.3).abs() < 1.0), "{verdict:?}");
        // Nothing is decided before the span, however fast the reports come.
        let (mut check, start) = (Check::new(), Instant::now());
        assert!(!check.seen());
        for i in 0..1000 {
            assert_eq!(check.report(start + Duration::from_micros(i), 100.0), Verdict::Pending);
        }
        assert!(check.seen());
    }

    #[test]
    fn a_link_whose_reports_stop_is_judged_by_those_it_brought() {
        let start = Instant::now();
        let mut check = Check::new();
        // No report at all: nothing to judge by, however long.
        assert_eq!(check.overdue(start + Duration::from_secs(60), 100.0), Verdict::Pending);
        // 300 in the first second, then silence.
        for i in 0..300u64 {
            assert_eq!(check.report(start + Duration::from_micros(i * 3333), 100.0), Verdict::Pending);
        }
        assert_eq!(check.overdue(start + Duration::from_secs(3), 100.0), Verdict::Pending);
        let verdict = check.overdue(start + Duration::from_secs(4), 100.0);
        assert!(matches!(verdict, Verdict::Slow(rate) if (rate - 74.75).abs() < 0.1), "{verdict:?}");
        // With no minimum every link is fast enough.
        assert!(matches!(check.overdue(start + Duration::from_secs(4), 0.0), Verdict::Fast(_)));
    }

    #[test]
    fn the_stream_stops_once_the_input_has_been_silent_for_150_ms() {
        let start = Instant::now();
        let mut watch = Watch::new(start);
        assert!(!watch.stalled(start + Duration::from_millis(149)));
        assert!(watch.stalled(start + Duration::from_millis(150)));
        watch.seen(start + Duration::from_millis(140));
        assert!(!watch.stalled(start + Duration::from_millis(280)));
        assert!(watch.stalled(start + Duration::from_millis(300)));
    }
}
