//! The Hermes service behind the device's own tunnel: the key it is asked with, the two requests of a check and what they come to, and a conversation's turn.

use crate::base::json::{escape, text_at, unescape};
use crate::codec::http::{CLOSE, GET, NOT_FOUND, OK, POST, Target, UNAUTHORIZED, USER_AGENT, write_request};
use crate::domain::settings::Settings;
use crate::openai::chat::answer::Event;
use crate::openai::key::to_bearer;
use crate::openai::sse::EventStream;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::SocketAddrV4;
use core::time::Duration;

/// The key's directory under the data partition's private directory.
pub const DIRECTORY: &str = ".r1metal/hermes";
pub const FILE: &str = "key";
/// The file the conversation's session is kept in.
pub const SESSION_FILE: &str = "session";
pub const NO_ADDRESS: &str = "no address is set";
const NO_TUNNEL: &str = "the tunnel is not up";
const NO_REQUEST: &str = "the request could not be made";
pub const NO_ANSWER: &str = "the service did not answer";
pub const GIVEN_LINE: &str = "hermes key (given)";
const DEFAULT_PROFILE: &str = "post-assistant";
const PROFILE_MOST: usize = 64;
const SESSION_MOST: usize = 128;
const HEALTH: &str = "/health";
const SESSIONS: &str = "/api/sessions?limit=1";
const SESSION: &str = "/api/sessions";
const CHAT: &str = "/chat/stream";
const JSON: &str = "application/json";
const STREAM: &str = "text/event-stream";
const SESSION_BODY: &[u8] = br#"{"title":"Rabbit R1"}"#;
const CREATED: u16 = 201;
const APPROVAL_WORDS: &str = "Hermes asks for an approval the R1 cannot give";
const NOT_FOLLOWED: &str = "the course was not followed";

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
fn to_profile_path(profile: Profile, suffix: &str) -> String {
    format!("/p/{}{suffix}", profile.as_str())
}

// True where the conversation's turn goes to Hermes, which needs an address and a kept key.
pub fn speaks_hermes(settings: &Settings, has_key: bool) -> bool {
    settings.hermes_service.is_some() && has_key
}

/// The log line of a photo the Hermes turn left out.
pub fn to_photo_left_out_line() -> String {
    "hermes: the photo that came with the message was not sent; photos go with a message in phase 4".to_string()
}

/// The kept key's text: trimmed, as a line of its own.
pub fn to_file_text(key: &str) -> String {
    format!("{}\n", key.trim())
}

/// The trimmed key of a file's or a console line's text; none for an empty one or one with a control character.
pub fn parse_key(text: &str) -> Option<&str> {
    let key = text.trim();
    (!key.is_empty() && !key.chars().any(char::is_control)).then_some(key)
}

// True for an id the path of a session's turn can hold.
fn is_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= SESSION_MOST
        && id.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'/' | b'?' | b'#'))
}

/// The kept session's text: its profile on one line, its id on the next.
pub fn to_session_text(profile: Profile, id: &str) -> String {
    format!("{}\n{}\n", profile.as_str(), id.trim())
}

/// The id kept under `profile`; none where the text keeps one under another profile or none that reads.
pub fn parse_session(text: &str, profile: Profile) -> Option<String> {
    let mut lines = text.lines();
    let stored = lines.next()?.trim();
    let id = lines.next()?.trim();
    (stored == profile.as_str() && is_session_id(id)).then(|| id.to_string())
}

// Target::parse takes only TLS, and the tunnel is the one way plain HTTP goes.
fn to_target(address: SocketAddrV4, path: &str) -> Target {
    Target { host: address.ip().to_string(), port: address.port(), path: path.to_string() }
}

fn to_request(address: SocketAddrV4, path: &str, key: Option<&str>) -> Option<Vec<u8>> {
    let target = to_target(address, path);
    let bearer = key.map(to_bearer);
    let mut headers = vec![("User-Agent", USER_AGENT), ("Accept", JSON), ("Connection", CLOSE)];
    headers.extend(bearer.as_deref().map(|bearer| ("Authorization", bearer)));
    write_request(GET, &target, &headers, &[])
}

fn to_post(address: SocketAddrV4, path: &str, key: &str, accept: &str, body: &[u8]) -> Option<Vec<u8>> {
    let target = to_target(address, path);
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
    KeepSession(String),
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
}

impl Stream {
    /// Hands on what each event `bytes` complete says of the reply, and holds an event that has not ended.
    pub fn take(&mut self, bytes: &[u8], mut on_event: impl FnMut(StreamEvent)) {
        self.events.take_named(bytes, |name, data| {
            if let Some(event) = to_stream_event(name, data) {
                on_event(event);
            }
        });
    }
}

enum TurnPhase {
    Start,
    Creating,
    Keep(String),
    Keeping,
    Send,
    Sending,
    Listen,
    Done(TurnResult),
}

/// The course of one turn, made from the address, the profile, the key, the session kept or none, and the message's text.
pub struct Turn {
    address: SocketAddrV4,
    profile: Profile,
    key: String,
    session: Option<String>,
    message: String,
    phase: TurnPhase,
    retried: bool,
}

impl Turn {
    /// A turn of the message through the session kept or none.
    pub fn new(address: SocketAddrV4, profile: Profile, key: String, session: Option<String>, message: String) -> Turn {
        Turn { address, profile, key, session, message, phase: TurnPhase::Start, retried: false }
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
                TurnPhase::Keep(id) => {
                    self.phase = TurnPhase::Keeping;
                    return TurnStep::KeepSession(id);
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
                waiting @ (TurnPhase::Creating | TurnPhase::Keeping | TurnPhase::Sending) => {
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
                    CREATED => match session_id(body) {
                        Some(id) => {
                            self.session = Some(id.clone());
                            TurnPhase::Keep(id)
                        }
                        None => TurnPhase::Done(TurnResult::Failed("the service named no session".to_string())),
                    },
                    UNAUTHORIZED => TurnPhase::Done(TurnResult::KeyRefused),
                    other => TurnPhase::Done(TurnResult::Status(other)),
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
        self.phase = TurnPhase::Done(match ending {
            Ending::Done => TurnResult::Completed,
            Ending::Failed(words) => TurnResult::Failed(words),
        });
    }

    /// Takes the words of the error that ended the request just sent.
    pub fn take_error(&mut self, words: String) {
        self.phase = TurnPhase::Done(TurnResult::Unreached(words));
    }

    fn create_request(&self) -> Option<Vec<u8>> {
        to_post(self.address, &to_profile_path(self.profile, SESSION), &self.key, JSON, SESSION_BODY)
    }

    fn send_request(&self) -> Option<Vec<u8>> {
        let id = self.session.as_deref()?;
        let path = to_profile_path(self.profile, &format!("{SESSION}/{id}{CHAT}"));
        let body = format!("{{\"message\":\"{}\"}}", escape(&self.message));
        to_post(self.address, &path, &self.key, STREAM, body.as_bytes())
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

/// The part's report.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    /// Whether a key is kept, once that is known anew.
    pub has_key: Option<bool>,
    /// What keeping or forgetting a key came to, with the reason it failed.
    pub store: Option<Result<(), String>>,
    /// The console's answer to a check.
    pub check: Option<Result<String, String>>,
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

    fn merge(self, newer: Report) -> Report {
        Report {
            has_key: newer.has_key.or(self.has_key),
            store: newer.store.or(self.store),
            check: newer.check.or(self.check),
        }
    }
}

/// An order to the part's thread, done in order.
pub enum Order {
    Keep(String),
    Forget,
    // The address the tunnel routes, the profile, and whether the tunnel carries a request.
    Check { address: SocketAddrV4, profile: Profile, carries: bool },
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

/// The log line of a key the console handed over.
pub fn to_kept_line() -> String {
    format!("hermes: a key the console handed over is kept in {DIRECTORY}/{FILE}")
}

/// The log line of a key forgotten.
pub fn to_forgotten_line() -> String {
    "hermes: the key is kept no more".to_string()
}

/// The log line of a key that could not be kept.
pub fn to_keep_failed_line(reason: &str) -> String {
    format!("hermes: keeping a key the console handed over: {reason}")
}

/// The log line of a key that could not be forgotten.
pub fn to_forget_failed_line(reason: &str) -> String {
    format!("hermes: taking the key away: {reason}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESS: SocketAddrV4 = SocketAddrV4::new(core::net::Ipv4Addr::new(10, 2, 0, 5), 8642);
    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn key_text() {
        assert_eq!(parse_key("  secret-key\n"), Some("secret-key"));
        assert_eq!(parse_key(""), None, "an empty line is no key");
        assert_eq!(parse_key(" \n "), None);
        assert_eq!(parse_key("key\r\x00"), None, "nor does a control character belong in one");
        assert_eq!(to_file_text(" secret-key "), "secret-key\n");
        assert_eq!(parse_key(&to_file_text("secret-key")), Some("secret-key"));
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
        assert_eq!(NO_ADDRESS, "no address is set");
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
    fn merged_reports() {
        let earlier = Report { has_key: Some(true), store: Some(Ok(())), check: Some(Err("key refused".into())) };
        let later = Report { has_key: None, store: None, check: Some(Ok("ok".into())) };
        assert_eq!(
            earlier.merge(later),
            Report { has_key: Some(true), store: Some(Ok(())), check: Some(Ok("ok".into())) },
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
        let text = to_session_text(profile, "sess_1");
        assert_eq!(text, "post-assistant\nsess_1\n");
        assert_eq!(parse_session(&text, profile), Some("sess_1".to_string()));
        assert_eq!(
            parse_session(&text, Profile::parse("laptop").unwrap()),
            None,
            "a session kept under another profile is not this one's"
        );
        assert_eq!(parse_session("post-assistant\n", profile), None);
        assert_eq!(parse_session("post-assistant\na/b\n", profile), None, "an id the path cannot hold");
    }

    fn turn_request(step: TurnStep) -> String {
        match step {
            TurnStep::CreateSession(request) | TurnStep::SendTurn(request) => String::from_utf8(request).unwrap(),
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
        let mut turn = Turn::new(ADDRESS, profile, "secret-key".to_string(), Some("sess_1".to_string()), "hi".into());
        assert!(
            turn_request(turn.next_step()).starts_with("POST /p/laptop/api/sessions/sess_1/chat/stream HTTP/1.1\r\n")
        );
    }

    #[test]
    fn session_request() {
        let user_agent = format!("User-Agent: {USER_AGENT}\r\n");
        let profile = Profile::parse("laptop").unwrap();
        let mut turn = Turn::new(ADDRESS, profile, "secret-key".to_string(), None, "hello".to_string());
        let request = turn_request(turn.next_step());
        assert_eq!(
            request,
            format!(
                "POST /p/laptop/api/sessions HTTP/1.1\r\nHost: 10.2.0.5:8642\r\n{user_agent}Accept: application/json\r\nContent-Type: application/json\r\nAuthorization: Bearer secret-key\r\nContent-Length: {}\r\n\r\n{}",
                SESSION_BODY.len(),
                String::from_utf8_lossy(SESSION_BODY)
            ),
            "a session is made under the profile, with the key and the title"
        );
        turn.take_status(CREATED, br#"{"object":"hermes.session","session":{"id":"sess_1"}}"#);
        assert_eq!(turn.next_step(), TurnStep::KeepSession("sess_1".to_string()));
    }

    #[test]
    fn turn_without_session() {
        let mut turn = Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), None, "hello".to_string());
        assert!(matches!(turn.next_step(), TurnStep::CreateSession(_)), "a session is made first");
        turn.take_status(CREATED, br#"{"session":{"id":"sess_1"}}"#);
        assert_eq!(turn.next_step(), TurnStep::KeepSession("sess_1".to_string()));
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
    fn turn_with_kept_session() {
        let mut turn =
            Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), Some("sess_1".to_string()), "hi".into());
        let request = turn_request(turn.next_step());
        assert!(request.contains("/api/sessions/sess_1/chat/stream"), "the kept session is sent to at once");
        turn.take_status(OK, b"");
        assert_eq!(turn.next_step(), TurnStep::Listen);
    }

    #[test]
    fn turn_session_gone_then_new() {
        let mut turn =
            Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), Some("old".to_string()), "hi".into());
        assert!(matches!(turn.next_step(), TurnStep::SendTurn(_)));
        turn.take_status(NOT_FOUND, b"");
        assert!(matches!(turn.next_step(), TurnStep::CreateSession(_)), "a gone session is made anew once");
        turn.take_status(CREATED, br#"{"session":{"id":"new"}}"#);
        assert_eq!(turn.next_step(), TurnStep::KeepSession("new".to_string()));
        turn.take_kept(Ok(()));
        let request = turn_request(turn.next_step());
        assert!(request.contains("/api/sessions/new/chat/stream"), "the turn is sent again to the new session");
        turn.take_status(OK, b"");
        assert_eq!(turn.next_step(), TurnStep::Listen);
    }

    #[test]
    fn turn_session_gone_twice() {
        let mut turn =
            Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), Some("old".to_string()), "hi".into());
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
    fn turn_key_refused() {
        let mut create = Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), None, "hi".into());
        create.next_step();
        create.take_status(UNAUTHORIZED, b"");
        assert_eq!(create.next_step(), TurnStep::Done(TurnResult::KeyRefused));
        let mut send =
            Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), Some("sess".into()), "hi".into());
        send.next_step();
        send.take_status(UNAUTHORIZED, b"");
        assert_eq!(send.next_step(), TurnStep::Done(TurnResult::KeyRefused));
    }

    #[test]
    fn turn_other_status() {
        let mut create = Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), None, "hi".into());
        create.next_step();
        create.take_status(500, b"");
        assert_eq!(create.next_step(), TurnStep::Done(TurnResult::Status(500)));
        let mut send =
            Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), Some("sess".into()), "hi".into());
        send.next_step();
        send.take_status(503, b"");
        assert_eq!(send.next_step(), TurnStep::Done(TurnResult::Status(503)));
    }

    #[test]
    fn turn_failures() {
        let mut named = Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), None, "hi".into());
        named.next_step();
        named.take_status(CREATED, b"{}");
        assert_eq!(named.next_step(), TurnStep::Done(TurnResult::Failed("the service named no session".to_string())));
        let mut not_kept = Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), None, "hi".into());
        not_kept.next_step();
        not_kept.take_status(CREATED, br#"{"session":{"id":"sess"}}"#);
        not_kept.next_step();
        not_kept.take_kept(Err("the partition is full".to_string()));
        assert_eq!(not_kept.next_step(), TurnStep::Done(TurnResult::NotKept("the partition is full".to_string())));
        let mut unreached = Turn::new(ADDRESS, Profile::default(), "secret-key".to_string(), None, "hi".into());
        unreached.next_step();
        unreached.take_error("connection refused".to_string());
        assert_eq!(unreached.next_step(), TurnStep::Done(TurnResult::Unreached("connection refused".into())));
    }

    fn stream_events(bytes: &[u8]) -> Vec<StreamEvent> {
        let mut stream = Stream::default();
        let mut events = Vec::new();
        stream.take(bytes, |event| events.push(event));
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
            stream.take(&TURN_STREAM[..cut], |event| events.push(event));
            stream.take(&TURN_STREAM[cut..], |event| events.push(event));
            assert_eq!(events, expected, "cut at {cut}");
        }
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
        assert!(to_photo_left_out_line().starts_with("hermes: "));
    }
}
