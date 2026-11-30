//! The Hermes service behind the device's own tunnel: the key it is asked with, a check's requests, the sessions list and the kept current session, and a conversation's turn.

use crate::base::json::{escape, items, number_at, text_at, unescape, value_at};
use crate::base::time::{Moment, offset};
use crate::codec::http::{CLOSE, GET, NOT_FOUND, OK, POST, UNAUTHORIZED, USER_AGENT, write_request};
use crate::domain::chat::InputKind;
use crate::domain::chat::message;
use crate::domain::chat::transcript::{Entry, EntryKind};
use crate::domain::service::{self, NO_ANSWER, NO_REQUEST, NO_TUNNEL};
use crate::domain::settings::Settings;
use crate::openai::chat::answer::Event;
use crate::openai::chat::request::content_parts;
use crate::openai::key::to_bearer;
use crate::openai::sse::EventStream;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::SocketAddrV4;
use core::time::Duration;

/// The file the conversation's session is kept in.
pub const SESSION_FILE: &str = "session";
const SHOWN_MESSAGES: usize = 200;
const DEFAULT_PROFILE: &str = "post-assistant";
const PROFILE_MOST: usize = 64;
const SESSION_MOST: usize = 128;
const HEALTH: &str = "/health";
const SESSIONS: &str = "/api/sessions?limit=1";
const SESSION: &str = "/api/sessions";
const SESSION_LIST: &str = "/api/sessions?limit=200&offset=0";
const CHAT: &str = "/chat/stream";
const JSON: &str = "application/json";
const STREAM: &str = "text/event-stream";
const CREATED: u16 = 201;
const APPROVAL_WORDS: &str = "Hermes asks for an approval the R1 cannot give";
const NOT_FOLLOWED: &str = "the course was not followed";
const KEY_REFUSED_WORDS: &str = "the key is refused";
const NO_SESSION_WORDS: &str = "the service named no session";
const NO_LIST_WORDS: &str = "the list did not read";
const NO_MESSAGES_WORDS: &str = "the messages did not read";
const NO_SUCH_SESSION_WORDS: &str = "NO SUCH SESSION";
const PERMISSION_DENIED: &str = "permission_denied";
const UNTITLED: &str = "Untitled";
const LIST_MOST: usize = 30;
const PREVIEW_WORDS: usize = 6;

/// A Hermes profile's name: lowercase letters, digits, `-` and `_`, at most 64 bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    bytes: [u8; PROFILE_MOST],
    len: u8,
}

impl Profile {
    // The profile of a name, none for a name that is not one.
    pub(super) fn parse(text: &str) -> Option<Profile> {
        let text = text.trim();
        let bytes = text.as_bytes();
        let is_name = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_');
        if bytes.is_empty() || bytes.len() > PROFILE_MOST || !bytes.iter().all(is_name) {
            return None;
        }
        let mut stored = [0u8; PROFILE_MOST];
        stored[..bytes.len()].copy_from_slice(bytes);
        Some(Profile { bytes: stored, len: bytes.len() as u8 })
    }

    // The name.
    pub(super) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl Default for Profile {
    fn default() -> Profile {
        Profile::parse(DEFAULT_PROFILE).expect("the default profile is a name")
    }
}

impl core::fmt::Debug for Profile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl core::fmt::Display for Profile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

// The path of a request under the profile's prefix.
pub(super) fn to_profile_path(profile: Profile, suffix: &str) -> String {
    format!("/p/{}{suffix}", profile.as_str())
}

// True where the conversation's turn goes to Hermes, which needs an address and a kept key.
pub fn speaks_hermes(settings: &Settings, has_key: bool) -> bool {
    settings.hermes_service.is_some() && has_key
}

// True for an id the path of a session's turn can hold.
fn is_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= SESSION_MOST
        && id.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'/' | b'?' | b'#'))
}

/// A conversation's session: its id, and the title it is shown by where it has one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Kept {
    pub(crate) id: String,
    pub(crate) title: Option<String>,
}

/// The kept session's text: its profile on one line, its id on the next, its title on the last.
pub fn to_session_text(profile: Profile, session: &Kept) -> String {
    let title: String = session
        .title
        .as_deref()
        .unwrap_or_default()
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect();
    format!("{}\n{}\n{}\n", profile.as_str(), session.id.trim(), title.trim())
}

/// The session kept under `profile`; none where the text keeps one under another profile or none that reads.
pub fn parse_session(text: &str, profile: Profile) -> Option<Kept> {
    let mut lines = text.lines();
    let stored = lines.next()?.trim();
    let id = lines.next()?.trim();
    if stored != profile.as_str() || !is_session_id(id) {
        return None;
    }
    let title = lines.next().map(str::trim).filter(|title| !title.is_empty()).map(String::from);
    Some(Kept { id: id.to_string(), title })
}

/// A session of the list: what its line shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Session {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) last_active: u64,
    pub(crate) message_count: u32,
}

/// The title of a session made at `local` seconds: `Rabbit R1, 28 Nov 19:40`.
pub fn to_session_title(local: u64) -> String {
    let moment = Moment::from_seconds(local);
    format!("Rabbit R1, {} {} {}", moment.day, month_word(moment.month), moment.to_time_text())
}

fn month_word(month: u8) -> &'static str {
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .get(usize::from(month.saturating_sub(1)))
        .copied()
        .unwrap_or("Jan")
}

// The words of a preview that fit a line's title.
fn first_words(preview: &str) -> String {
    let mut text = String::new();
    for word in preview.split_whitespace().take(PREVIEW_WORDS) {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(word);
    }
    text
}

fn seconds_at(document: &str, path: &[&str]) -> Option<u64> {
    number_at::<f64>(document, path).filter(|seconds| *seconds >= 0.0).map(|seconds| seconds as u64)
}

fn to_session_row(row: &str, current: Option<&str>) -> Option<Session> {
    let id = text_at(row, &["id"]).map(unescape)?;
    if !is_session_id(&id) {
        return None;
    }
    let is_current = current == Some(id.as_str());
    let source = text_at(row, &["source"]).map(unescape).unwrap_or_default();
    let message_count = number_at::<u64>(row, &["message_count"]).unwrap_or(0);
    if !is_current && (message_count == 0 || source == "cron") {
        return None;
    }
    let title = text_at(row, &["title"])
        .map(unescape)
        .filter(|title| !title.trim().is_empty())
        .or_else(|| text_at(row, &["preview"]).map(unescape).map(|preview| first_words(&preview)))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| String::from(UNTITLED));
    let last_active = seconds_at(row, &["last_active"]).or_else(|| seconds_at(row, &["started_at"])).unwrap_or(0);
    Some(Session { id, title, last_active, message_count: message_count.min(u64::from(u32::MAX)) as u32 })
}

fn current_row(current: Option<&Kept>) -> Option<Session> {
    current.map(|current| Session {
        id: current.id.clone(),
        title: current.title.clone().filter(|title| !title.trim().is_empty()).unwrap_or_else(|| String::from(UNTITLED)),
        last_active: 0,
        message_count: 0,
    })
}

// The rows the device lists: the scheduled jobs leave empty sessions that would crowd out the ones the owner talks in,
// and the current one stays so its bar can tell it, newest activity first, at most LIST_MOST.
fn to_listed(rows: Vec<Session>, current: Option<&Kept>) -> Vec<Session> {
    let current = current_row(current);
    let mut listed = rows;
    if let Some(current) = current.as_ref()
        && !listed.iter().any(|row| row.id == current.id)
    {
        listed.push(current.clone());
    }
    listed.sort_by_key(|row| core::cmp::Reverse(row.last_active));
    listed.truncate(LIST_MOST);
    if let Some(current) = current
        && !listed.iter().any(|row| row.id == current.id)
    {
        listed.pop();
        listed.push(current);
    }
    listed
}

/// The request of one page of the sessions list.
pub fn to_list_request(address: SocketAddrV4, profile: Profile, key: &str) -> Option<Vec<u8>> {
    to_request(address, &to_profile_path(profile, SESSION_LIST), Some(key))
}

/// The rows a sessions answer lists, or why it gave none.
pub fn read_list(status: u16, body: &[u8], current: Option<&Kept>) -> Result<Vec<Session>, String> {
    match status {
        OK => {
            let text = core::str::from_utf8(body).map_err(|_| String::from(NO_LIST_WORDS))?;
            let data = value_at(text, &["data"]).filter(|data| data.starts_with('['));
            data.map(|_| {
                items(text, &["data"])
                    .filter_map(|row| to_session_row(row, current.map(|kept| kept.id.as_str())))
                    .collect()
            })
            .map(|rows| to_listed(rows, current))
            .ok_or_else(|| String::from(NO_LIST_WORDS))
        }
        UNAUTHORIZED => Err(String::from(KEY_REFUSED_WORDS)),
        other => Err(format!("the service did not answer: status {other}")),
    }
}

/// The request of a session's latest messages.
pub fn to_messages_request(address: SocketAddrV4, profile: Profile, session: &Kept, key: &str) -> Option<Vec<u8>> {
    if !is_session_id(&session.id) {
        return None;
    }
    let path =
        to_profile_path(profile, &format!("{SESSION}/{}/messages?limit={SHOWN_MESSAGES}&order=latest", session.id));
    to_request(address, &path, Some(key))
}

/// A day of a session's page: its compact date and the entries it shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Day {
    pub(crate) day: String,
    pub(crate) entries: Vec<Entry>,
}

/// What a fetch of a session's messages shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Page {
    /// No session is kept, so the conversation shows the device's own days.
    None,
    /// The session's messages, by day.
    Days { session: Kept, days: Vec<Day> },
    /// The page did not come, with why.
    Failed(String),
}

// What a fetch came to, with the number of the ask it answers.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Fetched {
    pub(crate) number: u32,
    pub(crate) page: Page,
}

/// The days a session's messages answer shows, or why it gave none.
pub fn read_messages(status: u16, body: &[u8], offset: i16) -> Result<Vec<Day>, String> {
    match status {
        OK => {
            let text = core::str::from_utf8(body).map_err(|_| String::from(NO_MESSAGES_WORDS))?;
            let data = value_at(text, &["data"]).filter(|data| data.starts_with('['));
            data.map(|_| to_days(text, offset)).ok_or_else(|| String::from(NO_MESSAGES_WORDS))
        }
        UNAUTHORIZED => Err(String::from(KEY_REFUSED_WORDS)),
        NOT_FOUND => Err(String::from(NO_SUCH_SESSION_WORDS)),
        other => Err(format!("the service did not answer: status {other}")),
    }
}

// The words of a row and how many photos it carried.
fn to_row_text(row: &str) -> (String, usize) {
    match value_at(row, &["content"]) {
        Some(value) if value.starts_with('[') => {
            let mut text = String::new();
            let mut images = 0;
            for part in items(row, &["content"]) {
                match text_at(part, &["type"]).map(unescape).as_deref() {
                    Some("input_text") => {
                        let words = text_at(part, &["text"]).map(unescape).unwrap_or_default();
                        if !text.is_empty() && !words.is_empty() {
                            text.push(' ');
                        }
                        text.push_str(&words);
                    }
                    Some("input_image") => images += 1,
                    _ => {}
                }
            }
            (text, images)
        }
        Some(value) if value.starts_with('"') => (text_at(row, &["content"]).map(unescape).unwrap_or_default(), 0),
        _ => (String::new(), 0),
    }
}

// The rows the conversation shows, oldest first, grouped by their local day: the plain messages of the user and the robot.
fn to_days(text: &str, offset: i16) -> Vec<Day> {
    let mut days: Vec<Day> = Vec::new();
    for row in items(text, &["data"]) {
        if text_at(row, &["display_kind"]).is_some() {
            continue;
        }
        let role = text_at(row, &["role"]).map(unescape).unwrap_or_default();
        if role != "user" && role != "assistant" {
            continue;
        }
        let Some(utc) = seconds_at(row, &["timestamp"]) else {
            continue;
        };
        let moment = Moment::from_seconds(offset::to_local(utc, offset));
        let (words, images) = to_row_text(row);
        let (words, kind) = message::without_stamp(&words);
        let words = message::without_photo_words(words);
        let mut entries: Vec<Entry> = Vec::new();
        match role.as_str() {
            "user" => {
                if !words.is_empty() {
                    entries.push(Entry::new(EntryKind::User(kind.unwrap_or(InputKind::Text)), &moment, words));
                }
                for _ in 0..images {
                    entries.push(Entry::shown(&moment, None));
                }
            }
            _ if !words.is_empty() => entries.push(Entry::new(EntryKind::Robot, &moment, words)),
            _ => {}
        }
        if entries.is_empty() {
            continue;
        }
        let day = moment.to_compact_date();
        match days.last_mut() {
            Some(last) if last.day == day => last.entries.extend(entries),
            _ => days.push(Day { day, entries }),
        }
    }
    days
}

// The request that makes a session with that title.
fn to_create_request(address: SocketAddrV4, profile: Profile, key: &str, title: &str) -> Option<Vec<u8>> {
    let body = format!("{{\"title\":\"{}\"}}", escape(title));
    to_post(address, &to_profile_path(profile, SESSION), key, JSON, body.as_bytes())
}

// The request that forks the session into one the API server owns.
fn to_fork_request(address: SocketAddrV4, profile: Profile, session: &Kept, key: &str) -> Option<Vec<u8>> {
    if !is_session_id(&session.id) {
        return None;
    }
    let path = to_profile_path(profile, &format!("{SESSION}/{}/fork", session.id));
    to_post(address, &path, key, JSON, b"{}")
}

// The fork a fork answer made, or why it made none.
fn read_forked(status: u16, body: &[u8]) -> Result<Kept, String> {
    match status {
        CREATED => {
            let id = session_id(body).ok_or_else(|| String::from(NO_SESSION_WORDS))?;
            let title = core::str::from_utf8(body)
                .ok()
                .and_then(|text| text_at(text, &["session", "title"]).map(unescape))
                .filter(|title| !title.trim().is_empty());
            Ok(Kept { id, title })
        }
        UNAUTHORIZED => Err(String::from(KEY_REFUSED_WORDS)),
        NOT_FOUND => Err(String::from(NO_SUCH_SESSION_WORDS)),
        other => Err(format!("the service did not answer: status {other}")),
    }
}

// The session a create answer made, or why it made none.
fn read_created(status: u16, body: &[u8], title: &str) -> Result<Kept, String> {
    match status {
        CREATED => {
            let id = session_id(body).ok_or_else(|| String::from(NO_SESSION_WORDS))?;
            Ok(Kept { id, title: Some(title.to_string()) })
        }
        UNAUTHORIZED => Err(String::from(KEY_REFUSED_WORDS)),
        other => Err(format!("the service did not answer: status {other}")),
    }
}

// Target::parse takes only TLS, and the tunnel is the one way plain HTTP goes.
pub(super) fn to_request(address: SocketAddrV4, path: &str, key: Option<&str>) -> Option<Vec<u8>> {
    let target = service::to_target(address, path);
    let bearer = key.map(to_bearer);
    let mut headers = vec![("User-Agent", USER_AGENT), ("Accept", JSON), ("Connection", CLOSE)];
    headers.extend(bearer.as_deref().map(|bearer| ("Authorization", bearer)));
    write_request(GET, &target, &headers, &[])
}

pub(super) fn to_post(address: SocketAddrV4, path: &str, key: &str, accept: &str, body: &[u8]) -> Option<Vec<u8>> {
    let target = service::to_target(address, path);
    let bearer = to_bearer(key);
    let headers =
        [("User-Agent", USER_AGENT), ("Accept", accept), ("Content-Type", JSON), ("Authorization", bearer.as_str())];
    write_request(POST, &target, &headers, body)
}

// True where a health answer of that status says the service is there.
const fn is_service_ok(status: u16) -> bool {
    status == OK
}

// What a sessions answer says of the key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum KeyState {
    Accepted,
    Refused,
}

// What a sessions answer of that status says of the key; none for a status that says nothing of it.
const fn key_state(status: u16) -> Option<KeyState> {
    match status {
        OK => Some(KeyState::Accepted),
        UNAUTHORIZED => Some(KeyState::Refused),
        _ => None,
    }
}

/// What a check found where the service answered.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Check {
    // The service answered and no key is kept.
    Service { took: Duration },
    // The service answered and the key it was given works.
    Accepted { service: Duration, key: Duration },
    // The service answered and refused the key it was given.
    Refused { service: Duration, key: Duration },
}

/// What a check came to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Outcome {
    // The device is in no network, with why.
    Offline(String),
    // The device's tunnel is not up.
    NoTunnel,
    // No connection to the service came, with why.
    Unreached(String),
    // The service answered something the check does not take.
    Unanswered(Option<u16>),
    // What the service's answers came to.
    Checked(Check),
}

impl Outcome {
    // The one line of what the check came to, for the console and the log.
    fn to_words(&self) -> String {
        match self {
            Outcome::Offline(reason) => format!("no network: {reason}"),
            Outcome::NoTunnel => NO_TUNNEL.to_string(),
            Outcome::Unreached(reason) => reason.clone(),
            Outcome::Unanswered(Some(status)) => format!("the service did not answer: status {status}"),
            Outcome::Unanswered(None) => NO_ANSWER.to_string(),
            Outcome::Checked(Check::Service { took }) => {
                format!("service ok in {} ms, no key is kept", took.as_millis())
            }
            Outcome::Checked(Check::Accepted { service, key }) => {
                format!("service ok in {} ms, key accepted in {} ms", service.as_millis(), key.as_millis())
            }
            Outcome::Checked(Check::Refused { service, key }) => {
                format!("service ok in {} ms, key refused in {} ms", service.as_millis(), key.as_millis())
            }
        }
    }

    // The console's answer: the words as data where the check passed, as a refusal where it did not.
    fn to_answer(&self) -> Result<String, String> {
        let words = self.to_words();
        if matches!(self, Outcome::Checked(Check::Accepted { .. })) { Ok(words) } else { Err(words) }
    }

    /// The log line of what the check came to.
    pub fn to_log_line(&self) -> String {
        format!("hermes: {}", self.to_words())
    }
}

/// A step of a check: a request to send through the tunnel, or what the check came to.
pub enum Step {
    Send(Vec<u8>),
    Done(Outcome),
}

// The part of the check that waits to be asked.
enum Phase {
    Health,
    Key,
    Done(Outcome),
}

/// The course of one check, made from the address, the profile, the key kept or none, and whether the tunnel carries.
pub struct Machine {
    address: SocketAddrV4,
    profile: Profile,
    key: Option<String>,
    carries: bool,
    phase: Phase,
    service: Duration,
}

impl Machine {
    /// A check of the address and profile, with the key kept or none, by a tunnel that carries a request or does not.
    pub fn new(address: SocketAddrV4, profile: Profile, key: Option<String>, carries: bool) -> Machine {
        Machine { address, profile, key, carries, phase: Phase::Health, service: Duration::ZERO }
    }

    /// What the check does next: the request to send, or what it came to.
    pub fn next_step(&mut self) -> Step {
        if !self.carries {
            return Step::Done(Outcome::NoTunnel);
        }
        match core::mem::replace(&mut self.phase, Phase::Done(Outcome::NoTunnel)) {
            Phase::Health => match to_request(self.address, &to_profile_path(self.profile, HEALTH), None) {
                Some(request) => {
                    self.phase = Phase::Health;
                    Step::Send(request)
                }
                None => {
                    let outcome = Outcome::Unreached(NO_REQUEST.to_string());
                    self.phase = Phase::Done(outcome.clone());
                    Step::Done(outcome)
                }
            },
            Phase::Key => {
                let request = self
                    .key
                    .as_deref()
                    .and_then(|key| to_request(self.address, &to_profile_path(self.profile, SESSIONS), Some(key)));
                match request {
                    Some(request) => {
                        self.phase = Phase::Key;
                        Step::Send(request)
                    }
                    None => {
                        let outcome = Outcome::Unreached(NO_REQUEST.to_string());
                        self.phase = Phase::Done(outcome.clone());
                        Step::Done(outcome)
                    }
                }
            }
            Phase::Done(outcome) => {
                let outcome = outcome.clone();
                self.phase = Phase::Done(outcome.clone());
                Step::Done(outcome)
            }
        }
    }

    /// Takes the status of the answer to the request just sent, and how long it took.
    pub fn take_answer(&mut self, status: u16, took: Duration) {
        self.phase = match self.phase {
            Phase::Health if is_service_ok(status) => {
                self.service = took;
                if self.key.is_some() { Phase::Key } else { Phase::Done(Outcome::Checked(Check::Service { took })) }
            }
            Phase::Health => Phase::Done(Outcome::Unanswered(Some(status))),
            Phase::Key => Phase::Done(match key_state(status) {
                Some(KeyState::Accepted) => Outcome::Checked(Check::Accepted { service: self.service, key: took }),
                Some(KeyState::Refused) => Outcome::Checked(Check::Refused { service: self.service, key: took }),
                None => Outcome::Unanswered(Some(status)),
            }),
            Phase::Done(_) => Phase::Done(Outcome::Unanswered(Some(status))),
        };
    }

    /// Takes the words of the error that ended the request just sent.
    pub fn take_error(&mut self, words: String) {
        self.phase = Phase::Done(Outcome::Unreached(words));
    }

    /// Takes the words of the network's refusal to be held.
    pub fn take_refusal(&mut self, words: String) {
        self.phase = Phase::Done(Outcome::Offline(words));
    }
}

/// A step of a Hermes turn: a request, an id to keep, the stream to read, or what the turn came to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TurnStep {
    CreateSession(Vec<u8>),
    ForkSession(Vec<u8>),
    KeepSession(Kept),
    SendTurn(Vec<u8>),
    Listen,
    Done(TurnResult),
}

/// What a Hermes turn came to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TurnResult {
    Completed,
    KeyRefused,
    NotFound,
    NotYours,
    Status(u16),
    Failed(String),
    Unreached(String),
    NotKept(String),
}

impl TurnResult {
    /// The log line of what the turn came to.
    pub fn to_log_line(&self) -> String {
        format!("hermes: {}", self.to_words())
    }

    fn to_words(&self) -> String {
        match self {
            TurnResult::Completed => "the turn was answered".to_string(),
            TurnResult::KeyRefused => "the key is refused".to_string(),
            TurnResult::NotFound => "the session is gone".to_string(),
            TurnResult::NotYours => PERMISSION_DENIED.to_string(),
            TurnResult::Status(status) => format!("the service did not answer: status {status}"),
            TurnResult::Failed(words) => words.clone(),
            TurnResult::Unreached(reason) => reason.clone(),
            TurnResult::NotKept(reason) => format!("the session is not kept: {reason}"),
        }
    }
}

/// The end of a turn's stream.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ending {
    Done,
    Failed(String),
}

/// What the stream of a turn gave.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum StreamEvent {
    Reply(Event),
    End(Ending),
}

fn to_stream_event(name: &str, data: &str) -> Option<StreamEvent> {
    match name {
        "assistant.delta" => {
            Some(StreamEvent::Reply(Event::Text(text_at(data, &["delta"]).map(unescape).unwrap_or_default())))
        }
        "tool.started" | "tool.progress" => Some(StreamEvent::Reply(Event::Searching)),
        "run.completed" => Some(StreamEvent::End(Ending::Done)),
        "run.failed" => Some(StreamEvent::End(Ending::Failed(to_failure(data, "the run failed")))),
        "run.cancelled" => Some(StreamEvent::End(Ending::Failed(to_failure(data, "the run was cancelled")))),
        "error" => Some(StreamEvent::End(Ending::Failed(to_failure(data, "the service failed")))),
        "approval.request" => Some(StreamEvent::End(Ending::Failed(APPROVAL_WORDS.to_string()))),
        _ => None,
    }
}

fn to_failure(data: &str, fallback: &str) -> String {
    text_at(data, &["message"])
        .or_else(|| text_at(data, &["error", "message"]))
        .map(unescape)
        .filter(|words| !words.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// A reader of a turn's server-sent events.
#[derive(Default)]
pub struct Stream {
    events: EventStream,
    first_reply: Option<Duration>,
    end: Option<Duration>,
    tools: u32,
}

impl Stream {
    /// Hands on what each event `bytes` complete says of the reply, and holds an event that has not ended.
    pub fn take(&mut self, bytes: &[u8], elapsed: Duration, mut on_event: impl FnMut(StreamEvent)) {
        let Stream { events, first_reply, end, tools } = self;
        events.take_named(bytes, |name, data| {
            if name == "assistant.delta" && first_reply.is_none() {
                *first_reply = Some(elapsed);
            }
            if name == "tool.started" {
                *tools += 1;
            }
            if let Some(event) = to_stream_event(name, data) {
                if matches!(event, StreamEvent::End(_)) && end.is_none() {
                    *end = Some(elapsed);
                }
                on_event(event);
            }
        });
    }

    /// The log line of the turn's stream: its first reply, its end, its tools and how it ended.
    pub fn to_log_line(&self, result: &TurnResult) -> String {
        let first = self.first_reply.map_or_else(|| "never came".to_string(), |at| format!("in {} ms", at.as_millis()));
        let end = self.end.map_or_else(|| "never came".to_string(), |at| format!("in {} ms", at.as_millis()));
        format!(
            "hermes: the turn's first reply {first}, its end {end}, {} tool.started, {}",
            self.tools,
            result.to_words()
        )
    }
}

enum TurnPhase {
    Start,
    Creating,
    Fork,
    Forking,
    Keep(Kept),
    Keeping,
    Send,
    Sending,
    Listen,
    Done(TurnResult),
}

/// A message of a turn: its text, and the JPEG of the photo that came with it, or none.
pub struct Message {
    pub(crate) text: String,
    photo: Option<Vec<u8>>,
}

impl Message {
    /// A message of that text and the JPEG of the photo that came with it, or none.
    pub fn new(text: String, photo: Option<Vec<u8>>) -> Message {
        Message { text, photo }
    }
}

/// The course of one turn, made from the address, the profile, the key, the session kept or none, the messages and the title a session it makes goes by.
pub struct Turn {
    address: SocketAddrV4,
    profile: Profile,
    key: String,
    session: Option<Kept>,
    messages: Vec<Message>,
    title: String,
    phase: TurnPhase,
    retried: bool,
    is_forked: bool,
    has_reply: bool,
    fork_line: Option<String>,
}

impl Turn {
    /// A turn of the messages through the session kept or none.
    pub fn new(
        address: SocketAddrV4,
        profile: Profile,
        key: String,
        session: Option<Kept>,
        messages: Vec<Message>,
        title: String,
    ) -> Turn {
        Turn {
            address,
            profile,
            key,
            session,
            messages,
            title,
            phase: TurnPhase::Start,
            retried: false,
            is_forked: false,
            has_reply: false,
            fork_line: None,
        }
    }

    /// Notes that a reply has begun, so a refusal after it is the turn's failure.
    pub fn note_reply(&mut self) {
        self.has_reply = true;
    }

    /// The line the last fork left for the log, where it left one.
    pub fn take_fork_line(&mut self) -> Option<String> {
        self.fork_line.take()
    }

    /// What the turn does next: a request, an id to keep, the stream to read, or what it came to.
    pub fn next_step(&mut self) -> TurnStep {
        loop {
            match core::mem::replace(&mut self.phase, TurnPhase::Start) {
                TurnPhase::Start => {
                    if self.session.is_some() {
                        self.phase = TurnPhase::Send;
                        continue;
                    }
                    match self.create_request() {
                        Some(request) => {
                            self.phase = TurnPhase::Creating;
                            return TurnStep::CreateSession(request);
                        }
                        None => return self.finish(TurnResult::Unreached(NO_REQUEST.to_string())),
                    }
                }
                TurnPhase::Fork => match self.fork_request() {
                    Some(request) => {
                        self.phase = TurnPhase::Forking;
                        return TurnStep::ForkSession(request);
                    }
                    None => return self.finish(TurnResult::Unreached(NO_REQUEST.to_string())),
                },
                TurnPhase::Keep(session) => {
                    self.phase = TurnPhase::Keeping;
                    return TurnStep::KeepSession(session);
                }
                TurnPhase::Send => match self.send_request() {
                    Some(request) => {
                        self.phase = TurnPhase::Sending;
                        return TurnStep::SendTurn(request);
                    }
                    None => return self.finish(TurnResult::Unreached(NO_REQUEST.to_string())),
                },
                TurnPhase::Listen => {
                    self.phase = TurnPhase::Listen;
                    return TurnStep::Listen;
                }
                TurnPhase::Done(result) => {
                    let result = result.clone();
                    self.phase = TurnPhase::Done(result.clone());
                    return TurnStep::Done(result);
                }
                waiting @ (TurnPhase::Creating | TurnPhase::Forking | TurnPhase::Keeping | TurnPhase::Sending) => {
                    self.phase = waiting;
                    return TurnStep::Done(TurnResult::Failed(NOT_FOLLOWED.to_string()));
                }
            }
        }
    }

    /// Takes the status of the answer to the request just sent, with the body of a session made.
    pub fn take_status(&mut self, status: u16, body: &[u8]) {
        match &self.phase {
            TurnPhase::Creating => {
                self.phase = match status {
                    CREATED => match read_created(status, body, &self.title) {
                        Ok(session) => {
                            self.session = Some(session.clone());
                            TurnPhase::Keep(session)
                        }
                        Err(words) => TurnPhase::Done(TurnResult::Failed(words)),
                    },
                    UNAUTHORIZED => TurnPhase::Done(TurnResult::KeyRefused),
                    other => TurnPhase::Done(TurnResult::Status(other)),
                };
            }
            TurnPhase::Forking => {
                let source = self.session.as_ref().map(|session| session.id.clone()).unwrap_or_default();
                self.phase = match status {
                    CREATED => match read_forked(status, body) {
                        Ok(fork) => {
                            self.is_forked = true;
                            self.fork_line =
                                Some(format!("hermes: {source} is another surface's, forked into {}", fork.id));
                            self.session = Some(fork.clone());
                            TurnPhase::Keep(fork)
                        }
                        Err(words) => {
                            self.fork_line = Some(format!("hermes: forking {source} failed: {words}"));
                            TurnPhase::Done(TurnResult::Failed(words))
                        }
                    },
                    UNAUTHORIZED => {
                        self.fork_line = Some(format!("hermes: forking {source} failed: {KEY_REFUSED_WORDS}"));
                        TurnPhase::Done(TurnResult::KeyRefused)
                    }
                    NOT_FOUND => {
                        self.fork_line = Some(format!("hermes: forking {source} failed: {NO_SUCH_SESSION_WORDS}"));
                        TurnPhase::Done(TurnResult::Failed(String::from(NO_SUCH_SESSION_WORDS)))
                    }
                    other => {
                        let words = format!("the service did not answer: status {other}");
                        self.fork_line = Some(format!("hermes: forking {source} failed: {words}"));
                        TurnPhase::Done(TurnResult::Status(other))
                    }
                };
            }
            TurnPhase::Sending => {
                self.phase = match status {
                    OK => TurnPhase::Listen,
                    UNAUTHORIZED => TurnPhase::Done(TurnResult::KeyRefused),
                    NOT_FOUND if !self.retried => {
                        self.retried = true;
                        self.session = None;
                        TurnPhase::Start
                    }
                    NOT_FOUND => TurnPhase::Done(TurnResult::NotFound),
                    other => TurnPhase::Done(TurnResult::Status(other)),
                };
            }
            _ => self.phase = TurnPhase::Done(TurnResult::Status(status)),
        }
    }

    /// Takes the outcome of keeping the session's id.
    pub fn take_kept(&mut self, result: Result<(), String>) {
        if matches!(&self.phase, TurnPhase::Keeping) {
            self.phase = match result {
                Ok(()) => TurnPhase::Send,
                Err(reason) => TurnPhase::Done(TurnResult::NotKept(reason)),
            };
        }
    }

    /// Takes the end of the stream.
    pub fn take_end(&mut self, ending: Ending) {
        self.phase = match ending {
            Ending::Done => TurnPhase::Done(TurnResult::Completed),
            Ending::Failed(words)
                if words == PERMISSION_DENIED && !self.has_reply && !self.is_forked && self.session.is_some() =>
            {
                TurnPhase::Fork
            }
            Ending::Failed(words) if words == PERMISSION_DENIED => TurnPhase::Done(TurnResult::NotYours),
            Ending::Failed(words) => TurnPhase::Done(TurnResult::Failed(words)),
        };
    }

    /// Takes the words of the error that ended the request just sent.
    pub fn take_error(&mut self, words: String) {
        if matches!(self.phase, TurnPhase::Forking)
            && let Some(source) = self.session.as_ref()
        {
            self.fork_line = Some(format!("hermes: forking {} failed: {words}", source.id));
        }
        self.phase = TurnPhase::Done(TurnResult::Unreached(words));
    }

    fn create_request(&self) -> Option<Vec<u8>> {
        to_create_request(self.address, self.profile, &self.key, &self.title)
    }

    fn fork_request(&self) -> Option<Vec<u8>> {
        to_fork_request(self.address, self.profile, self.session.as_ref()?, &self.key)
    }

    fn send_request(&self) -> Option<Vec<u8>> {
        let id = self.session.as_ref()?.id.as_str();
        let path = to_profile_path(self.profile, &format!("{SESSION}/{id}{CHAT}"));
        let body = self.to_body();
        to_post(self.address, &path, &self.key, STREAM, body.as_bytes())
    }

    fn to_body(&self) -> String {
        if self.messages.iter().all(|message| message.photo.is_none()) {
            let mut text = String::new();
            for (index, message) in self.messages.iter().enumerate() {
                if index > 0 {
                    text.push_str("\n\n");
                }
                text.push_str(&message.text);
            }
            return format!("{{\"message\":\"{}\"}}", escape(&text));
        }
        let mut parts = String::new();
        for message in &self.messages {
            if !parts.is_empty() {
                parts.push(',');
            }
            match message.photo.as_deref() {
                Some(photo) => {
                    let text = message::to_shown_messages(&message.text).0;
                    parts.push_str(&content_parts(&text, core::slice::from_ref(&photo)));
                }
                None => parts.push_str(&content_parts(&message.text, &[])),
            }
        }
        format!("{{\"message\":[{parts}]}}")
    }

    fn finish(&mut self, result: TurnResult) -> TurnStep {
        self.phase = TurnPhase::Done(result.clone());
        TurnStep::Done(result)
    }
}

fn session_id(body: &[u8]) -> Option<String> {
    let text = core::str::from_utf8(body).ok()?;
    let id = text_at(text, &["session", "id"]).map(unescape)?;
    is_session_id(&id).then_some(id)
}

/// What became of the current session.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Current {
    /// The session changed to this one.
    Session(Kept),
    /// The session changed to none.
    None,
    /// The change did not happen, with why.
    Failed(String),
}

/// The part's report.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    /// Whether a key is kept, once that is known anew.
    pub has_key: Option<bool>,
    /// What keeping or forgetting a key came to, with the reason it failed.
    pub store: Option<Result<(), String>>,
    /// The console's answer to a check.
    pub check: Option<Result<String, String>>,
    // The list of sessions, as it came, or why it did not.
    pub(crate) sessions: Option<Result<Vec<Session>, String>>,
    /// What became of the current session.
    pub current: Option<Current>,
    // The page a fetch asked for, with the number of the ask.
    pub(crate) page: Option<Fetched>,
}

impl Report {
    /// The report of a key the console handed over.
    pub fn from_keep(result: Result<(), String>) -> Report {
        Report { has_key: result.is_ok().then_some(true), store: Some(result), ..Report::default() }
    }

    /// The report of a key the console forgot.
    pub fn from_forget(result: Result<(), String>) -> Report {
        Report { has_key: result.is_ok().then_some(false), store: Some(result), ..Report::default() }
    }

    /// The report of a check.
    pub fn from_check(outcome: Outcome) -> Report {
        Report { check: Some(outcome.to_answer()), ..Report::default() }
    }

    /// The report of the sessions list.
    pub fn from_list(list: Result<Vec<Session>, String>) -> Report {
        Report { sessions: Some(list), ..Report::default() }
    }

    /// The report of a session switched to.
    pub fn from_current(current: Kept) -> Report {
        Report { current: Some(Current::Session(current)), ..Report::default() }
    }

    /// The report of a session forgotten.
    pub fn from_forgotten() -> Report {
        Report { current: Some(Current::None), ..Report::default() }
    }

    /// The report of a session that could not be changed.
    pub fn from_current_failed(reason: String) -> Report {
        Report { current: Some(Current::Failed(reason)), ..Report::default() }
    }

    /// The report of a fetch of a session's messages.
    pub fn from_messages(number: u32, page: Page) -> Report {
        Report { page: Some(Fetched { number, page }), ..Report::default() }
    }

    fn merge(self, newer: Report) -> Report {
        Report {
            has_key: newer.has_key.or(self.has_key),
            store: newer.store.or(self.store),
            check: newer.check.or(self.check),
            sessions: newer.sessions.or(self.sessions),
            current: newer.current.or(self.current),
            page: newer.page.or(self.page),
        }
    }
}

/// An order to the part's thread, done in order.
pub enum Order {
    Keep(String),
    Forget,
    // The address the tunnel routes, the profile, and whether the tunnel carries a request.
    Check { address: SocketAddrV4, profile: Profile, carries: bool },
    // The address the tunnel routes and the profile whose sessions are listed.
    List { address: SocketAddrV4, profile: Profile },
    // The profile whose kept session is read.
    Current { profile: Profile },
    // The session switched to, which keeps its id and title.
    Switch { profile: Profile, session: Kept },
    // Forgets the kept session, so the next turn makes one.
    New,
    // Reads the kept session's latest messages for the ask numbered `number`, on a clock `offset` minutes ahead of UTC.
    Messages { address: SocketAddrV4, profile: Profile, offset: i16, number: u32 },
}

/// The state the part's thread and the main loop share.
#[derive(Default)]
pub struct State {
    report: Report,
    orders: VecDeque<Order>,
    is_working: bool,
}

impl State {
    /// Queues an order.
    pub fn order(&mut self, order: Order) {
        self.orders.push_back(order);
    }

    /// The thread's next order, which it then works on.
    pub fn next_order(&mut self) -> Option<Order> {
        let order = self.orders.pop_front()?;
        self.is_working = true;
        Some(order)
    }

    /// Notes whether a key is kept.
    pub fn set_has_key(&mut self, has_key: Option<bool>) {
        self.report.has_key = has_key;
    }

    /// Merges an order's report into the waiting one.
    pub fn add_report(&mut self, report: Report) {
        self.is_working = false;
        self.report = core::mem::take(&mut self.report).merge(report);
    }

    /// Takes the report.
    pub fn take_report(&mut self) -> Report {
        core::mem::take(&mut self.report)
    }

    /// True while no order waits and none is being done.
    pub fn is_off(&self) -> bool {
        self.orders.is_empty() && !self.is_working
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESS: SocketAddrV4 = SocketAddrV4::new(core::net::Ipv4Addr::new(10, 2, 0, 5), 8642);
    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn list_request_bytes() {
        let request = to_list_request(ADDRESS, Profile::default(), "secret-key").unwrap();
        let text = String::from_utf8(request).unwrap();
        assert!(text.starts_with("GET /p/post-assistant/api/sessions?limit=200&offset=0 HTTP/1.1\r\n"));
        assert!(text.contains("Authorization: Bearer secret-key\r\n"));
        assert!(text.ends_with("\r\n\r\n"), "one page of the list, asked for with the key");
    }

    const LIST_ANSWER: &str = r#"{"object":"list","data":[
        {"id":"old","title":"Old words","preview":null,"source":"api_server","message_count":3,"last_active":95.5,"started_at":90.125},
        {"id":"cron","title":"Scheduled","source":"cron","message_count":0,"last_active":100.0},
        {"id":"empty","title":null,"preview":"never said","source":"api_server","message_count":0,"last_active":100.0},
        {"id":"preview","title":null,"preview":"Hello there my friend how are you today","source":"local","message_count":2,"last_active":101.25},
        {"id":"new","title":"New words","source":"api_server","message_count":1,"last_active":200.0}
    ],"limit":200,"offset":0,"has_more":false}"#;

    #[test]
    fn list_rows_read_and_filtered() {
        let current = Kept { id: "rabbit".to_string(), title: Some("Rabbit R1".to_string()) };
        let rows = read_list(OK, LIST_ANSWER.as_bytes(), Some(&current)).unwrap();
        assert_eq!(
            rows.iter().map(|row| (row.id.as_str(), row.title.as_str())).collect::<Vec<_>>(),
            [
                ("new", "New words"),
                ("preview", "Hello there my friend how are"),
                ("old", "Old words"),
                ("rabbit", "Rabbit R1")
            ],
            "newest activity first, a preview for a missing title, the current one always"
        );
        assert_eq!(rows[2].last_active, 95, "a fractional second is its whole part");
        assert_eq!(rows[2].message_count, 3);
    }

    #[test]
    fn list_bound() {
        let mut data = String::new();
        for at in 0..35 {
            data.push_str(&format!(
                "{{\"id\":\"s{at}\",\"title\":\"S {at}\",\"source\":\"api_server\",\"message_count\":1,\"last_active\":{}}},",
                1_000 - at
            ));
        }
        data.push_str("{\"id\":\"current\",\"title\":\"Rabbit R1\",\"source\":\"api_server\",\"message_count\":1,\"last_active\":1}");
        let answer = format!("{{\"data\":[{data}]}}");
        let current = Kept { id: "current".to_string(), title: Some("Rabbit R1".to_string()) };
        let rows = read_list(OK, answer.as_bytes(), Some(&current)).unwrap();
        assert_eq!(rows.len(), LIST_MOST, "at most thirty rows");
        assert_eq!(rows[0].id, "s0", "the newest is first");
        assert!(rows.iter().any(|row| row.id == "current"), "the current session is within the bound");
    }

    #[test]
    fn list_failures() {
        assert_eq!(read_list(OK, b"{}", None), Err(NO_LIST_WORDS.to_string()));
        assert_eq!(read_list(OK, b"not json", None), Err(NO_LIST_WORDS.to_string()));
        assert_eq!(read_list(UNAUTHORIZED, b"", None), Err(KEY_REFUSED_WORDS.to_string()));
        assert_eq!(read_list(500, b"", None), Err("the service did not answer: status 500".to_string()));
    }

    const MESSAGES_ANSWER: &str = r#"{"object":"list","session_id":"sess_1","data":[
        {"id":1,"role":"user","content":"[Friday 16 October 2026, 14:02, Vienna, spoken] Hello [With this message, a photo the user took with the device's camera.]","timestamp":1795894800.5},
        {"id":2,"role":"assistant","content":"Hi there","timestamp":1795894810,"reasoning":"think"},
        {"id":3,"role":"tool","content":"tool words","tool_name":"x","timestamp":1795894820},
        {"id":4,"role":"system","content":"system words","timestamp":1795894830},
        {"id":5,"role":"assistant","content":null,"tool_calls":[{"id":"c"}],"timestamp":1795894840},
        {"id":6,"role":"assistant","content":"hidden","display_kind":"hidden","timestamp":1795894850},
        {"id":7,"role":"user","content":[{"type":"input_text","text":"[Saturday 17 October 2026, 09:05, typed] Second day"},{"type":"input_image","image_url":"data:image/jpeg;base64,AA=="}],"timestamp":1795981500}
    ],"pagination":{"limit":200,"offset":0,"order":"latest","returned":7}}"#;

    #[test]
    fn messages_request_bytes() {
        let session = Kept { id: "sess_1".to_string(), title: None };
        let request = to_messages_request(ADDRESS, Profile::default(), &session, "secret-key").unwrap();
        let text = String::from_utf8(request).unwrap();
        assert!(
            text.starts_with("GET /p/post-assistant/api/sessions/sess_1/messages?limit=200&order=latest HTTP/1.1\r\n"),
            "the session's latest messages under the profile, {SHOWN_MESSAGES} at most"
        );
        assert!(text.contains("Authorization: Bearer secret-key\r\n"));
        let bad = Kept { id: "a/b".to_string(), title: None };
        assert!(to_messages_request(ADDRESS, Profile::default(), &bad, "secret-key").is_none(), "no path out of an id");
    }

    #[test]
    fn messages_rows_read_in_order() {
        let days = read_messages(OK, MESSAGES_ANSWER.as_bytes(), 0).unwrap();
        let keys: Vec<&str> = days.iter().map(|day| day.day.as_str()).collect();
        assert_eq!(keys, ["20261128", "20261129"], "the rows' days, oldest first, the order the answer holds");
        let first = &days[0].entries;
        assert_eq!(
            first.iter().map(|entry| (entry.kind, entry.text.as_str())).collect::<Vec<_>>(),
            [(EntryKind::User(InputKind::Voice), "Hello"), (EntryKind::Robot, "Hi there")],
            "a user's words without the stamp and the photo's words, then the robot's reply"
        );
        assert_eq!(first[0].time, "19:40", "the row's timestamp as the local time of day");
        let second = &days[1].entries;
        assert_eq!(
            second.iter().map(|entry| (entry.kind, entry.text.as_str())).collect::<Vec<_>>(),
            [(EntryKind::User(InputKind::Text), "Second day"), (EntryKind::Shown, "")],
            "typed parts joined, and an image part a paper clip that names no file"
        );
        assert_eq!(second[0].time, "19:45", "the local time of a timestamp that carries a fraction");
        assert!(second.iter().all(|entry| entry.photo.is_none()), "a fetched photo has no kept file");
    }

    #[test]
    fn messages_take_the_settings_offset() {
        let answer = br#"{"data":[{"role":"user","content":"no stamp","timestamp":1795894800}]}"#;
        let days = read_messages(OK, answer, 300).unwrap();
        assert_eq!((days[0].day.as_str(), days[0].entries[0].time.as_str()), ("20261129", "00:40"));
        assert_eq!(days[0].entries[0].text, "no stamp", "a message without a stamp keeps its words");
    }

    #[test]
    fn messages_failures() {
        assert_eq!(read_messages(NOT_FOUND, b"", 0), Err(NO_SUCH_SESSION_WORDS.to_string()));
        assert_eq!(read_messages(UNAUTHORIZED, b"", 0), Err(KEY_REFUSED_WORDS.to_string()));
        assert_eq!(read_messages(OK, b"{}", 0), Err(NO_MESSAGES_WORDS.to_string()));
        assert_eq!(read_messages(OK, b"not json", 0), Err(NO_MESSAGES_WORDS.to_string()));
        assert_eq!(read_messages(500, b"", 0), Err("the service did not answer: status 500".to_string()));
        assert_eq!(read_messages(OK, br#"{"data":[]}"#, 0), Ok(Vec::new()), "a session with no message shows none");
    }

    #[test]
    fn created_session_read() {
        assert_eq!(
            read_created(CREATED, br#"{"session":{"id":"sess_1"}}"#, "Rabbit R1"),
            Ok(Kept { id: "sess_1".to_string(), title: Some("Rabbit R1".to_string()) })
        );
        assert_eq!(read_created(CREATED, b"{}", "Rabbit R1"), Err(NO_SESSION_WORDS.to_string()));
        assert_eq!(read_created(UNAUTHORIZED, b"", "Rabbit R1"), Err(KEY_REFUSED_WORDS.to_string()));
        assert_eq!(read_created(500, b"", "Rabbit R1"), Err("the service did not answer: status 500".to_string()));
    }

    #[test]
    fn fork_request_bytes() {
        let request = to_fork_request(ADDRESS, Profile::default(), &kept("sess_1"), "secret-key").unwrap();
        let text = String::from_utf8(request).unwrap();
        assert!(
            text.starts_with("POST /p/post-assistant/api/sessions/sess_1/fork HTTP/1.1\r\n"),
            "the session's fork under the profile"
        );
        assert!(text.contains("Authorization: Bearer secret-key\r\n"));
        assert!(text.contains("Content-Type: application/json\r\n"), "the body is JSON");
        assert!(text.ends_with("\r\n\r\n{}"), "an empty body forks the session, {text}");
        assert!(
            to_fork_request(ADDRESS, Profile::default(), &kept("a/b"), "secret-key").is_none(),
            "no path out of an id"
        );
    }

    #[test]
    fn forked_session_read() {
        assert_eq!(
            read_forked(CREATED, br#"{"object":"hermes.session","session":{"id":"fork_1","title":"Rabbit R1 fork"}}"#),
            Ok(Kept { id: "fork_1".to_string(), title: Some("Rabbit R1 fork".to_string()) })
        );
        assert_eq!(
            read_forked(CREATED, br#"{"session":{"id":"fork_1"}}"#),
            Ok(Kept { id: "fork_1".to_string(), title: None }),
            "a fork without a title reads with none"
        );
        assert_eq!(read_forked(CREATED, b"{}"), Err(NO_SESSION_WORDS.to_string()));
        assert_eq!(read_forked(CREATED, b"not json"), Err(NO_SESSION_WORDS.to_string()));
        assert_eq!(read_forked(NOT_FOUND, b""), Err(NO_SUCH_SESSION_WORDS.to_string()));
        assert_eq!(read_forked(UNAUTHORIZED, b""), Err(KEY_REFUSED_WORDS.to_string()));
        assert_eq!(read_forked(500, b""), Err("the service did not answer: status 500".to_string()));
    }

    fn sent(step: Step) -> String {
        match step {
            Step::Send(request) => String::from_utf8(request).unwrap(),
            Step::Done(outcome) => panic!("the check ended before a request: {outcome:?}"),
        }
    }

    fn done(step: Step) -> Outcome {
        match step {
            Step::Done(outcome) => outcome,
            Step::Send(_) => panic!("a request was asked for"),
        }
    }

    #[test]
    fn request_bytes() {
        let user_agent = format!("User-Agent: {USER_AGENT}\r\n");
        let mut machine = Machine::new(ADDRESS, Profile::default(), Some("secret-key".into()), true);
        let health = sent(machine.next_step());
        assert_eq!(
            health,
            format!(
                "GET /p/post-assistant/health HTTP/1.1\r\nHost: 10.2.0.5:8642\r\n{user_agent}Accept: application/json\r\nConnection: close\r\n\r\n"
            ),
            "the health check of the default profile goes without a key"
        );
        machine.take_answer(OK, Duration::from_millis(45));
        let key = sent(machine.next_step());
        assert_eq!(
            key,
            format!(
                "GET /p/post-assistant/api/sessions?limit=1 HTTP/1.1\r\nHost: 10.2.0.5:8642\r\n{user_agent}Accept: application/json\r\nConnection: close\r\nAuthorization: Bearer secret-key\r\n\r\n"
            ),
            "the sessions go under the profile with the key as its bearer, and never in the log"
        );
    }

    #[test]
    fn check_courses() {
        let (service, key) = (Duration::from_millis(45), Duration::from_millis(62));
        assert_eq!(
            done(Machine::new(ADDRESS, Profile::default(), Some("secret-key".into()), false).next_step()),
            Outcome::NoTunnel,
            "a tunnel that does not carry sends nothing"
        );
        let mut offline = Machine::new(ADDRESS, Profile::default(), Some("secret-key".into()), true);
        assert!(matches!(offline.next_step(), Step::Send(_)));
        offline.take_refusal("the network is not there".into());
        assert_eq!(
            done(offline.next_step()),
            Outcome::Offline("the network is not there".into()),
            "a refused hold ends the check"
        );
        let mut unreached = Machine::new(ADDRESS, Profile::default(), Some("secret-key".into()), true);
        assert!(matches!(unreached.next_step(), Step::Send(_)));
        unreached.take_error("connection refused".into());
        assert_eq!(done(unreached.next_step()), Outcome::Unreached("connection refused".into()));
        let mut unanswered = Machine::new(ADDRESS, Profile::default(), Some("secret-key".into()), true);
        assert!(matches!(unanswered.next_step(), Step::Send(_)));
        unanswered.take_answer(500, service);
        assert_eq!(done(unanswered.next_step()), Outcome::Unanswered(Some(500)));
        let mut none = Machine::new(ADDRESS, Profile::default(), None, true);
        assert!(matches!(none.next_step(), Step::Send(_)));
        none.take_answer(OK, service);
        assert_eq!(done(none.next_step()), Outcome::Checked(Check::Service { took: service }));
        let mut accepted = Machine::new(ADDRESS, Profile::default(), Some("secret-key".into()), true);
        assert!(matches!(accepted.next_step(), Step::Send(_)));
        accepted.take_answer(OK, service);
        assert!(matches!(accepted.next_step(), Step::Send(_)));
        accepted.take_answer(OK, key);
        assert_eq!(
            done(accepted.next_step()),
            Outcome::Checked(Check::Accepted { service, key }),
            "the key's request follows a good health answer"
        );
        let mut refused = Machine::new(ADDRESS, Profile::default(), Some("secret-key".into()), true);
        assert!(matches!(refused.next_step(), Step::Send(_)));
        refused.take_answer(OK, service);
        assert!(matches!(refused.next_step(), Step::Send(_)));
        refused.take_answer(UNAUTHORIZED, key);
        assert_eq!(done(refused.next_step()), Outcome::Checked(Check::Refused { service, key }));
        let mut unknown = Machine::new(ADDRESS, Profile::default(), Some("secret-key".into()), true);
        assert!(matches!(unknown.next_step(), Step::Send(_)));
        unknown.take_answer(OK, service);
        assert!(matches!(unknown.next_step(), Step::Send(_)));
        unknown.take_answer(500, key);
        assert_eq!(
            done(unknown.next_step()),
            Outcome::Unanswered(Some(500)),
            "a status that says nothing of the key is no refusal"
        );
    }

    #[test]
    fn answers_read() {
        assert!(is_service_ok(OK));
        assert_eq!(
            [200, 204, 401, 500].map(is_service_ok),
            [true, false, false, false],
            "only a 200 is the service saying it is there"
        );
        assert_eq!(key_state(OK), Some(KeyState::Accepted));
        assert_eq!(key_state(UNAUTHORIZED), Some(KeyState::Refused), "a 401 refuses the key");
        assert_eq!([204, 403, 500].map(key_state), [None, None, None], "any other status says nothing of the key");
    }

    #[test]
    fn outcome_words() {
        let (service, key) = (Duration::from_millis(45), Duration::from_millis(62));
        assert_eq!(
            Outcome::Checked(Check::Accepted { service, key }).to_answer(),
            Ok("service ok in 45 ms, key accepted in 62 ms".to_string())
        );
        assert_eq!(
            Outcome::Checked(Check::Refused { service, key }).to_answer(),
            Err("service ok in 45 ms, key refused in 62 ms".to_string())
        );
        assert_eq!(
            Outcome::Checked(Check::Service { took: service }).to_answer(),
            Err("service ok in 45 ms, no key is kept".to_string())
        );
        assert_eq!(Outcome::NoTunnel.to_answer(), Err(NO_TUNNEL.to_string()));
        assert_eq!(
            Outcome::Offline("the network is not there".into()).to_answer(),
            Err("no network: the network is not there".to_string())
        );
        assert_eq!(
            Outcome::Unreached("connection refused".into()).to_answer(),
            Err("connection refused".to_string()),
            "the connection's own error"
        );
        assert_eq!(
            Outcome::Unanswered(Some(500)).to_answer(),
            Err("the service did not answer: status 500".to_string())
        );
        assert_eq!(Outcome::Unanswered(None).to_answer(), Err("the service did not answer".to_string()));
        assert_eq!(
            Outcome::Checked(Check::Accepted { service, key }).to_log_line(),
            "hermes: service ok in 45 ms, key accepted in 62 ms"
        );
        assert_eq!(Outcome::NoTunnel.to_log_line(), "hermes: the tunnel is not up");
        assert_eq!(service::NO_ADDRESS, "no address is set");
    }

    #[test]
    fn reports() {
        assert_eq!(
            Report::from_keep(Ok(())),
            Report { has_key: Some(true), store: Some(Ok(())), ..Report::default() },
            "a key kept is a key kept"
        );
        assert_eq!(
            Report::from_keep(Err("the partition is full".into())),
            Report { store: Some(Err("the partition is full".into())), ..Report::default() },
            "one that could not be kept leaves the word as it was"
        );
        assert_eq!(
            Report::from_forget(Ok(())),
            Report { has_key: Some(false), store: Some(Ok(())), ..Report::default() }
        );
        let outcome = Outcome::Checked(Check::Accepted { service: MS, key: MS });
        assert_eq!(
            Report::from_check(outcome),
            Report { check: Some(Ok("service ok in 1 ms, key accepted in 1 ms".into())), ..Report::default() }
        );
    }

    #[test]
    fn session_reports() {
        let session = Kept { id: "sess_1".to_string(), title: Some("Rabbit R1".to_string()) };
        let row =
            Session { id: "sess_1".to_string(), title: "Rabbit R1".to_string(), last_active: 7, message_count: 2 };
        assert_eq!(Report::from_list(Ok(Vec::from([row.clone()]))).sessions, Some(Ok(Vec::from([row]))));
        assert_eq!(
            Report::from_current(session.clone()).current,
            Some(Current::Session(session.clone())),
            "a switch keeps its title"
        );
        assert_eq!(
            Report::from_forgotten().current,
            Some(Current::None),
            "a forgotten session is told apart from one that was not"
        );
        assert_eq!(
            Report::from_current_failed("the partition is full".into()).current,
            Some(Current::Failed("the partition is full".into())),
            "a session that could not be switched reports why"
        );
        let mut state = State::default();
        state.add_report(Report::from_current(session.clone()));
        assert_eq!(state.take_report().current, Some(Current::Session(session)), "the current session is told once");
        state.add_report(Report::from_forgotten());
        assert_eq!(state.take_report().current, Some(Current::None), "none is told as none");
    }

    #[test]
    fn merged_reports() {
        let earlier = Report {
            has_key: Some(true),
            store: Some(Ok(())),
            check: Some(Err("key refused".into())),
            ..Report::default()
        };
        let later = Report { has_key: None, store: None, check: Some(Ok("ok".into())), ..Report::default() };
        assert_eq!(
            earlier.merge(later),
            Report { has_key: Some(true), store: Some(Ok(())), check: Some(Ok("ok".into())), ..Report::default() },
            "each field keeps the last it was told"
        );
        assert_eq!(
            Report::default().merge(Report { has_key: Some(false), ..Report::default() }).has_key,
            Some(false),
            "a partition that cannot tell leaves the word as it was"
        );
    }

    #[test]
    fn orders_in_turn() {
        let mut state = State::default();
        assert!(state.is_off());
        state.order(Order::Forget);
        assert!(!state.is_off(), "an order waits, so no sleep holds it");
        assert!(matches!(state.next_order(), Some(Order::Forget)) && !state.is_off());
        assert!(state.next_order().is_none());
        state.add_report(Report::from_forget(Ok(())));
        assert!(state.is_off(), "its report noted, nothing is left to do");
        assert_eq!(state.take_report().has_key, Some(false));
        assert_eq!(state.take_report(), Report::default(), "taken once");

        let check = Order::Check { address: ADDRESS, profile: Profile::default(), carries: true };
        state.order(check);
        assert!(matches!(state.next_order(), Some(Order::Check { .. })));
        state.set_has_key(Some(true));
        assert_eq!(state.take_report().has_key, Some(true), "a key kept is told before any order");
    }

    #[test]
    fn profile_names() {
        assert_eq!(Profile::default().as_str(), "post-assistant");
        for name in ["a", "post-assistant", "x_1-b", "0"] {
            assert_eq!(
                Profile::parse(name).map(|profile| profile.as_str().to_string()),
                Some(name.to_string()),
                "{name}"
            );
        }
        assert!(Profile::parse(&"a".repeat(PROFILE_MOST)).is_some(), "64 bytes is a name");
        for name in ["", "Post", "a b", "a/b", "a?", "ä"] {
            assert_eq!(Profile::parse(name), None, "{name:?}");
        }
        assert_eq!(Profile::parse(&"a".repeat(PROFILE_MOST + 1)), None, "65 bytes is no name");
        assert_eq!(format!("{}", Profile::default()), "post-assistant");
    }

    #[test]
    fn session_text_round_trip() {
        let profile = Profile::default();
        let session = Kept { id: "sess_1".to_string(), title: Some("Rabbit R1, 28 Nov 19:40".to_string()) };
        let text = to_session_text(profile, &session);
        assert_eq!(text, "post-assistant\nsess_1\nRabbit R1, 28 Nov 19:40\n");
        assert_eq!(parse_session(&text, profile), Some(session));
        let without_title = Kept { id: "sess_1".to_string(), title: None };
        assert_eq!(parse_session("post-assistant\nsess_1\n", profile), Some(without_title), "an older file has none");
        assert_eq!(
            parse_session(&text, Profile::parse("laptop").unwrap()),
            None,
            "a session kept under another profile is not this one's"
        );
        assert_eq!(parse_session("post-assistant\n", profile), None);
        assert_eq!(parse_session("post-assistant\na/b\n", profile), None, "an id the path cannot hold");
    }

    #[test]
    fn session_title_words() {
        assert_eq!(to_session_title(1_795_894_800), "Rabbit R1, 28 Nov 19:40");
        assert_eq!(to_session_title(1_767_604_020), "Rabbit R1, 5 Jan 09:07");
    }

    fn kept(id: &str) -> Kept {
        Kept { id: id.to_string(), title: None }
    }

    fn message(text: &str, photo: Option<&[u8]>) -> Message {
        Message::new(text.to_string(), photo.map(<[u8]>::to_vec))
    }

    fn turn_of(session: Option<&str>, messages: Vec<Message>) -> Turn {
        Turn::new(
            ADDRESS,
            Profile::default(),
            "secret-key".to_string(),
            session.map(kept),
            messages,
            "Rabbit R1".to_string(),
        )
    }

    fn turn(session: Option<&str>, text: &str) -> Turn {
        turn_of(session, vec![message(text, None)])
    }

    fn turn_request(step: TurnStep) -> String {
        match step {
            TurnStep::CreateSession(request) | TurnStep::ForkSession(request) | TurnStep::SendTurn(request) => {
                String::from_utf8(request).unwrap()
            }
            other => panic!("a request was expected: {other:?}"),
        }
    }

    #[test]
    fn profile_paths() {
        let profile = Profile::parse("laptop").unwrap();
        let mut machine = Machine::new(ADDRESS, profile, Some("secret-key".to_string()), true);
        assert!(sent(machine.next_step()).starts_with("GET /p/laptop/health HTTP/1.1\r\n"));
        machine.take_answer(OK, MS);
        assert!(sent(machine.next_step()).starts_with("GET /p/laptop/api/sessions?limit=1 HTTP/1.1\r\n"));
        let mut turn = Turn::new(
            ADDRESS,
            profile,
            "secret-key".to_string(),
            Some(kept("sess_1")),
            vec![message("hi", None)],
            "Rabbit R1".into(),
        );
        assert!(
            turn_request(turn.next_step()).starts_with("POST /p/laptop/api/sessions/sess_1/chat/stream HTTP/1.1\r\n")
        );
    }

    #[test]
    fn session_request() {
        let user_agent = format!("User-Agent: {USER_AGENT}\r\n");
        let profile = Profile::parse("laptop").unwrap();
        let title = "Rabbit R1, 28 Nov 19:40";
        let mut turn = Turn::new(
            ADDRESS,
            profile,
            "secret-key".to_string(),
            None,
            vec![message("hello", None)],
            title.to_string(),
        );
        let request = turn_request(turn.next_step());
        assert_eq!(
            request,
            format!(
                "POST /p/laptop/api/sessions HTTP/1.1\r\nHost: 10.2.0.5:8642\r\n{user_agent}Accept: application/json\r\nContent-Type: application/json\r\nAuthorization: Bearer secret-key\r\nContent-Length: {}\r\n\r\n{{\"title\":\"{title}\"}}",
                12 + title.len()
            ),
            "a session is made under the profile, with the key and the title"
        );
        turn.take_status(CREATED, br#"{"object":"hermes.session","session":{"id":"sess_1"}}"#);
        assert_eq!(
            turn.next_step(),
            TurnStep::KeepSession(Kept { id: "sess_1".to_string(), title: Some(title.to_string()) })
        );
    }

    #[test]
    fn turn_without_session() {
        let mut turn = turn(None, "hello");
        assert!(matches!(turn.next_step(), TurnStep::CreateSession(_)), "a session is made first");
        turn.take_status(CREATED, br#"{"session":{"id":"sess_1"}}"#);
        assert_eq!(
            turn.next_step(),
            TurnStep::KeepSession(Kept { id: "sess_1".to_string(), title: Some("Rabbit R1".to_string()) })
        );
        turn.take_kept(Ok(()));
        let request = turn_request(turn.next_step());
        assert!(request.starts_with("POST /p/post-assistant/api/sessions/sess_1/chat/stream HTTP/1.1\r\n"));
        assert!(request.contains("Accept: text/event-stream\r\n"));
        assert!(request.contains("Content-Type: application/json\r\n"));
        assert!(request.contains("Authorization: Bearer secret-key\r\n"));
        assert!(request.contains("{\"message\":\"hello\"}"));
        turn.take_status(OK, b"");
        assert_eq!(turn.next_step(), TurnStep::Listen);
        turn.take_end(Ending::Done);
        assert_eq!(turn.next_step(), TurnStep::Done(TurnResult::Completed));
    }

    #[test]
    fn turn_without_photo_joins_messages() {
        let mut turn = turn_of(Some("sess_1"), vec![message("one", None), message("two", None)]);
        let request = turn_request(turn.next_step());
        assert!(request.ends_with("{\"message\":\"one\\n\\ntwo\"}"), "{request}");
    }

    #[test]
    fn turn_with_photo() {
        let mut turn = turn_of(Some("sess_1"), vec![message("Was ist das?", Some(b"foo"))]);
        let request = turn_request(turn.next_step());
        assert!(
            request.ends_with(
                "{\"message\":[{\"type\":\"input_text\",\"text\":\"Was ist das? [With this message, a photo the user took with the device's camera.]\"},{\"type\":\"input_image\",\"image_url\":\"data:image/jpeg;base64,Zm9v\",\"detail\":\"high\"}]}"
            ),
            "{request}"
        );
    }

    #[test]
    fn turn_with_one_of_two_photos() {
        let mut turn = turn_of(Some("sess_1"), vec![message("first", None), message("second", Some(b"f"))]);
        let request = turn_request(turn.next_step());
        assert!(
            request.ends_with(
                "{\"message\":[{\"type\":\"input_text\",\"text\":\"first\"},{\"type\":\"input_text\",\"text\":\"second [With this message, a photo the user took with the device's camera.]\"},{\"type\":\"input_image\",\"image_url\":\"data:image/jpeg;base64,Zg==\",\"detail\":\"high\"}]}"
            ),
            "{request}"
        );
    }

    #[test]
    fn photo_text_says_it_came_with_the_message() {
        let mut turn = turn_of(Some("sess_1"), vec![message("Was ist das?", Some(b"f"))]);
        let request = turn_request(turn.next_step());
        assert!(
            request.contains("Was ist das? [With this message, a photo the user took with the device's camera.]"),
            "{request}"
        );
    }

    #[test]
    fn turn_with_kept_session() {
        let mut turn = turn(Some("sess_1"), "hi");
        let request = turn_request(turn.next_step());
        assert!(request.contains("/api/sessions/sess_1/chat/stream"), "the kept session is sent to at once");
        turn.take_status(OK, b"");
        assert_eq!(turn.next_step(), TurnStep::Listen);
    }

    #[test]
    fn turn_session_gone_then_new() {
        let mut turn = turn(Some("old"), "hi");
        assert!(matches!(turn.next_step(), TurnStep::SendTurn(_)));
        turn.take_status(NOT_FOUND, b"");
        assert!(matches!(turn.next_step(), TurnStep::CreateSession(_)), "a gone session is made anew once");
        turn.take_status(CREATED, br#"{"session":{"id":"new"}}"#);
        assert_eq!(
            turn.next_step(),
            TurnStep::KeepSession(Kept { id: "new".to_string(), title: Some("Rabbit R1".to_string()) })
        );
        turn.take_kept(Ok(()));
        let request = turn_request(turn.next_step());
        assert!(request.contains("/api/sessions/new/chat/stream"), "the turn is sent again to the new session");
        turn.take_status(OK, b"");
        assert_eq!(turn.next_step(), TurnStep::Listen);
    }

    #[test]
    fn turn_session_gone_twice() {
        let mut turn = turn(Some("old"), "hi");
        turn.next_step();
        turn.take_status(NOT_FOUND, b"");
        turn.next_step();
        turn.take_status(CREATED, br#"{"session":{"id":"new"}}"#);
        turn.next_step();
        turn.take_kept(Ok(()));
        turn.next_step();
        turn.take_status(NOT_FOUND, b"");
        assert_eq!(turn.next_step(), TurnStep::Done(TurnResult::NotFound), "a second 404 fails");
    }

    #[test]
    fn turn_forks_a_refused_session() {
        let mut turn = turn(Some("other"), "hi");
        assert!(matches!(turn.next_step(), TurnStep::SendTurn(_)));
        turn.take_status(OK, b"");
        assert_eq!(turn.next_step(), TurnStep::Listen);
        turn.take_end(Ending::Failed(PERMISSION_DENIED.to_string()));
        let request = turn_request(turn.next_step());
        assert!(
            request.starts_with("POST /p/post-assistant/api/sessions/other/fork HTTP/1.1\r\n"),
            "the refused session is forked once"
        );
        turn.take_status(CREATED, br#"{"object":"hermes.session","session":{"id":"fork_1","title":"Other fork"}}"#);
        assert_eq!(
            turn.take_fork_line().as_deref(),
            Some("hermes: other is another surface's, forked into fork_1"),
            "the fork is told in the log"
        );
        assert_eq!(
            turn.next_step(),
            TurnStep::KeepSession(Kept { id: "fork_1".to_string(), title: Some("Other fork".to_string()) }),
            "the fork is kept as the current session"
        );
        turn.take_kept(Ok(()));
        let request = turn_request(turn.next_step());
        assert!(
            request.starts_with("POST /p/post-assistant/api/sessions/fork_1/chat/stream HTTP/1.1\r\n"),
            "the same turn goes to the fork"
        );
        assert!(request.ends_with("{\"message\":\"hi\"}"), "the message is sent once, not lost");
        turn.take_status(OK, b"");
        assert_eq!(turn.next_step(), TurnStep::Listen);
        turn.take_end(Ending::Done);
        assert_eq!(turn.next_step(), TurnStep::Done(TurnResult::Completed));
    }

    #[test]
    fn turn_refused_in_the_fork_is_not_yours() {
        let mut turn = turn(Some("other"), "hi");
        turn.next_step();
        turn.take_status(OK, b"");
        turn.next_step();
        turn.take_end(Ending::Failed(PERMISSION_DENIED.to_string()));
        turn.next_step();
        turn.take_status(CREATED, br#"{"session":{"id":"fork_1","title":"Other fork"}}"#);
        turn.next_step();
        turn.take_kept(Ok(()));
        turn.next_step();
        turn.take_status(OK, b"");
        turn.next_step();
        turn.take_end(Ending::Failed(PERMISSION_DENIED.to_string()));
        assert_eq!(turn.next_step(), TurnStep::Done(TurnResult::NotYours), "a second refusal is the end");
    }

    #[test]
    fn turn_refused_after_a_reply_is_not_yours() {
        let mut turn = turn(Some("other"), "hi");
        turn.next_step();
        turn.take_status(OK, b"");
        turn.next_step();
        turn.note_reply();
        turn.take_end(Ending::Failed(PERMISSION_DENIED.to_string()));
        assert_eq!(
            turn.next_step(),
            TurnStep::Done(TurnResult::NotYours),
            "a refusal after a reply began is no reason to fork"
        );
    }

    #[test]
    fn turn_fork_failure_ends_the_turn() {
        let mut turn = turn(Some("other"), "hi");
        turn.next_step();
        turn.take_status(OK, b"");
        turn.next_step();
        turn.take_end(Ending::Failed(PERMISSION_DENIED.to_string()));
        turn.next_step();
        turn.take_status(NOT_FOUND, b"");
        assert_eq!(
            turn.take_fork_line().as_deref(),
            Some("hermes: forking other failed: NO SUCH SESSION"),
            "the fork's failure is told in the log"
        );
        assert_eq!(turn.next_step(), TurnStep::Done(TurnResult::Failed(String::from(NO_SUCH_SESSION_WORDS))));
    }

    #[test]
    fn turn_key_refused() {
        let mut create = turn(None, "hi");
        create.next_step();
        create.take_status(UNAUTHORIZED, b"");
        assert_eq!(create.next_step(), TurnStep::Done(TurnResult::KeyRefused));
        let mut send = turn(Some("sess"), "hi");
        send.next_step();
        send.take_status(UNAUTHORIZED, b"");
        assert_eq!(send.next_step(), TurnStep::Done(TurnResult::KeyRefused));
    }

    #[test]
    fn turn_other_status() {
        let mut create = turn(None, "hi");
        create.next_step();
        create.take_status(500, b"");
        assert_eq!(create.next_step(), TurnStep::Done(TurnResult::Status(500)));
        let mut send = turn(Some("sess"), "hi");
        send.next_step();
        send.take_status(503, b"");
        assert_eq!(send.next_step(), TurnStep::Done(TurnResult::Status(503)));
    }

    #[test]
    fn turn_failures() {
        let mut named = turn(None, "hi");
        named.next_step();
        named.take_status(CREATED, b"{}");
        assert_eq!(named.next_step(), TurnStep::Done(TurnResult::Failed("the service named no session".to_string())));
        let mut not_kept = turn(None, "hi");
        not_kept.next_step();
        not_kept.take_status(CREATED, br#"{"session":{"id":"sess"}}"#);
        not_kept.next_step();
        not_kept.take_kept(Err("the partition is full".to_string()));
        assert_eq!(not_kept.next_step(), TurnStep::Done(TurnResult::NotKept("the partition is full".to_string())));
        let mut unreached = turn(None, "hi");
        unreached.next_step();
        unreached.take_error("connection refused".to_string());
        assert_eq!(unreached.next_step(), TurnStep::Done(TurnResult::Unreached("connection refused".into())));
    }

    fn stream_events(bytes: &[u8]) -> Vec<StreamEvent> {
        let mut stream = Stream::default();
        let mut events = Vec::new();
        stream.take(bytes, Duration::ZERO, |event| events.push(event));
        events
    }

    const TURN_STREAM: &[u8] = b"event: run.started\ndata: {\"type\":\"run.started\"}\n\n: keepalive\n\nevent: assistant.delta\ndata: {\"delta\":\"Hel\"}\n\nevent: assistant.delta\ndata: {\"delta\":\"lo\"}\n\nevent: tool.started\ndata: {}\n\nevent: tool.progress\ndata: {}\n\nevent: tool.completed\ndata: {}\n\nevent: assistant.commentary\ndata: {}\n\nevent: approval.request\ndata: {\"id\":\"a1\"}\n\nevent: assistant.completed\ndata: {\"content\":\"Hello\"}\n\nevent: run.completed\ndata: {}\n\nevent: done\ndata: {}\n\n";

    #[test]
    fn stream_reads_the_turn() {
        let expected = [
            StreamEvent::Reply(Event::Text("Hel".into())),
            StreamEvent::Reply(Event::Text("lo".into())),
            StreamEvent::Reply(Event::Searching),
            StreamEvent::Reply(Event::Searching),
            StreamEvent::End(Ending::Failed(APPROVAL_WORDS.to_string())),
            StreamEvent::End(Ending::Done),
        ];
        assert_eq!(stream_events(TURN_STREAM), expected, "comments and events that say nothing give nothing");
        for cut in 1..TURN_STREAM.len() {
            let mut stream = Stream::default();
            let mut events = Vec::new();
            stream.take(&TURN_STREAM[..cut], Duration::ZERO, |event| events.push(event));
            stream.take(&TURN_STREAM[cut..], Duration::ZERO, |event| events.push(event));
            assert_eq!(events, expected, "cut at {cut}");
        }
    }

    #[test]
    fn stream_timing_line() {
        let mut stream = Stream::default();
        stream.take(b"event: tool.started\ndata: {}\n\n", Duration::from_millis(3), |_| {});
        stream.take(b"event: assistant.delta\ndata: {\"delta\":\"Hi\"}\n\n", Duration::from_millis(7), |_| {});
        stream.take(b"event: assistant.delta\ndata: {\"delta\":\"!\"}\n\n", Duration::from_millis(9), |_| {});
        stream.take(b"event: run.completed\ndata: {}\n\n", Duration::from_millis(12), |_| {});
        assert_eq!(
            stream.to_log_line(&TurnResult::Completed),
            "hermes: the turn's first reply in 7 ms, its end in 12 ms, 1 tool.started, the turn was answered",
            "the first reply is the first delta, the end its end, and only a tool started counts"
        );
        assert_eq!(
            Stream::default().to_log_line(&TurnResult::KeyRefused),
            "hermes: the turn's first reply never came, its end never came, 0 tool.started, the key is refused",
            "a turn that read no stream tells so"
        );
    }

    #[test]
    fn stream_failures() {
        assert_eq!(
            stream_events(b"event: run.failed\ndata: {\"message\":\"the tool failed\"}\n\n"),
            [StreamEvent::End(Ending::Failed("the tool failed".to_string()))]
        );
        assert_eq!(
            stream_events(b"event: run.cancelled\ndata: {}\n\n"),
            [StreamEvent::End(Ending::Failed("the run was cancelled".to_string()))]
        );
        assert_eq!(
            stream_events(b"event: error\ndata: {\"message\":\"the model failed\"}\n\n"),
            [StreamEvent::End(Ending::Failed("the model failed".to_string()))]
        );
        assert_eq!(stream_events(b": keepalive\n\nevent: assistant.commentary\ndata: {}\n\n"), []);
    }

    #[test]
    fn which_turn() {
        use crate::domain::settings::Settings;
        let at_hermes = Settings { hermes_service: Some("10.2.0.5:8642".parse().unwrap()), ..Settings::default() };
        assert!(speaks_hermes(&at_hermes, true));
        assert!(!speaks_hermes(&at_hermes, false), "no key, no Hermes");
        assert!(!speaks_hermes(&Settings::default(), true), "no address, no Hermes");
    }
}
