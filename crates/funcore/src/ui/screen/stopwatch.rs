//! The stopwatch's screen: its time large under the bar, and its laps under that.

use super::bar::BarWords;
use super::{Screen, View};
use crate::base::time::NANOS_PER_SECOND;
use crate::domain::bell::stopwatch::{self, Stopwatch};
use crate::domain::scene::STOPWATCH;
use crate::gfx::Rect;
use crate::ui::Ui;
use crate::ui::grid::Grid;
use crate::ui::item::Item;
use crate::ui::view::lines::List;
use crate::ui::{FORWARD, HOLD_TO_TALK_NS};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub(crate) struct Watch {
    state: Stopwatch,
    pub(crate) grid: Grid,
    pub(in crate::ui) is_changed: bool,
    // The wall moment the button went down, for a hold that marks a lap or resets it.
    pub(in crate::ui) hold_ns: Option<u64>,
    // The state text the bell's line last showed.
    shown: String,
    lines: Vec<String>,
}

impl Watch {
    pub(crate) fn new() -> Watch {
        Watch {
            state: Stopwatch::default(),
            grid: Grid::empty(),
            is_changed: false,
            hold_ns: None,
            shown: String::new(),
            lines: Vec::new(),
        }
    }
}

impl Ui {
    pub(in crate::ui) fn now_wall_ns(&self) -> Option<u64> {
        self.wall_ns.or_else(|| self.utc.map(|seconds| seconds * NANOS_PER_SECOND))
    }

    pub fn set_wall_ns(&mut self, now_ns: u64) {
        self.wall_ns = Some(now_ns);
    }

    pub(super) fn open_stopwatch(&mut self) {
        self.depart(FORWARD);
        let count = self.watch.state.lap_count();
        self.show_lines(List::Stopwatch, count, Some(0));
        self.screen = Some(Screen::Stopwatch);
    }

    fn lay_watch_list(&mut self) {
        let count = self.watch.state.lap_count();
        let selection = self.watch.grid.selection.min(count.saturating_sub(1));
        self.show_lines(List::Stopwatch, count, Some(selection));
    }

    pub(super) fn stopwatch_bell_item(&self) -> Item {
        let now = self.now_wall_ns().unwrap_or(0);
        Item::lead(STOPWATCH, self.watch.state.to_state_text(now))
    }

    pub(in crate::ui) fn stopwatch_item(&self, index: usize) -> Option<Item> {
        let count = self.watch.state.lap_count();
        let lap = self.watch.state.lap(count.checked_sub(index + 1)?)?;
        let split = stopwatch::to_time_text(lap.split_ns);
        let total = stopwatch::to_time_text(lap.total_ns);
        Some(Item::lead(format!("LAP {}", lap.number), format!("{split}, {total}")))
    }

    pub(super) fn wheel_watch(&mut self, detents: i32) {
        self.wheel_lines(List::Stopwatch, detents);
    }

    // Starts or stops it at the moment the button was let go, never when its click acted.
    pub(super) fn click_stopwatch(&mut self, release_ns: Option<u64>) {
        let Some(at) = release_ns.or_else(|| self.now_wall_ns()) else {
            return;
        };
        let line = if self.watch.state.is_running() { self.watch.state.stop(at) } else { self.watch.state.start(at) };
        if let Some(line) = line {
            self.watch.lines.push(line);
            self.watch.is_changed = true;
        }
    }

    // A hold reaches `HOLD_TO_TALK_NS` at the press's wall moment plus that wait: it marks a lap while it runs, else resets it.
    pub(in crate::ui) fn watch_hold_due(&self) -> Option<u64> {
        let start = self.hold_start?;
        (self.screen == Some(Screen::Stopwatch) && self.pressed_on == Some(Some(Screen::Stopwatch)))
            .then_some(start.saturating_add(HOLD_TO_TALK_NS))
    }

    pub(in crate::ui) fn hold_watch(&mut self, now_ns: u64) {
        let Some(due) = self.watch_hold_due().filter(|due| now_ns >= *due) else {
            return;
        };
        self.hold_start = None;
        let at = self.watch.hold_ns.unwrap_or(due).saturating_add(HOLD_TO_TALK_NS);
        let line = if self.watch.state.is_running() { self.watch.state.mark_lap(at) } else { self.watch.state.reset() };
        if let Some(line) = line {
            self.watch.lines.push(line);
            self.watch.is_changed = true;
            self.lay_watch_list();
        }
    }

    // The bell's line follows a running stopwatch's seconds; the stopwatch's own digits are drawn every frame.
    pub(in crate::ui) fn tick_watch(&mut self) -> bool {
        let text = self.watch.state.to_state_text(self.now_wall_ns().unwrap_or(0));
        if self.watch.shown == text {
            return false;
        }
        self.watch.shown = text;
        if self.screen == Some(Screen::Bell) {
            self.deal_lines(List::Bell, |_| true);
        }
        true
    }

    pub(in crate::ui) fn is_watch_moving(&self) -> bool {
        self.watch.state.is_running() && matches!(self.screen, Some(Screen::Stopwatch | Screen::Bell))
    }

    pub(in crate::ui) fn watch_grid(&self) -> Grid {
        let room = self.ruler.under_bar();
        let top = room.y + self.ruler.large() * 2 + self.ruler.gap;
        let height = (room.h - (top - room.y)).max(0);
        let rows = self.look().list.page_rows(&self.ruler).max(1);
        let area = Rect::new(room.x, top, room.w, height);
        self.style_grid(Grid::new(&self.ids, area, self.ruler.height, self.ruler.gap, 1, rows))
    }

    /// Takes the stopwatch an earlier run kept; true if the screen changed.
    #[must_use]
    pub fn recall_stopwatch(&mut self, kept: Stopwatch) -> bool {
        let is_changed = self.watch.state != kept;
        if !self.watch.is_changed {
            self.watch.state = kept;
        }
        self.watch.shown = self.watch.state.to_state_text(self.now_wall_ns().unwrap_or(0));
        if self.screen == Some(Screen::Stopwatch) {
            self.lay_watch_list();
        }
        if self.screen == Some(Screen::Bell) {
            self.deal_lines(List::Bell, |_| true);
        }
        is_changed && matches!(self.screen, Some(Screen::Bell | Screen::Stopwatch))
    }

    /// The stopwatch to keep, where it changed since it was last taken, once what an earlier run kept is read.
    pub fn take_changed_stopwatch(&mut self) -> Option<Stopwatch> {
        if !self.watch.is_changed || !self.are_settled() {
            return None;
        }
        self.watch.is_changed = false;
        Some(self.watch.state.clone())
    }

    /// The log lines of the stopwatch's starts, stops, laps and resets since this was last taken.
    pub fn take_stopwatch_lines(&mut self) -> Vec<String> {
        core::mem::take(&mut self.watch.lines)
    }

    pub(super) fn view_stopwatch<'a>(&'a self, word: &'a mut String) -> View<'a> {
        let now = self.now_wall_ns().unwrap_or(0);
        word.clear();
        word.push_str(&stopwatch::to_time_text(self.watch.state.elapsed_ns(now)));
        let time: &'a str = word;
        let words = BarWords { status: Some(self.watch.state.to_word()), ..BarWords::default() };
        View::Stopwatch { name: STOPWATCH, words, time }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::pixel::PixelFormat;
    use crate::input::Event;
    use crate::ui::screen::input::DOUBLE_CLICK_NS;
    use alloc::vec::Vec;

    const T: u64 = 1_000_000_000;
    const WALL: u64 = 1_792_188_900 * NANOS_PER_SECOND;

    fn fresh() -> Ui {
        let mut ui = Ui::new(480, 640, PixelFormat::XRGB8888, Vec::new());
        let _ = ui.set_time(WALL / NANOS_PER_SECOND);
        ui.set_wall_ns(WALL);
        ui.open_stopwatch();
        ui
    }

    fn click(ui: &mut Ui, at: u64) {
        ui.set_wall_ns(WALL + at);
        ui.handle(Event::PttDown, T + at / NANOS_PER_SECOND);
        ui.handle(Event::PttUp, T + at / NANOS_PER_SECOND);
    }

    #[test]
    fn click_starts_at_the_release_not_after_the_wait() {
        let mut ui = fresh();
        click(&mut ui, 5 * NANOS_PER_SECOND);
        assert!(!ui.watch.state.is_running(), "nothing acts while the wait runs");
        assert!(ui.tick(T + 5 * NANOS_PER_SECOND + DOUBLE_CLICK_NS).is_none());
        assert!(ui.watch.state.is_running());
        assert_eq!(
            ui.watch.state.elapsed_ns(WALL + 5 * NANOS_PER_SECOND),
            0,
            "the start is the instant the button came up, not the click's act a wait later"
        );
        assert_eq!(ui.watch.state.elapsed_ns(WALL + 65 * NANOS_PER_SECOND), 60 * NANOS_PER_SECOND);
    }

    #[test]
    fn next_click_stops_at_its_release() {
        let mut ui = fresh();
        click(&mut ui, 0);
        ui.tick(T + DOUBLE_CLICK_NS);
        click(&mut ui, 10 * NANOS_PER_SECOND);
        ui.tick(T + 10 * NANOS_PER_SECOND + DOUBLE_CLICK_NS);
        assert!(!ui.watch.state.is_running());
        assert_eq!(ui.watch.state.elapsed_ns(WALL + 100 * NANOS_PER_SECOND), 10 * NANOS_PER_SECOND);
    }

    #[test]
    fn hold_marks_a_lap_at_the_hold_and_resets_when_stopped() {
        let mut ui = fresh();
        click(&mut ui, 0);
        ui.tick(T + DOUBLE_CLICK_NS);
        ui.set_wall_ns(WALL + 3 * NANOS_PER_SECOND);
        ui.handle(Event::PttDown, T + 3 * NANOS_PER_SECOND);
        assert!(ui.tick(T + 3 * NANOS_PER_SECOND + HOLD_TO_TALK_NS - 1).is_none());
        assert_eq!(ui.watch.state.lap_count(), 0, "not before the wait");
        ui.tick(T + 3 * NANOS_PER_SECOND + HOLD_TO_TALK_NS);
        assert_eq!(ui.watch.state.lap_count(), 1);
        assert_eq!(
            ui.watch.state.lap(0).map(|lap| lap.total_ns),
            Some(3 * NANOS_PER_SECOND + HOLD_TO_TALK_NS),
            "the moment the hold reached the wait, not the tick that found it"
        );
        ui.handle(Event::PttUp, T + 4 * NANOS_PER_SECOND);
        assert_eq!(ui.watch.state.lap_count(), 1, "the release after a hold is no click");
        click(&mut ui, 10 * NANOS_PER_SECOND);
        ui.tick(T + 10 * NANOS_PER_SECOND + DOUBLE_CLICK_NS);
        assert!(!ui.watch.state.is_running(), "a click stops it");
        ui.set_wall_ns(WALL + 20 * NANOS_PER_SECOND);
        ui.handle(Event::PttDown, T + 20 * NANOS_PER_SECOND);
        ui.tick(T + 20 * NANOS_PER_SECOND + HOLD_TO_TALK_NS);
        assert_eq!(ui.watch.state.lap_count(), 0);
        assert_eq!(ui.watch.state.elapsed_ns(WALL + 20 * NANOS_PER_SECOND), 0, "a hold stopped it back to zero");
        assert_eq!(
            ui.take_stopwatch_lines(),
            [
                String::from("stopwatch: started"),
                String::from("stopwatch: lap 1 at 0:03.38"),
                String::from("stopwatch: stopped at 0:10.00"),
                String::from("stopwatch: reset")
            ],
            "the log lines of each act"
        );
    }

    #[test]
    fn double_click_starts_nothing() {
        let mut ui = fresh();
        ui.set_wall_ns(WALL);
        let at = T;
        ui.handle(Event::PttDown, at);
        ui.handle(Event::PttUp, at + 10_000_000);
        ui.handle(Event::PttDown, at + 100_000_000);
        ui.handle(Event::PttUp, at + 120_000_000);
        ui.tick(at + 10_000_000 + DOUBLE_CLICK_NS + 1);
        assert!(!ui.watch.state.is_running(), "a double click darkens and starts nothing");
        assert!(ui.is_dark());
    }

    #[test]
    fn back_returns_to_the_bell_line() {
        let mut ui = fresh();
        ui.screen = Some(Screen::Bell);
        ui.bells.list.choose(0);
        ui.pick_bell();
        assert_eq!(ui.screen, Some(Screen::Stopwatch));
        ui.go_back(T);
        assert_eq!(ui.screen, Some(Screen::Bell));
        assert_eq!(ui.bells.list.selection, 0, "back on the line that opened it");
    }
}
