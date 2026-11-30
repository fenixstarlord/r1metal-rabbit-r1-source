use super::bar::BarWords;
use super::voice::{RequestLine, VoiceId};
use super::{Screen, View, seconds_since};
use crate::base::time::{NANOS_PER_SECOND, write_duration};
use crate::domain::aloud::ReadingSource;
use crate::domain::aloud::Words;
use crate::domain::aloud::state::ReadingRequest;
use crate::domain::scene::TO_DO;
use crate::domain::todo::{self, Chore, Item, REFRESH_EVERY, Report, Standing};
use crate::domain::voice::{Bid, Phase};
use crate::ui::Ui;
use crate::ui::grid::Grid;
use crate::ui::item::{Aside, Item as LineItem};
use crate::ui::robot::Reaction;
use crate::ui::view::lines::List;
use crate::ui::words::{LISTENING, TRANSCRIBING, WHAT_YOU_SAY, cause_word};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

pub(super) const ICONS: [&str; 0] = [];
const ADD: &str = "ADD";
const HOLD_AND_SAY: &str = "HOLD AND SAY IT";
const HERMES_ASKS: &str = "HERMES ASKS";
const CLICK_AGAIN_DONE: &str = "CLICK AGAIN: DONE";
const NONE_OPEN: &str = "NONE OPEN";
const LOADING: &str = "LOADING";
const ADDING: &str = "ADDING";
// The added title stands on the bar this long.
const ADDED_NS: u64 = 4 * NANOS_PER_SECOND;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Ask,
    Add,
    Item(usize),
}

pub(crate) struct Todo {
    pub(crate) list: Grid,
    items: Vec<Item>,
    ask: Option<String>,
    added: Option<(String, u64)>,
    failure: Option<String>,
    is_loading: bool,
    // The item a first click armed, by its line.
    pub(in crate::ui) armed: Option<usize>,
    next_refresh_ns: u64,
    count_word: String,
    pub(super) request: RequestLine<Standing>,
    bids: Vec<Bid<Chore>>,
    reading: super::Round,
    reading_words: Vec<String>,
    reading_phase: Phase,
}

impl Todo {
    pub(crate) fn new() -> Todo {
        Todo {
            list: Grid::empty(),
            items: Vec::new(),
            ask: None,
            added: None,
            failure: None,
            is_loading: false,
            armed: None,
            next_refresh_ns: 0,
            count_word: String::from(NONE_OPEN),
            request: RequestLine::new(),
            bids: Vec::new(),
            reading: super::Round::default(),
            reading_words: Vec::new(),
            reading_phase: Phase::Idle,
        }
    }

    fn set_items(&mut self, items: Vec<Item>) {
        self.items = items;
        self.update_count();
        if self.armed.is_some_and(|line| line >= self.line_count()) {
            self.armed = None;
        }
    }

    fn update_count(&mut self) {
        self.count_word.clear();
        let _ = match self.items.len() {
            0 => self.count_word.write_str(NONE_OPEN),
            1 => self.count_word.write_str("1 OPEN"),
            count => write!(self.count_word, "{count} OPEN"),
        };
    }

    // The ask line, where Hermes asked one, stands above the line that adds.
    fn line_count(&self) -> usize {
        1 + self.items.len() + usize::from(self.ask.is_some())
    }

    // The line that takes what is said: under Hermes's question, where it asked one.
    pub(super) fn add_line(&self) -> usize {
        usize::from(self.ask.is_some())
    }

    fn line(&self, index: usize) -> Option<Row> {
        let offset = usize::from(self.ask.is_some());
        match index {
            at if at < offset => Some(Row::Ask),
            at if at == offset => Some(Row::Add),
            at => at.checked_sub(offset + 1).filter(|at| *at < self.items.len()).map(Row::Item),
        }
    }

    fn begin_reading(&mut self, words: &str) {
        self.reading.begin();
        self.reading_words = alloc::vec![String::from(words)];
        self.reading_phase = Phase::Connecting;
    }

    fn hush_reading(&mut self) {
        (self.reading, self.reading_words, self.reading_phase) = (super::Round::default(), Vec::new(), Phase::Idle);
    }

    fn added_due(&self) -> Option<u64> {
        self.added.as_ref().map(|(_, due)| *due)
    }

    fn expire_added(&mut self, now_ns: u64) -> bool {
        let is_due = self.added.as_ref().is_some_and(|(_, due)| now_ns >= *due);
        if is_due {
            self.added = None;
        }
        is_due
    }

    // The bar's word under `TO DO`: what the voice does, then what was added, then why it failed or that it loads.
    fn write_status(&self, now_ns: u64, text: &mut String) -> bool {
        let voice = &self.request.voice;
        match voice.phase {
            Phase::Idle => {}
            Phase::Failed(cause) => {
                text.push_str(cause_word(cause));
                return true;
            }
            Phase::Listening => {
                let seconds = voice.stopwatch.start_ns.map_or(0, |start| seconds_since(start, now_ns));
                text.push_str(LISTENING);
                text.push(' ');
                write_duration(text, seconds);
                return true;
            }
            Phase::Writing => {
                text.push_str(TRANSCRIBING);
                return true;
            }
            Phase::Waking | Phase::Connecting | Phase::Thinking | Phase::Searching | Phase::Speaking => {
                text.push_str(ADDING);
                return true;
            }
        }
        if let Some((added, _)) = &self.added {
            text.push_str(added);
            return true;
        }
        if let Some(failure) = &self.failure {
            text.push_str(failure);
            return true;
        }
        if self.is_loading {
            text.push_str(LOADING);
            return true;
        }
        false
    }
}

impl Ui {
    pub(super) fn does_todo_show(&self) -> bool {
        self.screen == Some(Screen::ToDo)
    }

    pub(super) fn open_todo(&mut self) {
        (self.todo.armed, self.todo.next_refresh_ns) = (None, 0);
        self.todo.is_loading = true;
        let count = self.todo.line_count();
        self.show_lines(List::ToDo, count, Some(0));
        self.screen = Some(Screen::ToDo);
    }

    fn lay_todo_list(&mut self) {
        let count = self.todo.line_count();
        let selection = self.todo.list.selection.min(count.saturating_sub(1));
        self.show_lines(List::ToDo, count, Some(selection));
    }

    pub(in crate::ui) fn todo_item(&self, index: usize) -> Option<LineItem> {
        let item = match self.todo.line(index)? {
            Row::Ask => LineItem::new(HERMES_ASKS, self.todo.ask.clone()?),
            Row::Add if self.todo.request.voice.is_listening() => {
                LineItem::new(ADD, WHAT_YOU_SAY).with_recording().with_aside(Aside::Meter)
            }
            Row::Add => LineItem::new(ADD, HOLD_AND_SAY).with_recording(),
            Row::Item(at) => {
                let item = self.todo.items.get(at)?;
                let word = if self.todo.armed == Some(index) {
                    String::from(CLICK_AGAIN_DONE)
                } else {
                    todo::to_due_text(item.due, self.settings.offset)
                };
                LineItem::lead(item.title.clone(), word)
            }
        };
        Some(item)
    }

    /// A click on the line that adds records until the next, as a hold does; one on an item arms it, and the next completes it.
    pub(super) fn pick_todo(&mut self, now_ns: u64) {
        if self.release_request(super::voice::RequestList::ToDo) {
            return;
        }
        let Some(line) = self.todo.line(self.todo.list.selection) else {
            return self.swing_line();
        };
        let standing = self.todo_standing();
        match line {
            Row::Ask => self.swing_line(),
            Row::Add => self.press_request(super::voice::RequestList::ToDo),
            Row::Item(at) => {
                let Some(item) = self.todo.items.get(at).cloned() else {
                    return self.swing_line();
                };
                if self.todo.armed == Some(self.todo.list.selection) {
                    self.todo.armed = None;
                    let items: Vec<Item> = self.todo.items.iter().filter(|kept| kept.id != item.id).cloned().collect();
                    self.todo.set_items(items);
                    self.todo.bids.push(Bid::Job(Chore::Complete { id: item.id, standing }));
                    self.react(Reaction::Nod, now_ns);
                    self.lay_todo_list();
                } else {
                    self.todo.armed = Some(self.todo.list.selection);
                    self.deal_lines(List::ToDo, |_| true);
                }
            }
        }
    }

    pub(super) fn wheel_todo(&mut self, detents: i32) {
        if self.todo.armed.take().is_some() {
            self.deal_lines(List::ToDo, |_| true);
        }
        self.wheel_lines(List::ToDo, detents);
    }

    /// The standing the To Do's requests go to.
    pub(super) fn todo_standing(&self) -> Standing {
        Standing {
            address: self.settings.hermes_service,
            profile: self.settings.hermes_profile,
            offset: self.settings.offset,
        }
    }

    /// The bids the To Do's screen and its clock made since this was last taken.
    pub fn take_todo_bids(&mut self, now_ns: u64) -> Vec<Bid<Chore>> {
        let mut bids: Vec<Bid<Chore>> = self
            .todo
            .request
            .take_bids()
            .into_iter()
            .map(|bid| match bid {
                Bid::Job(standing) => Bid::Job(Chore::Standing(standing)),
                Bid::Listen => Bid::Listen,
                Bid::Overhear => Bid::Overhear,
                Bid::Drop => Bid::Drop,
                Bid::Send => Bid::Send,
                Bid::Text(text) => Bid::Text(text),
            })
            .collect();
        bids.append(&mut self.todo.bids);
        if self.does_todo_show() && self.is_awake() && now_ns >= self.todo.next_refresh_ns {
            self.todo.next_refresh_ns = now_ns + REFRESH_EVERY.as_secs() * NANOS_PER_SECOND;
            bids.push(Bid::Job(Chore::Refresh(self.todo_standing())));
        }
        bids
    }

    /// Takes the To Do's report: the list, Hermes's answer, why the list failed and how the list stands; true if the screen changed.
    #[must_use]
    pub fn take_todo_report(&mut self, report: Report, now_ns: u64) -> bool {
        let has_new_phase = self.take_phase(VoiceId::ToDo, report.phase, now_ns);
        let mut is_changed = has_new_phase && self.does_todo_show();
        if let Some(items) = report.items {
            self.todo.set_items(items);
            is_changed |= self.does_todo_show();
        }
        is_changed |= self.todo.is_loading != report.is_loading && self.does_todo_show();
        self.todo.is_loading = report.is_loading;
        if let Some(failure) = report.failure {
            self.todo.failure = Some(failure);
            is_changed |= self.does_todo_show();
        }
        if let Some(title) = report.added {
            self.todo.added = Some((todo::to_added_line(&title), now_ns + ADDED_NS));
            self.todo.ask = None;
            self.todo.hush_reading();
            self.react(Reaction::Nod, now_ns);
            is_changed = true;
        }
        if let Some(ask) = report.ask {
            self.todo.begin_reading(&ask);
            self.todo.ask = Some(ask);
            is_changed |= self.does_todo_show();
        }
        if is_changed && self.does_todo_show() {
            self.lay_todo_list();
        }
        is_changed
    }

    /// True where the added title's time is up.
    pub(in crate::ui) fn todo_added_due(&self) -> Option<u64> {
        self.todo.added_due()
    }

    /// Lets go of the added title once its time is up; true if it showed.
    pub fn tick_todo(&mut self, now_ns: u64) -> bool {
        self.todo.expire_added(now_ns) && self.does_todo_show()
    }

    /// The word the tree's line tells: how many are open.
    pub(super) fn write_todo_word(&self, text: &mut String) {
        text.push_str(&self.todo.count_word);
    }

    /// The reading of Hermes's question, where the To Do shows and it reads.
    pub(super) fn todo_reading_request(&self) -> Option<ReadingRequest<'_>> {
        let round = self.todo.reading.current().filter(|_| self.does_todo_show() && self.is_awake())?;
        Some(ReadingRequest {
            round,
            source: ReadingSource::Todo,
            is_held: false,
            words: Some(Words::Arrived(&self.todo.reading_words)),
        })
    }

    /// Takes how the reading of the question stands; true if the screen changed.
    #[must_use]
    pub fn set_todo_reading_phase(&mut self, round: u32, phase: Phase, now_ns: u64) -> bool {
        if !self.todo.reading.note_phase(round, self.todo.reading_phase, phase) {
            return false;
        }
        self.todo.reading_phase = phase;
        if matches!(phase, Phase::Failed(_)) {
            self.react(Reaction::Slump, now_ns);
        }
        self.does_todo_show()
    }

    pub(super) fn view_todo<'a>(&'a self, word: &'a mut String, now_ns: u64) -> View<'a> {
        let has_status = self.todo.write_status(now_ns, word);
        let words = BarWords {
            status: has_status.then_some(word.as_str()),
            subject: Some(self.todo.count_word.as_str()),
            ..BarWords::default()
        };
        View::Lines { list: List::ToDo, name: TO_DO, words }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::pixel::PixelFormat;
    use crate::domain::settings::Settings;
    use crate::input::Event;
    use alloc::vec;

    fn fresh_ui() -> Ui {
        let mut ui = Ui::new(480, 960, PixelFormat::XRGB8888, Vec::new());
        let settings = Settings { hermes_service: Some("10.2.0.5:8642".parse().unwrap()), ..Settings::default() };
        let _ = ui.set_settings(settings);
        ui.open_todo();
        ui
    }

    fn item(id: &str, title: &str, due: Option<u64>) -> Item {
        Item { id: String::from(id), title: String::from(title), due }
    }

    #[test]
    fn lines_put_the_add_first_and_the_ask_above_it() {
        let mut ui = fresh_ui();
        assert_eq!(ui.todo_item(0).map(|line| line.name), Some(String::from("ADD")));
        let _ = ui.take_todo_report(
            Report { items: Some(vec![item("a", "Call the plumber", None)]), ..Report::default() },
            0,
        );
        assert_eq!(
            ui.todo_item(1).map(|line| (line.name, line.word)),
            Some((String::from("Call the plumber"), String::new()))
        );
        let _ = ui.take_todo_report(Report { ask: Some(String::from("Which plumber?")), ..Report::default() }, 0);
        assert_eq!(
            ui.todo_item(0).map(|line| (line.name, line.word)),
            Some((String::from("HERMES ASKS"), String::from("Which plumber?")))
        );
        assert_eq!(ui.todo_item(1).map(|line| line.name), Some(String::from("ADD")));
        assert_eq!(ui.todo_item(2).map(|line| line.name), Some(String::from("Call the plumber")));
    }

    #[test]
    fn click_arms_and_the_second_completes() {
        let mut ui = fresh_ui();
        let _ = ui.take_todo_report(
            Report { items: Some(vec![item("a", "Call the plumber", None)]), ..Report::default() },
            0,
        );
        ui.todo.list.choose(1);
        ui.pick_todo(0);
        assert_eq!(ui.todo_item(1).map(|line| line.word), Some(String::from("CLICK AGAIN: DONE")));
        ui.pick_todo(0);
        assert_eq!(ui.todo.items.len(), 0, "the item leaves the list at once");
        assert!(matches!(ui.todo.bids.last(), Some(Bid::Job(Chore::Complete { .. }))));
    }

    #[test]
    fn wheel_disarms() {
        let mut ui = fresh_ui();
        let _ = ui.take_todo_report(
            Report { items: Some(vec![item("a", "Call the plumber", None)]), ..Report::default() },
            0,
        );
        ui.todo.list.choose(1);
        ui.pick_todo(0);
        ui.wheel_todo(-1);
        assert!(ui.todo.armed.is_none(), "turning the wheel away disarms");
    }

    #[test]
    fn opening_asks_at_once_and_every_minute() {
        let mut ui = fresh_ui();
        let bids = ui.take_todo_bids(0);
        assert!(matches!(bids.last(), Some(Bid::Job(Chore::Refresh(_)))), "the list is fetched at once");
        assert!(ui.take_todo_bids(1).iter().all(|bid| !matches!(bid, Bid::Job(Chore::Refresh(_)))));
        let due = REFRESH_EVERY.as_secs() * NANOS_PER_SECOND;
        assert!(matches!(ui.take_todo_bids(due).last(), Some(Bid::Job(Chore::Refresh(_)))), "and every minute");
    }

    #[test]
    fn bar_tells_the_count_and_added() {
        let mut ui = fresh_ui();
        let _ = ui.take_todo_report(
            Report { items: Some(vec![item("a", "One", None), item("b", "Two", None)]), ..Report::default() },
            0,
        );
        let mut word = String::new();
        match ui.view_todo(&mut word, 0) {
            View::Lines { words, name, .. } => {
                assert_eq!(name, "TO DO");
                assert_eq!(words.subject, Some("2 OPEN"));
            }
            _ => panic!("the to-dos show as a list"),
        }
        let _ = ui.take_todo_report(Report { added: Some(String::from("Call the plumber")), ..Report::default() }, 0);
        let mut word = String::new();
        match ui.view_todo(&mut word, 0) {
            View::Lines { words, .. } => assert_eq!(words.status, Some("ADDED: Call the plumber")),
            _ => panic!("the to-dos show as a list"),
        }
        assert!(ui.tick_todo(ADDED_NS));
    }

    #[test]
    fn listening_writes_the_seconds() {
        let mut ui = fresh_ui();
        ui.todo.request.voice.phase = Phase::Listening;
        ui.todo.request.voice.stopwatch.start_ns = Some(1);
        let mut word = String::new();
        match ui.view_todo(&mut word, NANOS_PER_SECOND * 4) {
            View::Lines { words, .. } => assert_eq!(words.status, Some("LISTENING 0:03")),
            _ => panic!("the to-dos show as a list"),
        }
    }

    #[test]
    fn hold_on_the_add_line_records() {
        let mut ui = fresh_ui();
        let bids = ui.take_todo_bids(0);
        assert!(matches!(bids.last(), Some(Bid::Job(Chore::Refresh(_)))));
        ui.handle(Event::TouchAt { x: 10, y: 900 }, 0);
        ui.handle(Event::TouchUp, 0);
        // A click on the add line records until the next; it begins the request line.
        ui.todo.list.choose(0);
        ui.pick_todo(0);
        let bids = ui.take_todo_bids(0);
        assert!(bids.iter().any(|bid| matches!(bid, Bid::Listen)), "the first line takes what is said");
    }
}
