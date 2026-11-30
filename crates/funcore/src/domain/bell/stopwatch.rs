//! The stopwatch beside the bell: its time, its laps, its kept file and the words its lines tell.

use crate::base::time::NANOS_PER_SECOND;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

/// The stopwatch's directory in the safe.
pub const DIRECTORY: &str = ".r1metal/bell";
/// The file the stopwatch is kept in.
pub const FILE: &str = "stopwatch";
const MAX_LAPS: usize = 99;

const RUNNING: &str = "running";
const STOPPED: &str = "stopped";
const CENTIS_PER_SECOND: u64 = 100;
const NANOS_PER_CENTI: u64 = NANOS_PER_SECOND / CENTIS_PER_SECOND;
const MINUTES_PER_HOUR: u64 = 60;

// The state the stopwatch is in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Ready,
    Running,
    Stopped,
}

// A lap as it shows: its number, the time since the lap before, and its total.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Lap {
    pub(crate) number: usize,
    pub(crate) split_ns: u64,
    pub(crate) total_ns: u64,
}

/// The stopwatch's time, kept by the wall clock so that a sleep loses none of it.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Stopwatch {
    started_ns: Option<u64>,
    accumulated_ns: u64,
    laps: Vec<u64>,
}

impl Stopwatch {
    pub(crate) const fn is_running(&self) -> bool {
        self.started_ns.is_some()
    }

    pub(crate) const fn lap_count(&self) -> usize {
        self.laps.len()
    }

    pub(crate) fn lap(&self, index: usize) -> Option<Lap> {
        let total_ns = *self.laps.get(index)?;
        let before = if index == 0 { 0 } else { self.laps[index - 1] };
        Some(Lap { number: index + 1, split_ns: total_ns.saturating_sub(before), total_ns })
    }

    // The time it shows at `now_ns`, never less than it stood when the wall clock is set back.
    pub(crate) fn elapsed_ns(&self, now_ns: u64) -> u64 {
        self.started_ns
            .map_or(self.accumulated_ns, |started| self.accumulated_ns.saturating_add(now_ns.saturating_sub(started)))
    }

    fn state(&self) -> State {
        match (self.started_ns, self.accumulated_ns, self.laps.is_empty()) {
            (Some(_), _, _) => State::Running,
            (None, 0, true) => State::Ready,
            (None, _, _) => State::Stopped,
        }
    }

    // Starts it from zero or from where it stopped; none where it runs already.
    pub(crate) fn start(&mut self, now_ns: u64) -> Option<String> {
        if self.started_ns.is_some() {
            return None;
        }
        self.started_ns = Some(now_ns);
        Some(String::from("stopwatch: started"))
    }

    // Stops it at `now_ns`; none where it stands stopped.
    pub(crate) fn stop(&mut self, now_ns: u64) -> Option<String> {
        let started = self.started_ns.take()?;
        self.accumulated_ns = self.accumulated_ns.saturating_add(now_ns.saturating_sub(started));
        Some(format!("stopwatch: stopped at {}", to_time_text(self.accumulated_ns)))
    }

    // Marks a lap at `now_ns` while it runs; none where it stands stopped or holds `MAX_LAPS` laps.
    pub(crate) fn mark_lap(&mut self, now_ns: u64) -> Option<String> {
        if self.started_ns.is_none() || self.laps.len() >= MAX_LAPS {
            return None;
        }
        let total_ns = self.elapsed_ns(now_ns);
        self.laps.push(total_ns);
        Some(format!("stopwatch: lap {} at {}", self.laps.len(), to_time_text(total_ns)))
    }

    // Puts it back to zero with its laps while it stands stopped with time on it; none otherwise.
    pub(crate) fn reset(&mut self) -> Option<String> {
        if self.started_ns.is_some() || self.accumulated_ns == 0 && self.laps.is_empty() {
            return None;
        }
        (self.accumulated_ns, self.laps) = (0, Vec::new());
        Some(String::from("stopwatch: reset"))
    }

    // The word the screen and the bell's line call its state.
    pub(crate) fn to_word(&self) -> &'static str {
        match self.state() {
            State::Ready => "READY",
            State::Running => "RUNNING",
            State::Stopped => "STOPPED",
        }
    }

    // What the bell's line tells under its name, at `now_ns`.
    pub(crate) fn to_state_text(&self, now_ns: u64) -> String {
        let elapsed = self.elapsed_ns(now_ns);
        match self.state() {
            State::Ready => to_time_text(0),
            State::Running => format!("RUNNING {}", to_short_time(elapsed)),
            State::Stopped => format!("STOPPED {}", to_time_text(elapsed)),
        }
    }

    /// The text of the stopwatch's file.
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        match self.started_ns {
            Some(started) => {
                let _ = writeln!(text, "{RUNNING} {started} {}", self.accumulated_ns);
            }
            None => {
                let _ = writeln!(text, "{STOPPED} {}", self.accumulated_ns);
            }
        }
        for lap in &self.laps {
            let _ = writeln!(text, "{lap}");
        }
        text
    }

    /// The stopwatch a kept text holds; one whose first line does not read stands at zero.
    pub fn parse(text: &str) -> Stopwatch {
        let read = || {
            let mut lines = text.lines();
            let mut words = lines.next()?.split_whitespace();
            let (started_ns, accumulated_ns) = match words.next()? {
                RUNNING => (Some(words.next()?.parse().ok()?), words.next()?.parse().ok()?),
                STOPPED => (None, words.next()?.parse().ok()?),
                _ => return None,
            };
            if words.next().is_some() {
                return None;
            }
            let laps = lines.filter_map(|line| line.trim().parse().ok()).take(MAX_LAPS).collect();
            Some(Stopwatch { started_ns, accumulated_ns, laps })
        };
        read().unwrap_or_default()
    }

    /// The log line of the stopwatch read at a start.
    pub fn to_read_line(&self) -> String {
        format!("stopwatch: {} laps, as kept", self.laps.len())
    }

    /// The log line of the stopwatch written.
    pub fn to_kept_line(&self) -> String {
        format!("stopwatch: kept {} laps", self.laps.len())
    }
}

pub(crate) fn to_time_text(nanos: u64) -> String {
    let centis = nanos / NANOS_PER_CENTI;
    let (seconds, hundredths) = (centis / CENTIS_PER_SECOND, centis % CENTIS_PER_SECOND);
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    let hours = minutes / MINUTES_PER_HOUR;
    if hours > 0 {
        format!("{hours}:{:02}:{seconds:02}.{hundredths:02}", minutes % MINUTES_PER_HOUR)
    } else {
        format!("{minutes}:{seconds:02}.{hundredths:02}")
    }
}

fn to_short_time(nanos: u64) -> String {
    let seconds = nanos / NANOS_PER_SECOND;
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    let hours = minutes / MINUTES_PER_HOUR;
    if hours > 0 {
        format!("{hours}:{:02}:{seconds:02}", minutes % MINUTES_PER_HOUR)
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const T: u64 = 1_792_188_900 * NANOS_PER_SECOND;
    const SECOND: u64 = NANOS_PER_SECOND;

    fn running_at(started: u64, accumulated: u64, laps: Vec<u64>) -> Stopwatch {
        Stopwatch { started_ns: Some(started), accumulated_ns: accumulated, laps }
    }

    #[test]
    fn time_words() {
        let case = |nanos, text: &str| assert_eq!(to_time_text(nanos), text);
        case(0, "0:00.00");
        case(9_999_999, "0:00.00");
        case(10_000_000, "0:00.01");
        case(83 * SECOND + 450_000_000, "1:23.45");
        case(245 * SECOND + 120_000_000, "4:05.12");
        case(3_600 * SECOND, "1:00:00.00");
        case(3_661 * SECOND + 230_000_000, "1:01:01.23");
        assert_eq!(to_short_time(83 * SECOND + 999_999_999), "1:23", "whole seconds where it runs");
        assert_eq!(to_short_time(3_661 * SECOND), "1:01:01");
    }

    #[test]
    fn starts_and_stops_from_each_state() {
        let mut watch = Stopwatch::default();
        assert_eq!(watch.state(), State::Ready);
        assert_eq!(watch.stop(T), None, "a stopwatch stopped already");
        assert_eq!(watch.mark_lap(T), None, "a lap of a stopwatch stopped");
        assert_eq!(watch.reset(), None, "nothing to put back");
        assert_eq!(watch.start(T), Some("stopwatch: started".into()));
        assert_eq!(watch.state(), State::Running);
        assert_eq!(watch.start(T + SECOND), None, "started already");
        assert_eq!(watch.elapsed_ns(T + 5 * SECOND), 5 * SECOND);
        assert_eq!(watch.stop(T + 5 * SECOND), Some("stopwatch: stopped at 0:05.00".into()));
        assert_eq!(watch.state(), State::Stopped);
        assert_eq!(watch.elapsed_ns(T + 60 * SECOND), 5 * SECOND, "stopped time stands");
        assert_eq!(watch.start(T + 60 * SECOND), Some("stopwatch: started".into()), "starts where it stopped");
        assert_eq!(watch.elapsed_ns(T + 65 * SECOND), 10 * SECOND);
        assert_eq!(watch.reset(), None, "a running stopwatch is not put back");
        assert!(watch.stop(T + 65 * SECOND).is_some());
        assert_eq!(watch.reset(), Some("stopwatch: reset".into()));
        assert_eq!((watch.state(), watch.elapsed_ns(T)), (State::Ready, 0));
    }

    #[test]
    fn laps_splits_and_totals() {
        let mut watch = Stopwatch::default();
        watch.start(T);
        assert_eq!(watch.mark_lap(T + 12 * SECOND + 340_000_000), Some("stopwatch: lap 1 at 0:12.34".into()));
        assert_eq!(watch.mark_lap(T + 50 * SECOND), Some("stopwatch: lap 2 at 0:50.00".into()));
        assert_eq!(
            [watch.lap(0), watch.lap(1)],
            [
                Some(Lap { number: 1, split_ns: 12_340_000_000, total_ns: 12_340_000_000 }),
                Some(Lap { number: 2, split_ns: 50_000_000_000 - 12_340_000_000, total_ns: 50_000_000_000 })
            ]
        );
        assert_eq!(watch.lap(2), None);
        assert_eq!(watch.lap_count(), 2);
    }

    #[test]
    fn max_laps() {
        let mut watch = Stopwatch::default();
        watch.start(T);
        for lap in 0..MAX_LAPS {
            assert!(watch.mark_lap(T + lap as u64 * SECOND).is_some(), "lap {}", lap + 1);
        }
        assert_eq!(watch.lap_count(), MAX_LAPS);
        assert_eq!(watch.mark_lap(T + 100 * SECOND), None, "no lap past the last");
        assert_eq!(watch.lap_count(), MAX_LAPS);
    }

    #[test]
    fn file_round_trip() {
        let watch = running_at(T, 5 * SECOND, vec![12_340_000_000, 50 * SECOND]);
        let text = watch.to_text();
        assert_eq!(text, format!("running {T} 5000000000\n12340000000\n50000000000\n"));
        assert_eq!(Stopwatch::parse(&text), watch);
        let stopped = Stopwatch { started_ns: None, accumulated_ns: 245 * SECOND + 120_000_000, laps: Vec::new() };
        assert_eq!(Stopwatch::parse(&stopped.to_text()), stopped);
        assert_eq!(Stopwatch::default().to_text(), "stopped 0\n");
        assert_eq!(
            (watch.to_read_line(), watch.to_kept_line()),
            ("stopwatch: 2 laps, as kept".into(), "stopwatch: kept 2 laps".into())
        );
    }

    #[test]
    fn unread_file_stands_at_zero() {
        for text in ["", "nonsense\n1\n", "running\n", "running 5\n", "stopped\n", "running 5 6 7\n", "ran 5\n"] {
            assert_eq!(Stopwatch::parse(text), Stopwatch::default(), "{text:?}");
        }
        assert_eq!(
            Stopwatch::parse("stopped 1000\nbad\n2000\n"),
            Stopwatch { started_ns: None, accumulated_ns: 1000, laps: vec![2000] },
            "a lap line that does not read is passed over"
        );
    }

    #[test]
    fn wall_clock_set_back_shows_no_less() {
        let mut watch = running_at(T + 60 * SECOND, 5 * SECOND, Vec::new());
        assert_eq!(watch.elapsed_ns(T), 5 * SECOND, "a wall clock behind the start adds nothing");
        assert_eq!(watch.elapsed_ns(T + 65 * SECOND), 10 * SECOND);
        assert_eq!(watch.elapsed_ns(T + 60 * SECOND + 5 * SECOND), 10 * SECOND);
        watch.started_ns = None;
        assert_eq!(watch.elapsed_ns(T), 5 * SECOND, "stopped time does not follow the wall clock");
    }

    #[test]
    fn time_across_a_sleep() {
        let watch = running_at(T, 3 * SECOND, vec![2 * SECOND]);
        let read = Stopwatch::parse(&watch.to_text());
        assert_eq!(read.elapsed_ns(T + 3_600 * SECOND), 3_603 * SECOND, "the sleep's time is kept");
        assert_eq!(read.state(), State::Running);
        assert_eq!(read.lap(0).map(|lap| lap.total_ns), Some(2 * SECOND));
    }

    #[test]
    fn state_words() {
        let mut watch = Stopwatch::default();
        assert_eq!(watch.to_word(), "READY");
        assert_eq!(watch.to_state_text(T), "0:00.00");
        watch.start(T);
        assert_eq!((watch.to_word(), watch.to_state_text(T + 83 * SECOND)), ("RUNNING", "RUNNING 1:23".into()));
        watch.stop(T + 245 * SECOND + 120_000_000);
        assert_eq!((watch.to_word(), watch.to_state_text(T + 999 * SECOND)), ("STOPPED", "STOPPED 4:05.12".into()));
    }
}
