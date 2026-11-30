use super::bar::BarWords;
use super::{Screen, View};
use crate::domain::hermes::{Kept, Order, Session};
use crate::ui::Ui;
use crate::ui::grid::Grid;
use crate::ui::item::Item;
use crate::ui::view::lines::List;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

const NAME: &str = "SESSIONS";
const NEW_WORD: &str = "NEW";
const NEW_HINT: &str = "START A SESSION";
const IN_USE: &str = "IN USE";
const LOOKING: &str = "LOOKING";
const NO_SESSIONS: &str = "NO SESSIONS";
const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;

#[derive(Clone, PartialEq, Eq, Debug)]
enum Wanted {
    List,
    Switch(Kept),
    New,
}

pub(in crate::ui) struct Sessions {
    pub(in crate::ui) list: Grid,
    rows: Vec<Session>,
    is_listing: bool,
    failure: Option<String>,
    wanted: Option<Wanted>,
}

impl Sessions {
    pub(in crate::ui) fn new() -> Sessions {
        Sessions { list: Grid::empty(), rows: Vec::new(), is_listing: false, failure: None, wanted: None }
    }

    pub(super) fn set_failure(&mut self, words: String) {
        self.is_listing = false;
        self.failure = Some(words);
    }
}

fn write_age(text: &mut String, seconds: u64) {
    if seconds == 0 {
        text.push_str("NOW");
    } else if seconds < SECONDS_PER_HOUR {
        let _ = write!(text, "{} MIN AGO", (seconds / 60).max(1));
    } else if seconds < SECONDS_PER_DAY {
        let _ = write!(text, "{} H AGO", seconds / SECONDS_PER_HOUR);
    } else {
        let _ = write!(text, "{} D AGO", seconds / SECONDS_PER_DAY);
    }
}

fn to_item(session: &Session, is_current: bool, now: u64) -> Item {
    let mut word = String::new();
    if is_current {
        word.push_str(IN_USE);
        word.push_str(", ");
    }
    let seconds = session.last_active.min(now);
    write_age(&mut word, if session.last_active == 0 { 0 } else { now.saturating_sub(seconds) });
    Item::lead(session.title.clone(), word)
}

impl Ui {
    pub(super) fn open_sessions(&mut self) {
        self.sessions.list.begin();
        self.sessions.rows.clear();
        (self.sessions.is_listing, self.sessions.failure) = (true, None);
        self.sessions.wanted = Some(Wanted::List);
        self.screen = Some(Screen::Sessions);
        self.show_lines(List::Sessions, 1, Some(0));
    }

    /// The order the sessions screen asks of the Hermes part, at most once for each ask.
    pub fn take_session_order(&mut self) -> Option<Order> {
        if let Some(wanted) = self.sessions.wanted.take() {
            return Some(match wanted {
                Wanted::Switch(session) => Order::Switch { profile: self.settings.hermes_profile, session },
                Wanted::List => {
                    let address = self.settings.hermes_service?;
                    Order::List { address, profile: self.settings.hermes_profile }
                }
                Wanted::New => Order::New,
            });
        }
        let profile = self.settings.hermes_profile;
        if !self.has_hermes() || self.session_profile == Some(profile) {
            return None;
        }
        self.session_profile = Some(profile);
        Some(Order::Current { profile })
    }

    pub(in crate::ui) fn session_item(&self, index: usize) -> Option<Item> {
        if index >= self.sessions.list.items.unwrap_or(0) {
            return None;
        }
        if index == 0 {
            return Some(Item::lead(NEW_WORD, NEW_HINT));
        }
        let session = self.sessions.rows.get(index - 1)?;
        let is_current = self.current_session.as_ref().is_some_and(|current| current.id == session.id);
        Some(to_item(session, is_current, self.utc.unwrap_or(0)))
    }

    /// Takes the sessions list or why it did not come; true if the screen changed.
    pub(super) fn set_session_list(&mut self, list: Result<Vec<Session>, String>) -> bool {
        self.sessions.is_listing = false;
        let (rows, failure) = match list {
            Ok(rows) => (rows, None),
            Err(words) => (Vec::new(), Some(words)),
        };
        self.sessions.rows = rows;
        self.sessions.failure = failure;
        if self.screen != Some(Screen::Sessions) {
            return false;
        }
        let count = 1 + self.sessions.rows.len();
        self.sessions.list.redeal();
        self.sessions.list.set_items(count);
        self.lay_lines(List::Sessions, count);
        self.stand_dial(self.sessions.list.selection);
        true
    }

    pub(super) fn pick_session(&mut self) {
        let list = &self.sessions.list;
        let Some(selection) = list.items.filter(|count| *count > 0).map(|_| list.selection) else {
            return;
        };
        self.sessions.failure = None;
        let is_new = match selection.checked_sub(1).and_then(|at| self.sessions.rows.get(at)).cloned() {
            Some(session) => {
                let current = Kept { id: session.id, title: Some(session.title) };
                self.sessions.wanted = Some(Wanted::Switch(current));
                false
            }
            None => {
                self.sessions.wanted = Some(Wanted::New);
                true
            }
        };
        self.sessions.is_listing = false;
        self.open_chat();
        if is_new {
            self.start_new_session();
        } else {
            self.start_message_fetch();
        }
    }

    pub(super) fn view_sessions<'a>(&'a self, word: &'a mut String) -> View<'a> {
        let status = if self.sessions.is_listing { Some(LOOKING) } else { self.sessions.failure.as_deref() };
        if self.sessions.rows.is_empty() && !self.sessions.is_listing && self.sessions.failure.is_none() {
            word.push_str(NO_SESSIONS);
        }
        let subject = Some(word.as_str()).filter(|word| !word.is_empty());
        let words = BarWords { status, subject, place: self.place_in(List::Sessions), ..BarWords::default() };
        View::Lines { list: List::Sessions, name: NAME, words }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::pixel::PixelFormat;
    use crate::domain::chat::tools::Destination;
    use crate::domain::hermes::{self, Current, Report};
    use crate::domain::settings::Settings;
    use crate::domain::uses::Use;
    use crate::ui::words::HOLD_TO_TALK;
    use alloc::vec;

    fn fresh_ui() -> Ui {
        Ui::new(480, 960, PixelFormat::XRGB8888, Vec::new())
    }

    fn at_hermes(ui: &mut Ui) {
        let settings = Settings { hermes_service: Some("10.2.0.5:8642".parse().unwrap()), ..Settings::default() };
        let _ = ui.set_settings(settings);
        let _ = ui.take_hermes_report(&Report { has_key: Some(true), ..Report::default() });
        assert!(
            matches!(ui.take_session_order(), Some(Order::Current { .. })),
            "the key known, the kept session is read"
        );
    }

    #[test]
    fn lines_put_new_first_and_mark_the_current() {
        let now = 10_000;
        let session = Session {
            id: String::from("sess_1"),
            title: String::from("Rabbit R1"),
            last_active: now - 300,
            message_count: 2,
        };
        let item = to_item(&session, true, now);
        assert_eq!((item.name.as_str(), item.word.as_str()), ("Rabbit R1", "IN USE, 5 MIN AGO"));
        let other = to_item(&session, false, now);
        assert_eq!(other.word, "5 MIN AGO");
    }

    #[test]
    fn screen_lines_and_picks() {
        let mut ui = fresh_ui();
        at_hermes(&mut ui);
        ui.open_sessions();
        assert_eq!(ui.session_item(0).map(|item| item.name), Some(String::from("NEW")));
        let rows = vec![Session {
            id: String::from("sess_1"),
            title: String::from("Rabbit R1"),
            last_active: 9_900,
            message_count: 2,
        }];
        assert!(ui.set_session_list(Ok(rows)), "the screen shows the list it took");
        assert_eq!(ui.session_item(1).map(|item| item.name), Some(String::from("Rabbit R1")));
        ui.sessions.list.set_items_at(2, 1);
        ui.pick_session();
        assert_eq!(ui.screen, Some(Screen::Chat));
        assert!(matches!(ui.take_session_order(), Some(Order::Switch { .. })), "a session switches to it");
        assert!(
            matches!(ui.take_message_order(), Some(Order::Messages { .. })),
            "the switched session's page is fetched after the switch"
        );
    }

    #[test]
    fn new_forgets_the_session_and_opens_the_conversation() {
        let mut ui = fresh_ui();
        at_hermes(&mut ui);
        ui.open_sessions();
        ui.pick_session();
        assert_eq!(ui.screen, Some(Screen::Chat));
        assert!(matches!(ui.take_session_order(), Some(Order::New)), "NEW forgets the kept session, with no address");
        assert!(ui.take_message_order().is_none(), "an empty conversation asks for nothing");
        let _ = ui.take_hermes_report(&Report::from_forgotten());
        let mut word = String::new();
        match ui.view_chat(&mut word, 0) {
            View::Chat { words, .. } => assert_eq!(words.status, Some(HOLD_TO_TALK), "none kept, no title"),
            _ => panic!("the conversation shows as a chat"),
        }
    }

    #[test]
    fn leaf_hidden_without_address_or_key() {
        use crate::domain::scene;
        use crate::ui::screen::tree::{TREE, visible_of};
        let mut ui = fresh_ui();
        let has_sessions = |ui: &Ui| visible_of(&TREE, ui.gate()).iter().any(|at| TREE[*at].name == scene::SESSIONS);
        assert!(!has_sessions(&ui), "no address and no key keeps the leaf away");
        let _ =
            ui.set_settings(Settings { hermes_service: Some("10.2.0.5:8642".parse().unwrap()), ..Settings::default() });
        assert!(!has_sessions(&ui), "an address alone is not enough");
        let _ = ui.take_hermes_report(&Report { has_key: Some(true), ..Report::default() });
        assert!(has_sessions(&ui), "an address and a key show it");
        let _ = ui.take_hermes_report(&Report { has_key: Some(false), ..Report::default() });
        assert!(!has_sessions(&ui), "a key taken away hides it again");
    }

    #[test]
    fn list_asks_once_and_shows_looking() {
        let mut ui = fresh_ui();
        at_hermes(&mut ui);
        ui.open_sessions();
        let mut word = String::new();
        match ui.view_sessions(&mut word) {
            View::Lines { words, .. } => assert_eq!(words.status, Some(LOOKING)),
            _ => panic!("the sessions show as a list"),
        }
        assert!(matches!(ui.take_session_order(), Some(Order::List { .. })));
        assert!(ui.take_session_order().is_none(), "the list is asked for once");
        assert!(ui.set_session_list(Err(String::from("the service did not answer: status 500"))));
        let mut word = String::new();
        match ui.view_sessions(&mut word) {
            View::Lines { words, .. } => {
                assert_eq!(words.status, Some("the service did not answer: status 500"))
            }
            _ => panic!("the sessions show as a list"),
        }
    }

    #[test]
    fn bar_tells_the_session_title() {
        let mut ui = fresh_ui();
        at_hermes(&mut ui);
        let session = Kept { id: String::from("sess_1"), title: Some(String::from("Rabbit R1, 28 Nov 19:40")) };
        let _ = ui.take_hermes_report(&Report { current: Some(Current::Session(session)), ..Report::default() });
        let mut word = String::new();
        match ui.view_chat(&mut word, 0) {
            View::Chat { words, .. } => assert_eq!(words.status, Some("Rabbit R1, 28 Nov 19:40")),
            _ => panic!("the conversation shows as a chat"),
        }
        let _ = ui.take_hermes_report(&Report::from_forgotten());
        let mut word = String::new();
        match ui.view_chat(&mut word, 0) {
            View::Chat { words, .. } => assert_eq!(words.status, Some(HOLD_TO_TALK), "forgotten, no title"),
            _ => panic!("the conversation shows as a chat"),
        }
        let untouched = fresh_ui();
        let mut word = String::new();
        match untouched.view_chat(&mut word, 0) {
            View::Chat { words, .. } => assert_eq!(words.status, Some(HOLD_TO_TALK), "no session, no title"),
            _ => panic!("the conversation shows as a chat"),
        }
    }

    #[test]
    fn current_read_once_per_profile() {
        let mut ui = fresh_ui();
        let settings = Settings { hermes_service: Some("10.2.0.5:8642".parse().unwrap()), ..Settings::default() };
        let _ = ui.set_settings(settings);
        let _ = ui.take_hermes_report(&Report { has_key: Some(true), ..Report::default() });
        assert!(matches!(ui.take_session_order(), Some(Order::Current { .. })), "the kept session is read at start");
        assert!(ui.take_session_order().is_none(), "once for the profile");
        let laptop = Settings::parse("hermes_profile laptop\n").hermes_profile;
        let _ = ui.set_settings(Settings { hermes_profile: laptop, ..ui.settings() });
        assert!(
            matches!(ui.take_session_order(), Some(Order::Current { profile }) if profile == laptop),
            "a new profile reads its own kept session"
        );
        assert!(ui.take_session_order().is_none(), "once for the new profile");
    }

    #[test]
    fn failed_switch_shows_its_words() {
        let mut ui = fresh_ui();
        at_hermes(&mut ui);
        ui.open_sessions();
        assert!(matches!(ui.take_session_order(), Some(Order::List { .. })));
        let _ = ui.set_session_list(Ok(Vec::new()));
        let _ = ui.take_hermes_report(&Report::from_current_failed(String::from("the partition is full")));
        let mut word = String::new();
        match ui.view_sessions(&mut word) {
            View::Lines { words, .. } => assert_eq!(words.status, Some("the partition is full")),
            _ => panic!("the sessions show as a list"),
        }
    }

    #[test]
    fn uses_the_sessions_word() {
        assert_eq!(Use::Open(Destination::Sessions).to_word(), "sessions");
        assert_eq!(hermes::to_session_title(1_795_894_800), "Rabbit R1, 28 Nov 19:40");
    }
}
