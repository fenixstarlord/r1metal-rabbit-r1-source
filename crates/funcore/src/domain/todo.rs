//! The To Do list: Hermes's reminders of the Work list, added to by a turn and ticked done by their ids.

use super::hermes::{self, Message, Profile, Turn};
use super::voice::{Job, Keep, Phase, Query};
use crate::base::json::{escape, items, text_at, unescape, value_at};
use crate::base::time::{Moment, SECONDS_PER_DAY, offset};
use crate::codec::http::{NOT_FOUND, OK, UNAUTHORIZED};
use crate::domain::chat::InputKind;
use crate::domain::chat::message;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::SocketAddrV4;
use core::time::Duration;

/// The directory the fetched list is kept in.
pub const DIRECTORY: &str = ".r1metal/todo";
/// The file the fetched list is kept in.
pub const ITEMS_FILE: &str = "items";
/// The file the To Do's session is kept in, under the Hermes service's directory.
pub const SESSION_FILE: &str = "todo-session";
// How long the list stands before it is fetched anew.
pub(crate) const REFRESH_EVERY: Duration = Duration::from_secs(60);
// The tag a message that asks Hermes to add a to-do begins its words with.
const TAG: &str = "[R1 To Do] ";
// The title a session the To Do makes its first turn in goes by.
const SESSION_TITLE: &str = "R1 To Do";
const PATH: &str = "/v1/r1-todo";
const COMPLETE: &str = "/v1/r1-todo/complete";
const JSON: &str = "application/json";
const ADDED: &str = "ADDED:";
const DUE_OPEN: &str = " (due ";
const DUE_CLOSE: char = ')';
const NO_LIST_WORDS: &str = "the list did not read";
const KEY_REFUSED_WORDS: &str = "the key is refused";
const NOT_FOUND_WORDS: &str = "NO SUCH ITEM";
const WEEKDAY_WORDS: [&str; 7] = ["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"];
const MONTH_WORDS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];

/// An open reminder: its id, its title and when it is due, in seconds of UTC where it has a time.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub due: Option<u64>,
}

/// The Hermes service a request goes to and the profile whose path it is under, on a clock `offset` minutes ahead of UTC.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Standing {
    pub address: Option<SocketAddrV4>,
    pub profile: Profile,
    pub offset: i16,
}

/// What a turn said about the to-do it was asked to add.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Answer {
    /// Hermes added it; its title, and a due time where it set one.
    Added { title: String, due: Option<String> },
    /// Hermes asked a question or could not write it; its words.
    Asked(String),
}

/// The kept list's text: one item a line, its id, its due in seconds or none, and its title.
pub fn to_items_text(items: &[Item]) -> String {
    let mut text = String::new();
    for item in items {
        let title: String = item
            .title
            .chars()
            .map(|character| if character == '\t' || character == '\n' || character == '\r' { ' ' } else { character })
            .collect();
        let due = item.due.map_or_else(String::new, |due| format!("{due}"));
        text.push_str(&format!("{}\t{due}\t{}\n", item.id, title.trim()));
    }
    text
}

/// The items a kept list holds; a line that does not read is skipped.
pub fn parse_items(text: &str) -> Vec<Item> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let id = fields.next()?.trim();
            let due = fields.next()?.trim();
            let title = fields.next()?.trim();
            if id.is_empty() {
                return None;
            }
            Some(Item {
                id: id.to_string(),
                title: title.to_string(),
                due: if due.is_empty() { None } else { due.parse().ok() },
            })
        })
        .collect()
}

// The due's words as a line shows them: none where there is none, `DUE FRI 29 NOV 9:00` local, and `DUE FRI 29 NOV` for a date alone, which Hermes writes as midnight UTC.
pub(crate) fn to_due_text(due: Option<u64>, offset: i16) -> String {
    let Some(due) = due else {
        return String::new();
    };
    let is_date_only = due.is_multiple_of(SECONDS_PER_DAY);
    let moment = Moment::from_seconds(if is_date_only { due } else { offset::to_local(due, offset) });
    let weekday = WEEKDAY_WORDS[usize::from(moment.weekday) % WEEKDAY_WORDS.len()];
    let month = MONTH_WORDS[usize::from(moment.month.saturating_sub(1)) % MONTH_WORDS.len()];
    if is_date_only {
        format!("DUE {weekday} {} {month}", moment.day)
    } else {
        format!("DUE {weekday} {} {month} {}:{:02}", moment.day, moment.hour, moment.minute)
    }
}

// The due's words for the console: `-`, `YYYY-MM-DD`, or `YYYY-MM-DD HH:MM` on the clock.
fn to_console_due(due: Option<u64>, offset: i16) -> String {
    let Some(due) = due else {
        return String::from("-");
    };
    let is_date_only = due.is_multiple_of(SECONDS_PER_DAY);
    let moment = Moment::from_seconds(if is_date_only { due } else { offset::to_local(due, offset) });
    if is_date_only { moment.to_iso_date() } else { format!("{} {}", moment.to_iso_date(), moment.to_time_text()) }
}

/// The console's line of an item: its id, its due and its title.
pub fn to_console_line(item: &Item, offset: i16) -> String {
    format!("{}, {}, {}", item.id, to_console_due(item.due, offset), item.title)
}

/// The request of the open list.
pub fn to_list_request(address: SocketAddrV4, profile: Profile, key: &str) -> Option<Vec<u8>> {
    let path = hermes::to_profile_path(profile, PATH);
    hermes::to_request(address, &path, Some(key))
}

/// The items a list answer holds, or why it gave none.
pub fn read_list(status: u16, body: &[u8]) -> Result<Vec<Item>, String> {
    match status {
        OK => {
            let text = core::str::from_utf8(body).map_err(|_| String::from(NO_LIST_WORDS))?;
            value_at(text, &["items"])
                .filter(|items| items.starts_with('['))
                .map(|_| items(text, &["items"]).filter_map(to_item).collect())
                .ok_or_else(|| String::from(NO_LIST_WORDS))
        }
        UNAUTHORIZED => Err(String::from(KEY_REFUSED_WORDS)),
        other => Err(format!("the service did not answer: status {other}")),
    }
}

fn to_item(row: &str) -> Option<Item> {
    let id = text_at(row, &["id"]).map(unescape).filter(|id| !id.trim().is_empty())?;
    let title = text_at(row, &["title"]).map(unescape).unwrap_or_default();
    let due = text_at(row, &["due"]).map(unescape).and_then(|due| parse_due(&due));
    Some(Item { id, title, due })
}

// An ISO 8601 time in UTC: `YYYY-MM-DDTHH:MM:SS` and `Z` or `+00:00` after it.
fn parse_due(text: &str) -> Option<u64> {
    let text = text.trim();
    let head = text.get(..19)?;
    let tail = &text[19..];
    if !matches!(tail, "" | "Z" | "+00:00") {
        return None;
    }
    let bytes = head.as_bytes();
    let number = |range: core::ops::Range<usize>| head.get(range)?.parse::<u64>().ok();
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') || bytes.get(10) != Some(&b'T') {
        return None;
    }
    if bytes.get(13) != Some(&b':') || bytes.get(16) != Some(&b':') {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some(
        Moment {
            year: year as u32,
            month: month as u8,
            day: day as u8,
            weekday: 0,
            hour: hour as u8,
            minute: minute as u8,
            second: second as u8,
        }
        .to_seconds(),
    )
}

/// The request that completes an item by its id.
pub fn to_complete_request(address: SocketAddrV4, profile: Profile, key: &str, id: &str) -> Option<Vec<u8>> {
    let path = hermes::to_profile_path(profile, COMPLETE);
    let body = format!("{{\"id\":\"{}\"}}", escape(id));
    hermes::to_post(address, &path, key, JSON, body.as_bytes())
}

/// What completing an item came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Completed {
    Done,
    /// The id is not one of the open list's.
    Gone,
}

/// What a complete answer says, or why it gave none.
pub fn read_complete(status: u16, body: &[u8]) -> Result<Completed, String> {
    match status {
        OK => {
            let text = core::str::from_utf8(body).map_err(|_| String::from(NOT_FOUND_WORDS))?;
            let completed = text_at(text, &["completed"]).map(unescape).unwrap_or_default();
            if completed.is_empty() { Err(String::from(NOT_FOUND_WORDS)) } else { Ok(Completed::Done) }
        }
        UNAUTHORIZED => Err(String::from(KEY_REFUSED_WORDS)),
        NOT_FOUND => Ok(Completed::Gone),
        other => Err(format!("the service did not answer: status {other}")),
    }
}

// The words of a to-do said on the device's screen, under its stamp and the tag Hermes reads.
fn to_message(stamp: &str, words: &str) -> String {
    format!("{stamp} {TAG}{}", words.trim())
}

/// The line Hermes's added title shows on the bar and the console.
pub fn to_added_line(title: &str) -> String {
    format!("{ADDED} {title}")
}

/// What a turn's answer says of the to-do.
pub fn parse_answer(text: &str) -> Answer {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    let Some(rest) = line.strip_prefix(ADDED) else {
        return Answer::Asked(line.to_string());
    };
    let rest = rest.trim();
    let (title, due) = match rest.rfind(DUE_OPEN) {
        Some(at) if rest.ends_with(DUE_CLOSE) => {
            (rest[..at].trim(), Some(rest[at + DUE_OPEN.len()..rest.len() - 1].trim().to_string()))
        }
        _ => (rest, None),
    };
    Answer::Added { title: title.to_string(), due: due.filter(|due| !due.is_empty()) }
}

// The message of `words` said at `local`, as the model gets it.
fn to_said_message(local: u64, city: Option<&str>, kind: InputKind, words: &str) -> String {
    let stamp = message::to_stamp(local, city, Some(kind));
    to_message(&stamp, words)
}

/// The turn that adds `words` in the session kept or none.
pub fn to_turn(
    standing: Standing,
    key: String,
    session: Option<hermes::Kept>,
    local: u64,
    city: Option<&str>,
    kind: InputKind,
    words: &str,
) -> Option<Turn> {
    let address = standing.address.ok_or(()).ok()?;
    let message = Message::new(to_said_message(local, city, kind, words), None);
    Some(Turn::new(address, standing.profile, key, session, alloc::vec![message], SESSION_TITLE.to_string()))
}

/// What the thread does for an order from the screen or the console.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Input {
    /// What was said or typed, to be written down and sent as the turn.
    Said(Query),
    Refresh {
        is_console: bool,
    },
    Complete {
        id: String,
        is_console: bool,
    },
    /// Words the console typed, sent as the turn with nothing to write down.
    Add {
        words: String,
        is_console: bool,
    },
}

/// What the interface and the console ask of the To Do's thread.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Chore {
    /// The standing a request line's hold is read under.
    Standing(Standing),
    Refresh(Standing),
    Complete {
        id: String,
        standing: Standing,
    },
    ConsoleRefresh(Standing),
    ConsoleComplete {
        id: String,
        standing: Standing,
    },
    ConsoleAdd {
        words: String,
        standing: Standing,
    },
}

/// What a thread's work came to, for the screen and the console.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Report {
    pub phase: Phase,
    /// The list as it came, where it is new.
    pub items: Option<Vec<Item>>,
    pub is_loading: bool,
    /// Hermes's title of a to-do it added, where it added one.
    pub added: Option<String>,
    /// Hermes's question or failure line, where it said one.
    pub ask: Option<String>,
    /// Why the list did not come, where it did not.
    pub failure: Option<String>,
    /// The console's answer to its verb: a line per item for the list, `ok` or why not for the others.
    pub console: Option<Result<Vec<String>, String>>,
}

impl Default for Report {
    fn default() -> Report {
        Report {
            phase: Phase::Idle,
            items: None,
            is_loading: false,
            added: None,
            ask: None,
            failure: None,
            console: None,
        }
    }
}

/// What the To Do's thread and the main loop share: the list, what the last work said and the standing the next request is read under.
#[derive(Default)]
pub struct State {
    items: Vec<Item>,
    standing: Standing,
    is_loading: bool,
    is_items_new: bool,
    added: Option<String>,
    ask: Option<String>,
    is_ask_new: bool,
    failure: Option<String>,
    console: Option<Result<Vec<String>, String>>,
}

impl State {
    /// The standing the thread's next request goes to.
    pub const fn standing(&self) -> Standing {
        self.standing
    }

    /// The list as it stands.
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Takes the list that came; true where it differs from the one before.
    pub fn set_items(&mut self, items: Vec<Item>) -> bool {
        let is_new = self.items != items;
        self.items = items;
        self.is_items_new |= is_new;
        is_new
    }

    /// Notes that the list is being fetched or is no more.
    pub fn set_loading(&mut self, is_loading: bool) -> bool {
        if is_loading {
            self.failure = None;
        }
        core::mem::replace(&mut self.is_loading, is_loading) != is_loading
    }

    /// Takes Hermes's added to-do; the question it asked before it is answered.
    pub fn set_added(&mut self, title: String) -> bool {
        let is_new = self.added.as_deref() != Some(title.as_str()) || self.ask.is_some();
        (self.added, self.ask, self.is_ask_new) = (Some(title), None, false);
        is_new
    }

    /// Takes Hermes's question or failure line.
    pub fn set_ask(&mut self, words: String) -> bool {
        let is_new = self.ask.as_deref() != Some(words.as_str());
        (self.ask, self.is_ask_new) = (Some(words), true);
        is_new
    }

    /// Takes why the list did not come.
    pub fn set_failure(&mut self, words: String) -> bool {
        let is_new = self.failure.as_deref() != Some(words.as_str());
        self.failure = Some(words);
        is_new
    }

    /// Forgets why the list did not come.
    pub fn clear_failure(&mut self) -> bool {
        self.failure.take().is_some()
    }

    /// Takes the console's answer.
    pub fn set_console(&mut self, answer: Result<Vec<String>, String>) -> bool {
        let is_new = self.console.as_ref() != Some(&answer);
        self.console = Some(answer);
        is_new
    }

    /// What an order of the screen or the console means for the thread's work; none where it only sets the standing.
    pub fn take_chore(&mut self, chore: Chore) -> Option<Input> {
        match chore {
            Chore::Standing(standing) => {
                self.standing = standing;
                None
            }
            Chore::Refresh(standing) => {
                self.standing = standing;
                Some(Input::Refresh { is_console: false })
            }
            Chore::ConsoleRefresh(standing) => {
                self.standing = standing;
                Some(Input::Refresh { is_console: true })
            }
            Chore::Complete { id, standing } => {
                self.standing = standing;
                Some(Input::Complete { id, is_console: false })
            }
            Chore::ConsoleComplete { id, standing } => {
                self.standing = standing;
                Some(Input::Complete { id, is_console: true })
            }
            Chore::ConsoleAdd { words, standing } => {
                self.standing = standing;
                Some(Input::Add { words, is_console: true })
            }
        }
    }
}

impl Job for State {
    type Input = Input;
    type Chore = Chore;
    type Report = Report;
    const KEEP: Keep = Keep::Newest;

    fn take_query(&mut self, query: Query) -> Option<Input> {
        Some(Input::Said(query))
    }

    fn report(&mut self, phase: Phase) -> Report {
        Report {
            phase,
            items: core::mem::take(&mut self.is_items_new).then(|| self.items.clone()),
            is_loading: self.is_loading,
            added: self.added.take(),
            ask: core::mem::take(&mut self.is_ask_new).then(|| self.ask.clone()).flatten(),
            failure: self.failure.take(),
            console: self.console.take(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::time::SECONDS_PER_DAY;
    use alloc::vec;

    const ADDRESS: SocketAddrV4 = SocketAddrV4::new(core::net::Ipv4Addr::new(10, 2, 0, 5), 8642);
    fn profile() -> Profile {
        Profile::default()
    }

    #[test]
    fn list_request_bytes() {
        let request = to_list_request(ADDRESS, profile(), "secret-key").unwrap();
        let text = String::from_utf8(request).unwrap();
        assert!(text.starts_with("GET /p/post-assistant/v1/r1-todo HTTP/1.1\r\n"));
        assert!(text.contains("Authorization: Bearer secret-key\r\n"));
        assert!(text.ends_with("\r\n\r\n"), "the open list, asked for with the key");
    }

    #[test]
    fn complete_request_bytes() {
        let request = to_complete_request(ADDRESS, profile(), "secret-key", "546A5E4E").unwrap();
        let text = String::from_utf8(request).unwrap();
        assert!(text.starts_with("POST /p/post-assistant/v1/r1-todo/complete HTTP/1.1\r\n"));
        assert!(text.contains("Content-Type: application/json\r\n"));
        assert!(text.contains("Authorization: Bearer secret-key\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"id\":\"546A5E4E\"}"), "one item, by its id");
    }

    #[test]
    fn list_reads_escapes_and_nulls() {
        let body = r#"{"items":[
            {"id":"a","title":"Egg Baby \u2014 close decisions","due":null,"created":"2026-09-07T05:43:00+00:00"},
            {"id":"b","title":"Call the plumber","due":"2026-11-29T09:00:00+00:00","created":"2026-11-01T00:00:00+00:00"},
            {"id":"c","title":"A date","due":"2026-11-29T00:00:00Z","created":null}
        ]}"#;
        let items = read_list(OK, body.as_bytes()).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].title, "Egg Baby — close decisions", "an escaped dash reads as itself");
        assert_eq!(items[0].due, None, "a null due is no due");
        assert_eq!(items[1].due, parse_due("2026-11-29T09:00:00+00:00"));
        assert_eq!(items[2].due, Some(parse_due("2026-11-29T00:00:00Z").unwrap()));
    }

    #[test]
    fn list_reads_refusals() {
        assert_eq!(read_list(UNAUTHORIZED, b""), Err(String::from("the key is refused")));
        assert_eq!(read_list(404, b""), Err(String::from("the service did not answer: status 404")));
        assert_eq!(read_list(OK, b"not json"), Err(String::from("the list did not read")));
        assert_eq!(read_list(OK, br#"{"items":null}"#), Err(String::from("the list did not read")));
    }

    #[test]
    fn complete_reads() {
        assert_eq!(read_complete(OK, br#"{"completed":"a"}"#), Ok(Completed::Done));
        assert_eq!(read_complete(404, b""), Ok(Completed::Gone));
        assert_eq!(read_complete(UNAUTHORIZED, b""), Err(String::from("the key is refused")));
        assert_eq!(read_complete(OK, b"{}"), Err(String::from("NO SUCH ITEM")));
        assert_eq!(read_complete(500, b""), Err(String::from("the service did not answer: status 500")));
    }

    #[test]
    fn due_words() {
        let timed = parse_due("2026-11-29T09:00:00+00:00").unwrap();
        assert_eq!(to_due_text(None, 0), "", "none says nothing");
        assert_eq!(to_due_text(Some(timed), 0), "DUE SUN 29 NOV 9:00");
        assert_eq!(to_due_text(Some(timed), 120), "DUE SUN 29 NOV 11:00", "a timed due is on the clock");
        let date = parse_due("2026-11-29T00:00:00+00:00").unwrap();
        assert_eq!(to_due_text(Some(date), 0), "DUE SUN 29 NOV", "midnight UTC is a date alone");
        assert_eq!(to_due_text(Some(date), 120), "DUE SUN 29 NOV", "a date alone does not move with the clock");
        let friday = parse_due("2026-11-27T00:00:00+00:00").unwrap();
        assert_eq!(to_due_text(Some(friday), 0), "DUE FRI 27 NOV");
    }

    #[test]
    fn due_parsing() {
        assert_eq!(parse_due("2026-09-07T05:43:00+00:00"), parse_due("2026-09-07T05:43:00Z"));
        assert_eq!(parse_due("2026-09-07T05:43:00"), parse_due("2026-09-07T05:43:00Z"));
        assert_eq!(parse_due("2026-09-07T05:43:00+02:00"), None, "only UTC is read");
        assert_eq!(parse_due("not a time"), None);
        assert_eq!(parse_due("2026-13-07T05:43:00Z"), None);
        assert_eq!(
            parse_due("2026-09-07T05:43:00Z").map(|due| Moment::from_seconds(due).to_iso_date()).as_deref(),
            Some("2026-09-07")
        );
    }

    #[test]
    fn kept_round_trip() {
        let items = vec![
            Item { id: String::from("a"), title: String::from("Egg Baby — close decisions"), due: None },
            Item { id: String::from("b"), title: String::from("Call the plumber"), due: Some(1_764_410_400) },
        ];
        let text = to_items_text(&items);
        assert_eq!(parse_items(&text), items);
        assert_eq!(
            parse_items("bad line\n\na\t\tA title\n"),
            vec![Item { id: String::from("a"), title: String::from("A title"), due: None }]
        );
    }

    #[test]
    fn message_words() {
        let message = to_said_message(1_795_975_320, Some("Portland"), InputKind::Voice, "call the plumber Friday");
        assert_eq!(message, "[Sunday 29 November 2026, 18:02, Portland, spoken] [R1 To Do] call the plumber Friday");
        let typed = to_said_message(1_795_975_320, None, InputKind::Text, "milk");
        assert_eq!(typed, "[Sunday 29 November 2026, 18:02, typed] [R1 To Do] milk");
    }

    #[test]
    fn answer_reads() {
        assert_eq!(
            parse_answer("ADDED: Call the plumber"),
            Answer::Added { title: String::from("Call the plumber"), due: None }
        );
        assert_eq!(
            parse_answer("ADDED: Call the plumber (due 2026-11-29 09:00)"),
            Answer::Added { title: String::from("Call the plumber"), due: Some(String::from("2026-11-29 09:00")) }
        );
        assert_eq!(parse_answer("Which plumber?"), Answer::Asked(String::from("Which plumber?")));
        assert_eq!(
            parse_answer("I could not write that to Reminders."),
            Answer::Asked(String::from("I could not write that to Reminders."))
        );
    }

    #[test]
    fn state_takes_chores() {
        let mut state = State::default();
        let standing = Standing { address: Some(ADDRESS), profile: profile(), offset: 60 };
        assert_eq!(state.take_chore(Chore::Standing(standing)), None, "a standing is no work");
        assert_eq!(state.standing(), standing);
        assert_eq!(state.take_chore(Chore::Refresh(standing)), Some(Input::Refresh { is_console: false }));
        assert_eq!(
            state.take_chore(Chore::ConsoleComplete { id: String::from("a"), standing }),
            Some(Input::Complete { id: String::from("a"), is_console: true })
        );
    }

    #[test]
    fn list_comes_once() {
        let mut state = State::default();
        let items = vec![Item { id: String::from("a"), title: String::from("A"), due: None }];
        assert!(state.set_items(items.clone()));
        assert_eq!(state.report(Phase::Idle).items, Some(items));
        assert_eq!(state.report(Phase::Idle).items, None, "an unchanged list is not told again");
    }

    #[test]
    fn date_only_is_midnight_utc() {
        assert!(parse_due("2026-11-29T00:00:00Z").unwrap().is_multiple_of(SECONDS_PER_DAY));
        assert!(!parse_due("2026-11-29T00:00:01Z").unwrap().is_multiple_of(SECONDS_PER_DAY));
    }
}
