//! The Hermes service behind the device's own tunnel: the key it is asked with, the two requests of a check and what they come to.

use crate::codec::http::{CLOSE, GET, Head, OK, Target, UNAUTHORIZED, USER_AGENT, write_request};
use crate::openai::key::to_bearer;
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
pub const NO_ADDRESS: &str = "no address is set";
const NO_TUNNEL: &str = "the tunnel is not up";
const NO_REQUEST: &str = "the request could not be made";
pub const NO_ANSWER: &str = "the service did not answer";
pub const GIVEN_LINE: &str = "hermes key (given)";
const HEALTH: &str = "/health";
const SESSIONS: &str = "/api/sessions?limit=1";
const JSON: &str = "application/json";

/// The kept key's text: trimmed, as a line of its own.
pub fn to_file_text(key: &str) -> String {
    format!("{}\n", key.trim())
}

/// The trimmed key of a file's or a console line's text; none for an empty one or one with a control character.
pub fn parse_key(text: &str) -> Option<&str> {
    let key = text.trim();
    (!key.is_empty() && !key.chars().any(char::is_control)).then_some(key)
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

/// What the bytes of an answer read so far say of its head.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HeadStatus {
    Incomplete,
    Status(u16),
    Malformed,
}

/// The status of the head in an answer's bytes so far, none until its end has come.
pub fn head_status(answer: &[u8]) -> HeadStatus {
    let mut input = answer.to_vec();
    match Head::take(&mut input) {
        Ok(Some(head)) => HeadStatus::Status(head.status),
        Ok(None) => HeadStatus::Incomplete,
        Err(_) => HeadStatus::Malformed,
    }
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

/// The course of one check, made from the address, the key kept or none, and whether the tunnel carries.
pub struct Machine {
    address: SocketAddrV4,
    key: Option<String>,
    carries: bool,
    phase: Phase,
    service: Duration,
}

impl Machine {
    /// A check of the address, with the key kept or none, by a tunnel that carries a request or does not.
    pub fn new(address: SocketAddrV4, key: Option<String>, carries: bool) -> Machine {
        Machine { address, key, carries, phase: Phase::Health, service: Duration::ZERO }
    }

    /// What the check does next: the request to send, or what it came to.
    pub fn next_step(&mut self) -> Step {
        if !self.carries {
            return Step::Done(Outcome::NoTunnel);
        }
        match core::mem::replace(&mut self.phase, Phase::Done(Outcome::NoTunnel)) {
            Phase::Health => match to_request(self.address, HEALTH, None) {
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
                let request = self.key.as_deref().and_then(|key| to_request(self.address, SESSIONS, Some(key)));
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
    // The address the tunnel routes, and whether the tunnel carries a request.
    Check { address: SocketAddrV4, carries: bool },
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
        let mut machine = Machine::new(ADDRESS, Some("secret-key".into()), true);
        let health = sent(machine.next_step());
        assert_eq!(
            health,
            format!(
                "GET /health HTTP/1.1\r\nHost: 10.2.0.5:8642\r\n{user_agent}Accept: application/json\r\nConnection: close\r\n\r\n"
            ),
            "the health check goes without a key"
        );
        machine.take_answer(OK, Duration::from_millis(45));
        let key = sent(machine.next_step());
        assert_eq!(
            key,
            format!(
                "GET /api/sessions?limit=1 HTTP/1.1\r\nHost: 10.2.0.5:8642\r\n{user_agent}Accept: application/json\r\nConnection: close\r\nAuthorization: Bearer secret-key\r\n\r\n"
            ),
            "the sessions go with the key as its bearer, and never in the log"
        );
    }

    #[test]
    fn check_courses() {
        let (service, key) = (Duration::from_millis(45), Duration::from_millis(62));
        assert_eq!(
            done(Machine::new(ADDRESS, Some("secret-key".into()), false).next_step()),
            Outcome::NoTunnel,
            "a tunnel that does not carry sends nothing"
        );
        let mut offline = Machine::new(ADDRESS, Some("secret-key".into()), true);
        assert!(matches!(offline.next_step(), Step::Send(_)));
        offline.take_refusal("the network is not there".into());
        assert_eq!(
            done(offline.next_step()),
            Outcome::Offline("the network is not there".into()),
            "a refused hold ends the check"
        );
        let mut unreached = Machine::new(ADDRESS, Some("secret-key".into()), true);
        assert!(matches!(unreached.next_step(), Step::Send(_)));
        unreached.take_error("connection refused".into());
        assert_eq!(done(unreached.next_step()), Outcome::Unreached("connection refused".into()));
        let mut unanswered = Machine::new(ADDRESS, Some("secret-key".into()), true);
        assert!(matches!(unanswered.next_step(), Step::Send(_)));
        unanswered.take_answer(500, service);
        assert_eq!(done(unanswered.next_step()), Outcome::Unanswered(Some(500)));
        let mut none = Machine::new(ADDRESS, None, true);
        assert!(matches!(none.next_step(), Step::Send(_)));
        none.take_answer(OK, service);
        assert_eq!(done(none.next_step()), Outcome::Checked(Check::Service { took: service }));
        let mut accepted = Machine::new(ADDRESS, Some("secret-key".into()), true);
        assert!(matches!(accepted.next_step(), Step::Send(_)));
        accepted.take_answer(OK, service);
        assert!(matches!(accepted.next_step(), Step::Send(_)));
        accepted.take_answer(OK, key);
        assert_eq!(
            done(accepted.next_step()),
            Outcome::Checked(Check::Accepted { service, key }),
            "the key's request follows a good health answer"
        );
        let mut refused = Machine::new(ADDRESS, Some("secret-key".into()), true);
        assert!(matches!(refused.next_step(), Step::Send(_)));
        refused.take_answer(OK, service);
        assert!(matches!(refused.next_step(), Step::Send(_)));
        refused.take_answer(UNAUTHORIZED, key);
        assert_eq!(done(refused.next_step()), Outcome::Checked(Check::Refused { service, key }));
        let mut unknown = Machine::new(ADDRESS, Some("secret-key".into()), true);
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
        assert_eq!(
            [
                head_status(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"),
                head_status(b"HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 401 Unauthorized\r\n\r\n"),
                head_status(b"HTTP/1.1 500 Server Error\r\n\r\n"),
                head_status(b"HTTP/1.1 200 OK\r\nContent-Le"),
                head_status(b"HTTP/1.1 abc\r\n\r\n"),
            ],
            [
                HeadStatus::Status(200),
                HeadStatus::Status(401),
                HeadStatus::Status(500),
                HeadStatus::Incomplete,
                HeadStatus::Malformed,
            ],
            "the first final head's status, and where more has to come or none reads"
        );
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

        let check = Order::Check { address: ADDRESS, carries: true };
        state.order(check);
        assert!(matches!(state.next_order(), Some(Order::Check { .. })));
        state.set_has_key(Some(true));
        assert_eq!(state.take_report().has_key, Some(true), "a key kept is told before any order");
    }
}
