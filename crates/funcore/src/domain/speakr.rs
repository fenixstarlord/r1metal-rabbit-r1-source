//! The Speakr service behind the device's own tunnel: the token it is asked with, a note's upload, its status and a check.

use crate::base::code::hex;
use crate::base::json::{number_at, text_at, unescape, value_at};
use crate::base::lines::last_value;
use crate::base::time::Moment;
use crate::base::time::stamp::parse_stamp;
use crate::codec::http::{
    CLOSE, FORBIDDEN, GET, NOT_FOUND, OK, POST, UNAUTHORIZED, USER_AGENT, write_request, write_request_head,
};
use crate::domain::paper::names::sound_file;
use crate::domain::service::{self, NO_ANSWER, NO_REQUEST, NO_TUNNEL};
use crate::domain::tunnel::{Name, Standing};
use crate::openai::fault::Fault;
use crate::openai::key::to_bearer;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};
use core::time::Duration;

/// No upload of a note is kept.
pub const NO_UPLOAD: &str = "no upload is kept";
const UPLOAD: &str = "/api/v1/recordings/upload";
const RECORDING: &str = "/api/v1/recordings";
const STATUS: &str = "/status";
const SUMMARY: &str = "/summary";
const USERS_ME: &str = "/api/v1/users/me";
const JSON: &str = "application/json";
const AUDIO: &str = "audio/mp4";
const ACCEPTED: u16 = 202;
const QUOTA_EXCEEDED: u16 = 507;
const NOT_FOLLOWED: &str = "the course was not followed";

/// A note's boundary of random bytes, in the multipart body.
pub const BOUNDARY_BYTES: usize = 16;

/// How long a request waits for the Speakr tunnel to carry it.
pub const CARRY_WAIT: Duration = Duration::from_secs(20);

// How long the Speakr tunnel stays wanted after the last request that wanted it.
const LINGER: Duration = Duration::from_secs(5);

/// Why a note keeps no summary.
pub const NO_SUMMARY: &str = "the service has none";

// How often a note's status is asked again while its list shows.
const STATUS_EVERY: Duration = Duration::from_secs(30);

const COMPLETED: &str = "COMPLETED";
const FAILED: &str = "FAILED";

/// The Speakr service the scribe finds: its address and its token.
#[derive(Clone)]
pub struct Service {
    address: SocketAddrV4,
    token: String,
}

impl Service {
    /// The service of that address and token.
    pub fn new(address: SocketAddrV4, token: String) -> Service {
        Service { address, token }
    }

    /// The address the tunnel routes.
    pub const fn address(&self) -> SocketAddrV4 {
        self.address
    }

    // The token it is asked with.
    fn token(&self) -> &str {
        &self.token
    }
}

/// What an upload came to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UploadOutcome {
    // The id Speakr gave the recording, and the status it answered.
    Uploaded { id: u64, status: String },
    TokenRefused,
    ScopeMissing,
    // A recording Speakr refused, by its code and words.
    Refused { code: String, words: String },
    QuotaFull,
    Status(u16),
    NoTunnel,
    Unreached(String),
}

impl UploadOutcome {
    // The failure the scribe sees; none where the note was uploaded.
    pub(super) fn to_fault(&self) -> Option<Fault> {
        match self {
            UploadOutcome::Uploaded { .. } => None,
            UploadOutcome::NoTunnel => Some(Fault::NoTunnel),
            // A token to keep or replace stalls the scribe as a key does.
            UploadOutcome::TokenRefused => Some(Fault::SpeakrRefused),
            UploadOutcome::ScopeMissing => Some(Fault::SpeakrToken),
            UploadOutcome::QuotaFull => Some(Fault::SpeakrFull),
            UploadOutcome::Refused { code, words } => {
                let reason = if code.is_empty() { words.clone() } else { format!("{code}: {words}") };
                Some(Fault::Refused(reason))
            }
            UploadOutcome::Status(status) => Some(Fault::Temporary(format!("status {status}"))),
            UploadOutcome::Unreached(reason) => Some(Fault::Temporary(reason.clone())),
        }
    }

    // What the upload came to, for the log.
    fn to_words(&self) -> String {
        match self {
            UploadOutcome::Uploaded { id, status } => format!("uploaded as {id}, {status}"),
            UploadOutcome::TokenRefused => "the token is refused".to_string(),
            UploadOutcome::ScopeMissing => "the token lacks the upload scope".to_string(),
            UploadOutcome::Refused { code, words } => format!("refused: {code}: {words}"),
            UploadOutcome::QuotaFull => "the service's quota is full".to_string(),
            UploadOutcome::Status(status) => format!("the service did not answer: status {status}"),
            UploadOutcome::NoTunnel => NO_TUNNEL.to_string(),
            UploadOutcome::Unreached(reason) => reason.clone(),
        }
    }

    // The log line of what an upload came to.
    pub(super) fn to_log_line(&self) -> String {
        format!("{}: {}", service::tag(Name::Speakr), self.to_words())
    }
}

/// A step of an upload: bytes to send, the note's sound to send as it is read, the answer to read, or what it came to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UploadStep {
    Send(Vec<u8>),
    SendFile,
    Read,
    Done(UploadOutcome),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UploadPhase {
    Head,
    File,
    Tail,
    Reading,
}

/// The course of one upload, made from the service, the note's stem, the offset the settings hold, the boundary and the sound's length.
pub struct Upload {
    head: Vec<u8>,
    tail: Vec<u8>,
    phase: UploadPhase,
    outcome: Option<UploadOutcome>,
}

impl Upload {
    /// The upload of a note's sound through the service, none where the stem is no local time.
    pub fn new(
        service: &Service,
        stem: &str,
        offset: i16,
        boundary: [u8; BOUNDARY_BYTES],
        file_len: u64,
    ) -> Option<Upload> {
        let start = parse_stamp(stem)?;
        let boundary = hex(&boundary);
        let meeting = to_iso(start, offset);
        let idempotency = format!("r1-{stem}");
        let filename = sound_file(stem);
        let body_head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {AUDIO}\r\n\r\n"
        );
        let body_tail = format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"meeting_date\"\r\n\r\n{meeting}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"idempotency_key\"\r\n\r\n{idempotency}\r\n--{boundary}--\r\n"
        );
        let content_length = body_head.len() as u64 + file_len + body_tail.len() as u64;
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let target = service::to_target(service.address(), UPLOAD);
        let bearer = to_bearer(service.token());
        let headers = [
            ("User-Agent", USER_AGENT),
            ("Accept", JSON),
            ("Authorization", bearer.as_str()),
            ("Content-Type", content_type.as_str()),
            ("Connection", CLOSE),
        ];
        let mut head = write_request_head(POST, &target, &headers, content_length as usize)?;
        head.extend_from_slice(body_head.as_bytes());
        Some(Upload { head, tail: body_tail.into_bytes(), phase: UploadPhase::Head, outcome: None })
    }

    /// What the upload does next.
    pub fn next_step(&mut self) -> UploadStep {
        if let Some(outcome) = &self.outcome {
            return UploadStep::Done(outcome.clone());
        }
        match self.phase {
            UploadPhase::Head => {
                self.phase = UploadPhase::File;
                UploadStep::Send(core::mem::take(&mut self.head))
            }
            UploadPhase::File => {
                self.phase = UploadPhase::Tail;
                UploadStep::SendFile
            }
            UploadPhase::Tail => {
                self.phase = UploadPhase::Reading;
                UploadStep::Send(core::mem::take(&mut self.tail))
            }
            UploadPhase::Reading => UploadStep::Read,
        }
    }

    /// Takes the status and body of the answer to the upload.
    pub fn take_status(&mut self, status: u16, body: &[u8]) {
        if self.phase != UploadPhase::Reading {
            return;
        }
        let outcome = match status {
            OK | ACCEPTED => read_uploaded(body).unwrap_or_else(|| UploadOutcome::Unreached(NO_ANSWER.to_string())),
            UNAUTHORIZED => UploadOutcome::TokenRefused,
            FORBIDDEN => UploadOutcome::ScopeMissing,
            400 => {
                let (code, words) = read_refusal(body);
                UploadOutcome::Refused { code, words }
            }
            QUOTA_EXCEEDED => UploadOutcome::QuotaFull,
            other => UploadOutcome::Status(other),
        };
        self.outcome = Some(outcome);
    }

    /// Takes the words of the error that ended the request.
    pub fn take_error(&mut self, words: String) {
        self.outcome = Some(UploadOutcome::Unreached(words));
    }
}

fn read_uploaded(body: &[u8]) -> Option<UploadOutcome> {
    let text = core::str::from_utf8(body).ok()?;
    let id = number_at::<u64>(text, &["id"])?;
    let status = text_at(text, &["status"]).map(unescape)?;
    Some(UploadOutcome::Uploaded { id, status: status.trim().to_string() })
}

fn read_refusal(body: &[u8]) -> (String, String) {
    let text = core::str::from_utf8(body).unwrap_or_default();
    let code = text_at(text, &["code"])
        .or_else(|| text_at(text, &["detail", "code"]))
        .or_else(|| text_at(text, &["error", "code"]))
        .map(unescape)
        .unwrap_or_default();
    let words = text_at(text, &["message"])
        .or_else(|| text_at(text, &["detail", "message"]))
        .or_else(|| text_at(text, &["detail"]))
        .or_else(|| text_at(text, &["error", "message"]))
        .map(unescape)
        .unwrap_or_default();
    (code.trim().to_string(), words.trim().to_string())
}

// The note's start as ISO 8601, with the offset the settings hold.
fn to_iso(moment: Moment, offset: i16) -> String {
    let magnitude = offset.unsigned_abs();
    let sign = if offset < 0 { '-' } else { '+' };
    format!(
        "{}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        moment.to_iso_date(),
        moment.hour,
        moment.minute,
        moment.second,
        magnitude / 60,
        magnitude % 60
    )
}

/// The file of a note's kept upload, in the note's folder.
pub fn kept_file(stem: &str) -> String {
    crate::domain::paper::names::speakr_file(stem)
}

/// The file of a note's summary, in the note's folder.
pub fn summary_file(stem: &str) -> String {
    crate::domain::paper::names::summary_file(stem)
}

/// The note's summary file from Speakr's Markdown, in the format a summary is kept in.
pub fn to_summary_file(stem: &str, kept: &Kept, summary: &str) -> String {
    crate::domain::paper::sheet::to_speakr_summary_file(stem, kept.seconds.unwrap_or(0), summary)
}

/// The summary's first line, as the console answers it.
pub fn to_summary_answer(summary: &str) -> String {
    summary.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().trim().to_string()
}

/// What a note's kept upload holds: Speakr's id, the status the upload answered, the sound's length and whether Speakr had no summary.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Kept {
    pub id: u64,
    pub(super) status: String,
    pub(super) seconds: Option<u64>,
    pub(super) summary_none: bool,
}

impl Kept {
    /// The kept upload with its status replaced.
    pub fn with_status(self, status: String) -> Kept {
        Kept { status, ..self }
    }

    /// The kept upload with no summary kept, so that none is asked again.
    pub fn with_summary_none(self) -> Kept {
        Kept { summary_none: true, ..self }
    }

    // True once Speakr will not change the status any more.
    fn is_settled(&self) -> bool {
        matches!(self.status.as_str(), COMPLETED | FAILED)
    }

    // True once Speakr has the note's transcript.
    fn is_completed(&self) -> bool {
        self.status == COMPLETED
    }
}

/// The kept upload's text: its id, status and length, one line each where it is known, and `summary none` where Speakr had none.
pub fn to_kept_text(upload: &Kept) -> String {
    let status: String =
        upload.status.chars().map(|character| if character.is_control() { ' ' } else { character }).collect();
    let seconds = upload.seconds.map(|seconds| format!("seconds {seconds}\n")).unwrap_or_default();
    let summary = if upload.summary_none { "summary none\n" } else { "" };
    format!("id {}\nstatus {}\n{seconds}{summary}", upload.id, status.trim())
}

/// The kept upload of a text, none where no line reads.
pub fn parse_kept(text: &str) -> Option<Kept> {
    let id = last_value(text, "id", |word| word.trim().parse::<u64>().ok())?;
    let status = last_value(text, "status", |word| {
        let status = word.trim();
        (!status.is_empty() && !status.chars().any(char::is_control)).then_some(status)
    })?;
    let seconds = last_value(text, "seconds", |word| word.trim().parse::<u64>().ok());
    let summary_none =
        last_value(text, "summary", |word| Some(word.trim().eq_ignore_ascii_case("none"))).unwrap_or(false);
    Some(Kept { id, status: status.to_string(), seconds, summary_none })
}

// What the list says of a note: whether Speakr has it and how far it got.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NoteState {
    Pending,
    Uploading,
    Transcribing,
    Transcribed,
    Failed,
}

// The note's state from its kept upload and whether the scribe uploads it now; `PENDING` while no Speakr address and token are kept.
pub(crate) fn note_state(kept: Option<&Kept>, is_uploading: bool, has_speakr: bool) -> NoteState {
    if !has_speakr {
        return NoteState::Pending;
    }
    match kept {
        None if is_uploading => NoteState::Uploading,
        None => NoteState::Pending,
        Some(kept) => match kept.status.as_str() {
            COMPLETED => NoteState::Transcribed,
            FAILED => NoteState::Failed,
            _ => NoteState::Transcribing,
        },
    }
}

/// The log line of a note's sound deleted once Speakr has it.
pub fn to_deleted_sound_line(stem: &str) -> String {
    format!("speakr: {stem}: the sound is deleted, Speakr has it")
}

/// The log line of a note's status that came to none.
pub fn to_status_failed_line(stem: &str, reason: &str) -> String {
    format!("speakr: {stem}: the status is not read: {reason}")
}

/// The log line of a note's summary that came to none.
pub fn to_no_summary_line(stem: &str, reason: &str) -> String {
    format!("speakr: {stem}: no summary: {reason}")
}

/// The request of a kept upload's status.
pub fn to_status_request(address: SocketAddrV4, token: &str, id: u64) -> Option<Vec<u8>> {
    let path = format!("{RECORDING}/{id}{STATUS}");
    let target = service::to_target(address, &path);
    let bearer = to_bearer(token);
    let headers =
        [("User-Agent", USER_AGENT), ("Accept", JSON), ("Authorization", bearer.as_str()), ("Connection", CLOSE)];
    write_request(GET, &target, &headers, &[])
}

/// The status of a kept upload's answer, or why it came to none.
pub fn read_status(status: u16, body: &[u8]) -> Result<String, String> {
    match status {
        OK => {
            let text = core::str::from_utf8(body).map_err(|_| String::from(NO_ANSWER))?;
            text_at(text, &["status"])
                .map(unescape)
                .map(|status| status.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| String::from(NO_ANSWER))
        }
        UNAUTHORIZED => Err("the token is refused".to_string()),
        FORBIDDEN => Err("the token lacks the read scope".to_string()),
        other => Err(format!("the service did not answer: status {other}")),
    }
}

/// The request of a kept upload's summary.
pub fn to_summary_request(address: SocketAddrV4, token: &str, id: u64) -> Option<Vec<u8>> {
    let path = format!("{RECORDING}/{id}{SUMMARY}");
    let target = service::to_target(address, &path);
    let bearer = to_bearer(token);
    let headers =
        [("User-Agent", USER_AGENT), ("Accept", JSON), ("Authorization", bearer.as_str()), ("Connection", CLOSE)];
    write_request(GET, &target, &headers, &[])
}

/// The summary of a kept upload's answer, none where Speakr has none, or why it came to none.
pub fn read_summary(status: u16, body: &[u8]) -> Result<Option<String>, String> {
    match status {
        OK => {
            let text = core::str::from_utf8(body).map_err(|_| String::from(NO_ANSWER))?;
            if value_at(text, &["has_summary"]) != Some("true") {
                return Ok(None);
            }
            text_at(text, &["summary"])
                .map(unescape)
                .map(|summary| summary.trim().to_string())
                .filter(|summary| !summary.is_empty())
                .map(Some)
                .ok_or_else(|| String::from(NO_ANSWER))
        }
        UNAUTHORIZED => Err("the token is refused".to_string()),
        FORBIDDEN => Err("the token lacks the read scope".to_string()),
        NOT_FOUND => Err("no such recording".to_string()),
        other => Err(format!("the service did not answer: status {other}")),
    }
}

// A check's request of who the token is.
fn to_check_request(address: SocketAddrV4, token: &str) -> Option<Vec<u8>> {
    let target = service::to_target(address, USERS_ME);
    let bearer = to_bearer(token);
    let headers =
        [("User-Agent", USER_AGENT), ("Accept", JSON), ("Authorization", bearer.as_str()), ("Connection", CLOSE)];
    write_request(GET, &target, &headers, &[])
}

/// What a check found where the service answered.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Check {
    // The token is accepted and carries the read scope.
    Accepted { took: Duration },
    Refused { took: Duration },
    MissingScope { took: Duration },
}

/// What a check came to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Outcome {
    Offline(String),
    NoTunnel,
    NoToken,
    Unreached(String),
    Unanswered(Option<u16>),
    Checked(Check),
}

impl Outcome {
    fn to_words(&self) -> String {
        match self {
            Outcome::Offline(reason) => format!("no network: {reason}"),
            Outcome::NoTunnel => NO_TUNNEL.to_string(),
            Outcome::NoToken => service::no_secret_line(Name::Speakr).to_string(),
            Outcome::Unreached(reason) => reason.clone(),
            Outcome::Unanswered(Some(status)) => format!("the service did not answer: status {status}"),
            Outcome::Unanswered(None) => NO_ANSWER.to_string(),
            Outcome::Checked(Check::Accepted { took }) => {
                format!("service ok in {} ms, token accepted with read in {} ms", took.as_millis(), took.as_millis())
            }
            Outcome::Checked(Check::Refused { took }) => {
                format!("service ok in {} ms, token refused in {} ms", took.as_millis(), took.as_millis())
            }
            Outcome::Checked(Check::MissingScope { took }) => {
                format!("service ok in {} ms, token lacks read in {} ms", took.as_millis(), took.as_millis())
            }
        }
    }

    fn to_answer(&self) -> Result<String, String> {
        let words = self.to_words();
        if matches!(self, Outcome::Checked(Check::Accepted { .. })) { Ok(words) } else { Err(words) }
    }

    /// The log line of what the check came to.
    pub fn to_log_line(&self) -> String {
        format!("{}: {}", service::tag(Name::Speakr), self.to_words())
    }
}

/// A step of a check: its request, or what it came to.
pub enum Step {
    Send(Vec<u8>),
    Done(Outcome),
}

enum Phase {
    Asking,
    Done(Outcome),
}

/// The course of one check, made from the address, the token kept or none, and whether the tunnel carries.
pub struct Machine {
    address: SocketAddrV4,
    token: Option<String>,
    carries: bool,
    phase: Phase,
}

impl Machine {
    /// A check of the address with the token kept or none, by a tunnel that carries a request or does not.
    pub fn new(address: SocketAddrV4, token: Option<String>, carries: bool) -> Machine {
        Machine { address, token, carries, phase: Phase::Asking }
    }

    /// What the check does next.
    pub fn next_step(&mut self) -> Step {
        if let Phase::Done(outcome) = &self.phase {
            return Step::Done(outcome.clone());
        }
        let outcome = if !self.carries {
            Outcome::NoTunnel
        } else {
            match self.token.as_deref() {
                None => Outcome::NoToken,
                Some(token) => match to_check_request(self.address, token) {
                    Some(request) => {
                        self.phase = Phase::Done(Outcome::Unreached(NOT_FOLLOWED.to_string()));
                        return Step::Send(request);
                    }
                    None => Outcome::Unreached(NO_REQUEST.to_string()),
                },
            }
        };
        self.phase = Phase::Done(outcome.clone());
        Step::Done(outcome)
    }

    /// Takes the status of the answer, and how long it took.
    pub fn take_answer(&mut self, status: u16, took: Duration) {
        let outcome = match status {
            OK => Outcome::Checked(Check::Accepted { took }),
            UNAUTHORIZED => Outcome::Checked(Check::Refused { took }),
            FORBIDDEN => Outcome::Checked(Check::MissingScope { took }),
            other => Outcome::Unanswered(Some(other)),
        };
        self.phase = Phase::Done(outcome);
    }

    /// Takes the words of the error that ended the request.
    pub fn take_error(&mut self, words: String) {
        self.phase = Phase::Done(Outcome::Unreached(words));
    }

    /// Takes the words of the network's refusal to be held.
    pub fn take_refusal(&mut self, words: String) {
        self.phase = Phase::Done(Outcome::Offline(words));
    }
}

/// An order to the part's thread, done in order.
pub enum Order {
    Keep(String),
    Forget,
    // The address the tunnel routes, and whether the tunnel carries a request.
    Check { address: SocketAddrV4, carries: bool },
    // The address the tunnel routes, the note whose kept upload is asked about, and whether the console waits for the answer.
    Status { address: SocketAddrV4, stem: String, is_console: bool },
    // The address the tunnel routes, the note whose summary is asked for, and whether the console waits for the answer.
    Summary { address: SocketAddrV4, stem: String, is_console: bool },
}

/// The part's report.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    // Whether a token is kept, once that is known anew.
    pub(crate) has_token: Option<bool>,
    /// What keeping or forgetting a token came to, with the reason it failed.
    pub store: Option<Result<(), String>>,
    /// The console's answer to a check.
    pub check: Option<Result<String, String>>,
    /// The console's answer to a status.
    pub status: Option<Result<String, String>>,
    /// The console's answer to a summary.
    pub summary: Option<Result<String, String>>,
    // Whether a note's kept upload or summary was written.
    pub(crate) note_changed: bool,
}

impl Report {
    /// The report of a token the console handed over.
    pub fn from_keep(result: Result<(), String>) -> Report {
        Report { has_token: result.is_ok().then_some(true), store: Some(result), ..Report::default() }
    }

    /// The report of a token the console forgot.
    pub fn from_forget(result: Result<(), String>) -> Report {
        Report { has_token: result.is_ok().then_some(false), store: Some(result), ..Report::default() }
    }

    /// The report of a check.
    pub fn from_check(outcome: Outcome) -> Report {
        Report { check: Some(outcome.to_answer()), ..Report::default() }
    }

    /// The report of a status, answered to the console where it waits and kept to the list either way.
    pub fn from_status(result: Result<String, String>, is_console: bool) -> Report {
        let note_changed = result.is_ok();
        let status = is_console.then_some(result);
        Report { status, note_changed, ..Report::default() }
    }

    /// The report of a summary, answered to the console where it waits and kept to the list either way.
    pub fn from_summary(result: Result<String, String>, is_console: bool, note_changed: bool) -> Report {
        let summary = is_console.then_some(result);
        Report { summary, note_changed, ..Report::default() }
    }

    fn merge(self, newer: Report) -> Report {
        Report {
            has_token: newer.has_token.or(self.has_token),
            store: newer.store.or(self.store),
            check: newer.check.or(self.check),
            status: newer.status.or(self.status),
            summary: newer.summary.or(self.summary),
            note_changed: newer.note_changed || self.note_changed,
        }
    }
}

// The kind of request a note is asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    Status,
    Summary,
}

// When each shown note's status and summary was last asked, by stem and kind.
#[derive(Default)]
struct Schedule {
    asked: Vec<(String, Ask, Duration)>,
}

impl Schedule {
    fn take(&mut self, stem: &str, ask: Ask, now: Duration) -> bool {
        let last = self.asked.iter().find(|(asked, kind, _)| asked == stem && *kind == ask).map(|(_, _, at)| *at);
        if last.is_some_and(|last| now < last + STATUS_EVERY) {
            return false;
        }
        match self.asked.iter_mut().find(|(asked, kind, _)| asked == stem && *kind == ask) {
            Some((_, _, at)) => *at = now,
            None => self.asked.push((stem.to_string(), ask, now)),
        }
        true
    }
}

/// The state the part's thread and the main loop share.
#[derive(Default)]
pub struct State {
    report: Report,
    orders: VecDeque<Order>,
    is_working: bool,
    is_tunnelled: bool,
    wanted: bool,
    wanted_at: Option<Duration>,
    standing: Option<Standing>,
    schedule: Schedule,
}

impl Order {
    // True for an order that wants the Speakr tunnel.
    fn wants_tunnel(&self) -> bool {
        matches!(self, Order::Check { .. } | Order::Status { .. } | Order::Summary { .. })
    }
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
        self.is_tunnelled = order.wants_tunnel();
        Some(order)
    }

    /// Notes whether a token is kept.
    pub fn set_has_token(&mut self, has_token: Option<bool>) {
        self.report.has_token = has_token;
    }

    /// Merges an order's report into the waiting one.
    pub fn add_report(&mut self, report: Report) {
        self.is_working = false;
        self.is_tunnelled = false;
        self.report = core::mem::take(&mut self.report).merge(report);
    }

    /// Takes the report.
    pub fn take_report(&mut self) -> Report {
        core::mem::take(&mut self.report)
    }

    /// True while a check, a status or a summary waits for the Speakr tunnel.
    pub fn wants_tunnel(&self) -> bool {
        self.is_tunnelled || self.orders.iter().any(Order::wants_tunnel)
    }

    /// Takes whether the tunnel is wanted now, and gives the service's address it is wished for, or none: wanted now, or within `LINGER` of the last moment it was.
    pub fn wish_tunnel(&mut self, wanted_now: bool, address: Option<Ipv4Addr>, now: Duration) -> Option<Ipv4Addr> {
        let Some(address) = address else {
            self.wanted = false;
            self.wanted_at = None;
            return None;
        };
        if wanted_now {
            self.wanted_at = Some(now);
            self.wanted = true;
            Some(address)
        } else if self.wanted_at.is_some_and(|at| now < at + LINGER) {
            self.wanted = true;
            Some(address)
        } else {
            self.wanted = false;
            self.wanted_at = None;
            None
        }
    }

    /// Takes how the Speakr tunnel stands, as the main loop last heard.
    pub fn set_tunnel_standing(&mut self, standing: Option<Standing>) {
        self.standing = standing;
    }

    /// Whether the Speakr tunnel carries a request: it is wanted, lingering counts, and its standing carries one.
    pub fn does_speakr_carry(&self) -> bool {
        self.wanted && self.standing.is_some_and(Standing::carries)
    }

    /// True while no order waits and none is being done.
    pub fn is_off(&self) -> bool {
        self.orders.is_empty() && !self.is_working
    }

    /// Queues each status and summary that is due; true where any waits. A shown note not yet `COMPLETED` or `FAILED` is asked at the list's opening and then every `STATUS_EVERY`; a `COMPLETED` one without a summary and not told there is none is asked its summary at the opening and after its status comes to `COMPLETED`, and again at the next round where the request failed.
    pub fn order_due<'a>(
        &mut self,
        notes: impl IntoIterator<Item = (&'a str, Option<&'a Kept>, bool)>,
        is_shown: bool,
        address: Option<SocketAddrV4>,
        has_token: bool,
        now: Duration,
    ) -> bool {
        let due = self.due_asks(notes, is_shown && address.is_some() && has_token, now);
        let Some(address) = address else {
            return false;
        };
        let has_any = !due.is_empty();
        for (ask, stem) in due {
            match ask {
                Ask::Status => self.order(Order::Status { address, stem, is_console: false }),
                Ask::Summary => self.order(Order::Summary { address, stem, is_console: false }),
            }
        }
        has_any
    }

    fn due_asks<'a>(
        &mut self,
        notes: impl IntoIterator<Item = (&'a str, Option<&'a Kept>, bool)>,
        is_shown: bool,
        now: Duration,
    ) -> Vec<(Ask, String)> {
        if !is_shown {
            self.schedule.asked.clear();
            return Vec::new();
        }
        let notes: Vec<(&str, Option<&Kept>, bool)> = notes.into_iter().collect();
        self.schedule.asked.retain(|(stem, _, _)| notes.iter().any(|(shown, _, _)| shown == stem));
        let mut due = Vec::new();
        for (stem, kept, has_summary) in notes.iter().copied() {
            let Some(kept) = kept else {
                continue;
            };
            if !kept.is_settled() && self.schedule.take(stem, Ask::Status, now) {
                due.push((Ask::Status, stem.to_string()));
            }
            if kept.is_completed() && !has_summary && !kept.summary_none && self.schedule.take(stem, Ask::Summary, now)
            {
                due.push((Ask::Summary, stem.to_string()));
            }
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::lines::values;

    const ADDRESS: SocketAddrV4 = SocketAddrV4::new(core::net::Ipv4Addr::new(10, 3, 0, 7), 8000);
    const STEM: &str = "20261016_140200";
    const BOUNDARY: [u8; BOUNDARY_BYTES] = [0xab; BOUNDARY_BYTES];
    const MS: Duration = Duration::from_millis(1);

    fn service() -> Service {
        Service::new(ADDRESS, "speakr-token".to_string())
    }

    fn upload() -> Upload {
        Upload::new(&service(), STEM, 120, BOUNDARY, 1000).unwrap()
    }

    #[test]
    fn upload_course() {
        let mut upload = upload();
        let head = match upload.next_step() {
            UploadStep::Send(head) => head,
            step => panic!("{step:?}"),
        };
        assert_eq!(upload.next_step(), UploadStep::SendFile);
        let tail = match upload.next_step() {
            UploadStep::Send(tail) => tail,
            step => panic!("{step:?}"),
        };
        assert_eq!(upload.next_step(), UploadStep::Read);
        let text = String::from_utf8(head).unwrap();
        assert!(text.starts_with("POST /api/v1/recordings/upload HTTP/1.1\r\n"));
        assert!(text.contains("Host: 10.3.0.7:8000\r\n"));
        assert!(text.contains("Authorization: Bearer speakr-token\r\n"));
        assert!(text.contains("Content-Type: multipart/form-data; boundary=abababababababababababababababab\r\n"));
        let boundary = "abababababababababababababababab";
        let body_head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{STEM}.m4a\"\r\nContent-Type: audio/mp4\r\n\r\n"
        );
        let body_tail = format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"meeting_date\"\r\n\r\n2026-10-16T14:02:00+02:00\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"idempotency_key\"\r\n\r\nr1-{STEM}\r\n--{boundary}--\r\n"
        );
        assert!(text.ends_with(&body_head), "the file part begins where the sound's bytes do");
        assert_eq!(tail, body_tail.as_bytes());
        let length = body_head.len() + 1000 + body_tail.len();
        assert!(text.contains(&format!("Content-Length: {length}\r\n")), "the head counts the sound and the tail");
        upload.take_status(ACCEPTED, br#"{"id": 123, "status": "PENDING"}"#);
        assert_eq!(upload.next_step(), UploadStep::Done(UploadOutcome::Uploaded { id: 123, status: "PENDING".into() }));
    }

    #[test]
    fn upload_answers() {
        let answer = |status: u16, body: &[u8]| {
            let mut upload = upload();
            let _ = upload.next_step();
            let _ = upload.next_step();
            let _ = upload.next_step();
            upload.take_status(status, body);
            upload.next_step()
        };
        let done = |outcome| UploadStep::Done(outcome);
        assert_eq!(
            answer(OK, br#"{"id": 9, "status": "COMPLETED", "idempotent_replay": true}"#),
            done(UploadOutcome::Uploaded { id: 9, status: "COMPLETED".into() }),
            "an idempotent replay answers with the recording the first call made"
        );
        assert_eq!(answer(UNAUTHORIZED, &[]), done(UploadOutcome::TokenRefused));
        assert_eq!(answer(FORBIDDEN, &[]), done(UploadOutcome::ScopeMissing));
        assert_eq!(
            answer(400, br#"{"code": "audio_decode_failed", "message": "The sound does not decode."}"#),
            done(UploadOutcome::Refused {
                code: "audio_decode_failed".into(),
                words: "The sound does not decode.".into()
            })
        );
        assert_eq!(
            answer(400, br#"{"detail": {"code": "empty_file", "message": "No sound."}}"#),
            done(UploadOutcome::Refused { code: "empty_file".into(), words: "No sound.".into() })
        );
        assert_eq!(answer(QUOTA_EXCEEDED, &[]), done(UploadOutcome::QuotaFull));
        assert_eq!(answer(418, &[]), done(UploadOutcome::Status(418)));
        assert_eq!(answer(ACCEPTED, b"not json"), done(UploadOutcome::Unreached(NO_ANSWER.into())));
        let mut broken = upload();
        let _ = broken.next_step();
        let _ = broken.next_step();
        let _ = broken.next_step();
        broken.take_error("connection reset".into());
        assert_eq!(broken.next_step(), done(UploadOutcome::Unreached("connection reset".into())));
    }

    #[test]
    fn upload_faults() {
        let fault = |outcome: UploadOutcome| outcome.to_fault();
        assert_eq!(fault(UploadOutcome::Uploaded { id: 1, status: "PENDING".into() }), None);
        assert_eq!(fault(UploadOutcome::NoTunnel), Some(Fault::NoTunnel));
        assert_eq!(fault(UploadOutcome::TokenRefused), Some(Fault::SpeakrRefused));
        assert_eq!(fault(UploadOutcome::ScopeMissing), Some(Fault::SpeakrToken));
        assert_eq!(fault(UploadOutcome::QuotaFull), Some(Fault::SpeakrFull));
        assert_eq!(
            fault(UploadOutcome::Refused { code: "empty_file".into(), words: "No sound.".into() }),
            Some(Fault::Refused("empty_file: No sound.".into()))
        );
        assert_eq!(fault(UploadOutcome::Status(418)), Some(Fault::Temporary("status 418".into())));
        assert_eq!(fault(UploadOutcome::Unreached("cut".into())), Some(Fault::Temporary("cut".into())));
        for outcome in [
            UploadOutcome::NoTunnel,
            UploadOutcome::TokenRefused,
            UploadOutcome::ScopeMissing,
            UploadOutcome::QuotaFull,
        ] {
            assert!(outcome.to_fault().is_some_and(|fault| fault.is_stalling()), "{outcome:?}");
        }
        for outcome in [
            UploadOutcome::Refused { code: "x".into(), words: "y".into() },
            UploadOutcome::Status(418),
            UploadOutcome::Unreached("cut".into()),
        ] {
            assert!(outcome.to_fault().is_some_and(|fault| !fault.is_stalling()), "{outcome:?}");
        }
    }

    #[test]
    fn kept_upload_round_trip() {
        let kept = Kept { id: 123, status: "PENDING".into(), seconds: Some(42), summary_none: false };
        let text = to_kept_text(&kept);
        assert_eq!(text, "id 123\nstatus PENDING\nseconds 42\n");
        assert_eq!(parse_kept(&text), Some(kept.clone()));
        assert_eq!(
            parse_kept("id 123\nstatus PENDING\n"),
            Some(Kept { id: 123, status: "PENDING".into(), seconds: None, summary_none: false }),
            "a file written before the length still reads"
        );
        assert_eq!(
            parse_kept("id 123\nstatus PENDING\nseconds x\n"),
            Some(Kept { id: 123, status: "PENDING".into(), seconds: None, summary_none: false }),
            "a length that does not read is no length"
        );
        assert_eq!(parse_kept("status PENDING\n"), None, "an id is owed");
        assert_eq!(parse_kept("id x\nstatus PENDING\n"), None);
        assert_eq!(parse_kept("id 1\nstatus \n"), None);
        assert_eq!(
            parse_kept(&to_kept_text(&Kept { id: 2, status: "a\nb".into(), seconds: None, summary_none: false })),
            Some(Kept { id: 2, status: "a b".into(), seconds: None, summary_none: false })
        );
        assert_eq!(
            kept.clone().with_status("COMPLETED".into()),
            Kept { id: 123, status: "COMPLETED".into(), seconds: Some(42), summary_none: false },
            "the status changes and the rest stays"
        );
        let none = kept.clone().with_summary_none();
        assert!(none.clone().with_status("FAILED".into()).summary_none, "a status keeps the none");
        let text = to_kept_text(&none);
        assert_eq!(text, "id 123\nstatus PENDING\nseconds 42\nsummary none\n");
        assert_eq!(parse_kept(&text), Some(none.clone()), "the line reads back");
        assert_eq!(parse_kept(&to_kept_text(&kept)), Some(kept), "a file without the line still parses");
    }

    #[test]
    fn note_states() {
        let kept = |status: &str| Kept { id: 1, status: status.into(), seconds: None, summary_none: false };
        assert_eq!(note_state(None, false, true), NoteState::Pending);
        assert_eq!(note_state(None, true, true), NoteState::Uploading);
        for status in ["PENDING", "QUEUED", "PROCESSING", "SUMMARIZING"] {
            let kept = kept(status);
            assert_eq!(note_state(Some(&kept), false, true), NoteState::Transcribing, "{status}");
        }
        let completed = kept("COMPLETED");
        assert_eq!(note_state(Some(&completed), false, true), NoteState::Transcribed);
        let failed = kept("FAILED");
        assert_eq!(note_state(Some(&failed), false, true), NoteState::Failed);
        assert_eq!(note_state(Some(&completed), false, false), NoteState::Pending, "no service, no upload");
    }

    #[test]
    fn statuses_asked_at_opening_and_every_round() {
        let pending = Kept { id: 1, status: "PENDING".into(), seconds: None, summary_none: false };
        let completed = Kept { id: 2, status: "COMPLETED".into(), seconds: None, summary_none: false };
        let failed = Kept { id: 3, status: "FAILED".into(), seconds: None, summary_none: false };
        let notes = || {
            [
                ("a", Some(&pending), false),
                ("b", Some(&completed), false),
                ("c", Some(&failed), false),
                ("d", None, false),
                ("e", Some(&pending), false),
            ]
        };
        let now = |seconds| Duration::from_secs(seconds);
        let mut state = State::default();
        let statuses = |due: Vec<(Ask, String)>| {
            due.into_iter().filter(|(ask, _)| *ask == Ask::Status).map(|(_, stem)| stem).collect::<Vec<_>>()
        };
        assert_eq!(statuses(state.due_asks(notes(), true, now(0))), ["a", "e"], "the shown notes not yet told");
        assert_eq!(statuses(state.due_asks(notes(), true, now(10))), Vec::<String>::new(), "not again within 30 s");
        assert_eq!(statuses(state.due_asks(notes(), true, now(30))), ["a", "e"], "again after 30 s");
        assert!(
            !state.due_asks(notes(), true, now(31)).iter().any(|(_, stem)| stem == "b" || stem == "c"),
            "a COMPLETED or FAILED note's status is never asked"
        );
        assert!(state.due_asks(notes(), false, now(40)).is_empty(), "nothing while the list does not show");
        assert_eq!(statuses(state.due_asks(notes(), true, now(41))), ["a", "e"], "the opening asks every note again");
        let fresh = Kept { id: 4, status: "QUEUED".into(), seconds: None, summary_none: false };
        assert_eq!(
            statuses(state.due_asks([("a", Some(&pending), false), ("f", Some(&fresh), false)], true, now(42))),
            ["f"],
            "a note that comes to the list is asked at once"
        );
    }

    #[test]
    fn summaries_asked_once_completed() {
        let pending = Kept { id: 1, status: "PENDING".into(), seconds: None, summary_none: false };
        let completed = Kept { id: 2, status: "COMPLETED".into(), seconds: None, summary_none: false };
        let none = completed.clone().with_summary_none();
        let now = |seconds| Duration::from_secs(seconds);
        let mut state = State::default();
        let summaries = |due: Vec<(Ask, String)>| {
            due.into_iter().filter(|(ask, _)| *ask == Ask::Summary).map(|(_, stem)| stem).collect::<Vec<_>>()
        };
        assert_eq!(
            summaries(state.due_asks([("a", Some(&pending), false)], true, now(0))),
            Vec::<String>::new(),
            "a note not yet complete has no summary asked"
        );
        assert_eq!(
            summaries(state.due_asks([("a", Some(&completed), false)], true, now(1))),
            ["a"],
            "a note that comes to COMPLETED by the status asked now is asked its summary right after"
        );
        assert_eq!(
            summaries(state.due_asks([("a", Some(&completed), false)], true, now(10))),
            Vec::<String>::new(),
            "not again within 30 s"
        );
        assert_eq!(
            summaries(state.due_asks([("a", Some(&completed), true)], true, now(31))),
            Vec::<String>::new(),
            "not again once the summary is kept"
        );
        assert_eq!(
            summaries(state.due_asks([("a", Some(&none), false)], true, now(31))),
            Vec::<String>::new(),
            "not again after Speakr said it has none"
        );
        assert_eq!(
            summaries(state.due_asks([("a", Some(&completed), false)], true, now(31))),
            ["a"],
            "again at the next round after the request failed"
        );
        assert_eq!(
            summaries(state.due_asks([("b", Some(&completed), false)], true, now(32))),
            ["b"],
            "a note already COMPLETED is asked at the opening"
        );
    }

    #[test]
    fn summary_requests_and_answers() {
        let request = to_summary_request(ADDRESS, "speakr-token", 123).unwrap();
        let text = String::from_utf8(request).unwrap();
        assert!(text.starts_with("GET /api/v1/recordings/123/summary HTTP/1.1\r\n"));
        assert!(text.contains("Authorization: Bearer speakr-token\r\n"));
        assert_eq!(
            read_summary(OK, br###"{"summary": "## Meeting Summary\n\n- one", "has_summary": true}"###),
            Ok(Some("## Meeting Summary\n\n- one".to_string()))
        );
        assert_eq!(
            read_summary(OK, br#"{"summary": "the summary failed", "has_summary": false}"#),
            Ok(None),
            "only has_summary true is a summary"
        );
        assert_eq!(read_summary(OK, b"not json"), Ok(None), "a body with no has_summary says none");
        assert_eq!(read_summary(OK, &[0xff]), Err(NO_ANSWER.to_string()), "a body that does not read");
        assert_eq!(
            read_summary(OK, br#"{"has_summary": true}"#),
            Err(NO_ANSWER.to_string()),
            "has_summary true with no words"
        );
        assert_eq!(
            [UNAUTHORIZED, FORBIDDEN, 404].map(|status| read_summary(status, &[])),
            [
                Err("the token is refused".to_string()),
                Err("the token lacks the read scope".to_string()),
                Err("no such recording".to_string()),
            ]
        );
        assert_eq!(to_no_summary_line(STEM, NO_SUMMARY), format!("speakr: {STEM}: no summary: the service has none"));
        let file = to_summary_file(
            STEM,
            &Kept { id: 1, status: "COMPLETED".into(), seconds: Some(42), summary_none: false },
            "## Meeting Summary\n\n- one\n",
        );
        assert!(file.contains("made by Speakr from its recording."));
        assert_eq!(crate::domain::paper::sheet::body(&file), "## Meeting Summary\n\n- one");
        assert_eq!(to_summary_answer("\n## Meeting Summary\n\n- one"), "## Meeting Summary");
    }

    #[test]
    fn status_requests_and_answers() {
        let request = to_status_request(ADDRESS, "speakr-token", 123).unwrap();
        let text = String::from_utf8(request).unwrap();
        assert!(text.starts_with("GET /api/v1/recordings/123/status HTTP/1.1\r\n"));
        assert!(text.contains("Authorization: Bearer speakr-token\r\n"));
        assert_eq!(
            [OK, UNAUTHORIZED, FORBIDDEN, 404]
                .map(|status| { read_status(status, br#"{"id": 123, "status": "COMPLETED"}"#) }),
            [
                Ok("COMPLETED".to_string()),
                Err("the token is refused".to_string()),
                Err("the token lacks the read scope".to_string()),
                Err("the service did not answer: status 404".to_string()),
            ]
        );
    }

    #[test]
    fn check_course() {
        let mut machine = Machine::new(ADDRESS, Some("speakr-token".into()), true);
        let Step::Send(request) = machine.next_step() else { panic!("a request") };
        let text = String::from_utf8(request).unwrap();
        assert!(text.starts_with("GET /api/v1/users/me HTTP/1.1\r\n"));
        assert!(text.contains("Authorization: Bearer speakr-token\r\n"));
        assert!(matches!(machine.next_step(), Step::Done(Outcome::Unreached(_))), "one request alone");
        machine.take_answer(OK, MS);
        assert!(matches!(
            machine.next_step(),
            Step::Done(Outcome::Checked(Check::Accepted { took })) if took == MS
        ));
        assert!(
            matches!(
                machine.next_step(),
                Step::Done(Outcome::Checked(Check::Accepted { took })) if took == MS
            ),
            "the outcome is told again"
        );
        let outcome = |status| {
            let mut machine = Machine::new(ADDRESS, Some("speakr-token".into()), true);
            let _ = machine.next_step();
            machine.take_answer(status, MS);
            match machine.next_step() {
                Step::Done(outcome) => outcome,
                Step::Send(_) => panic!("the answer ends the check"),
            }
        };
        assert_eq!(outcome(UNAUTHORIZED), Outcome::Checked(Check::Refused { took: MS }));
        assert_eq!(outcome(FORBIDDEN), Outcome::Checked(Check::MissingScope { took: MS }));
        assert_eq!(outcome(500), Outcome::Unanswered(Some(500)));
    }

    #[test]
    fn check_without_tunnel_or_token() {
        let no_tunnel = |token| {
            let mut machine = Machine::new(ADDRESS, token, false);
            machine.next_step()
        };
        assert!(matches!(no_tunnel(Some("t".into())), Step::Done(Outcome::NoTunnel)));
        let mut machine = Machine::new(ADDRESS, None, true);
        assert!(matches!(machine.next_step(), Step::Done(Outcome::NoToken)));
        let mut offline = Machine::new(ADDRESS, Some("t".into()), true);
        offline.take_refusal("asleep".into());
        assert!(matches!(offline.next_step(), Step::Done(Outcome::Offline(reason)) if reason == "asleep"));
    }

    #[test]
    fn check_answers() {
        let accepted = Outcome::Checked(Check::Accepted { took: Duration::from_millis(45) });
        assert_eq!(accepted.to_answer(), Ok("service ok in 45 ms, token accepted with read in 45 ms".to_string()));
        assert_eq!(
            Outcome::Checked(Check::Refused { took: Duration::from_millis(45) }).to_answer(),
            Err("service ok in 45 ms, token refused in 45 ms".to_string())
        );
        assert_eq!(
            Outcome::Checked(Check::MissingScope { took: Duration::from_millis(45) }).to_answer(),
            Err("service ok in 45 ms, token lacks read in 45 ms".to_string())
        );
        assert_eq!(Outcome::NoTunnel.to_answer(), Err(NO_TUNNEL.to_string()));
        assert_eq!(Outcome::NoToken.to_answer(), Err("no token is kept".to_string()));
    }

    #[test]
    fn state_orders_and_reports() {
        let mut state = State::default();
        assert!(state.is_off());
        state.order(Order::Keep("secret".into()));
        state.order(Order::Forget);
        state.order(Order::Check { address: ADDRESS, carries: true });
        state.order(Order::Status { address: ADDRESS, stem: STEM.into(), is_console: true });
        state.order(Order::Summary { address: ADDRESS, stem: STEM.into(), is_console: true });
        assert!(!state.is_off());
        assert!(state.wants_tunnel(), "a check, a status or a summary waits for the tunnel");
        assert!(!state.does_speakr_carry());
        state.set_tunnel_standing(Some(Standing::Up));
        assert!(!state.does_speakr_carry(), "not wanted, so it does not carry");
        state.wish_tunnel(true, Some(Ipv4Addr::new(10, 3, 0, 7)), Duration::ZERO);
        assert!(state.does_speakr_carry());
        assert!(matches!(state.next_order(), Some(Order::Keep(_))));
        state.add_report(Report::from_keep(Ok(())));
        let report = state.take_report();
        assert_eq!((report.has_token, report.store), (Some(true), Some(Ok(()))));
        assert_eq!(state.take_report(), Report::default());
        let _ = state.next_order();
        state.add_report(Report::from_forget(Err("no room".into())));
        assert_eq!(state.take_report().has_token, None, "a forget that failed changed nothing");
        let _ = state.next_order();
        assert!(state.wants_tunnel(), "the check waits for the tunnel");
        state.add_report(Report::from_check(Outcome::NoToken));
        assert!(state.wants_tunnel(), "the status still waits for it");
        assert_eq!(state.take_report().check, Some(Err("no token is kept".to_string())));
        let _ = state.next_order();
        state.add_report(Report::from_status(Ok("PENDING".into()), true));
        assert!(state.wants_tunnel(), "the summary still waits for it");
        let report = state.take_report();
        assert_eq!((report.status, report.note_changed), (Some(Ok("PENDING".to_string())), true));
        let _ = state.next_order();
        state.add_report(Report::from_summary(Ok("## Summary".into()), true, true));
        assert!(!state.wants_tunnel());
        let report = state.take_report();
        assert_eq!((report.summary, report.note_changed), (Some(Ok("## Summary".to_string())), true));
        let scheduled = Report::from_status(Ok("COMPLETED".into()), false);
        assert_eq!((scheduled.status, scheduled.note_changed), (None, true), "no console waits for it");
        let scheduled = Report::from_summary(Err(NO_SUMMARY.into()), false, false);
        assert_eq!((scheduled.summary, scheduled.note_changed), (None, false), "no console waits for it either");
        assert!(state.is_off());
    }

    #[test]
    fn tunnel_lingers_after_the_last_request() {
        let address = Ipv4Addr::new(10, 3, 0, 7);
        let other = Ipv4Addr::new(10, 3, 0, 8);
        let at = |seconds| Duration::from_secs(seconds);
        let mut state = State::default();
        assert_eq!(state.wish_tunnel(false, Some(address), at(0)), None, "nothing wanted yet");
        assert_eq!(state.wish_tunnel(true, Some(address), at(0)), Some(address));
        state.set_tunnel_standing(Some(Standing::Up));
        assert!(state.does_speakr_carry());
        assert_eq!(state.wish_tunnel(false, Some(address), at(4)), Some(address), "wanted within 5 s");
        assert!(state.does_speakr_carry(), "lingering counts");
        assert_eq!(state.wish_tunnel(false, Some(address), at(5)), None, "not wanted after 5 s");
        assert!(!state.does_speakr_carry(), "a tunnel let go of does not carry, its standing aside");
        assert_eq!(state.wish_tunnel(true, Some(other), at(6)), Some(other));
        assert_eq!(state.wish_tunnel(false, None, at(7)), None, "asleep, the tunnel is let go of at once");
        assert_eq!(state.wish_tunnel(true, Some(other), at(8)), Some(other), "and wanted anew on waking");
        state.set_tunnel_standing(Some(Standing::Shut));
        assert!(state.does_speakr_carry(), "a shut tunnel carries while its session is made anew");
        state.set_tunnel_standing(Some(Standing::Joining));
        assert!(!state.does_speakr_carry(), "a joining tunnel does not");
    }

    #[test]
    fn upload_needs_a_stamp() {
        assert!(Upload::new(&service(), "not a stamp", 0, BOUNDARY, 1).is_none());
        let mut upload = Upload::new(&service(), STEM, -90, BOUNDARY, 0).unwrap();
        let _ = upload.next_step();
        let _ = upload.next_step();
        let tail = match upload.next_step() {
            UploadStep::Send(tail) => String::from_utf8(tail).unwrap(),
            step => panic!("{step:?}"),
        };
        assert!(tail.contains("2026-10-16T14:02:00-01:30"), "the offset the settings hold");
    }

    #[test]
    fn log_lines() {
        assert_eq!(
            UploadOutcome::Uploaded { id: 7, status: "PENDING".into() }.to_log_line(),
            "speakr: uploaded as 7, PENDING"
        );
        assert_eq!(
            UploadOutcome::Refused { code: "empty_file".into(), words: "No sound.".into() }.to_log_line(),
            "speakr: refused: empty_file: No sound."
        );
        assert_eq!(
            service::to_kept_line(Name::Speakr),
            "speakr: a token the console handed over is kept in .r1metal/speakr/token"
        );
        assert_eq!(service::to_forgotten_line(Name::Speakr), "speakr: the token is kept no more");
        assert_eq!(
            service::to_keep_failed_line(Name::Speakr, "no room"),
            "speakr: keeping a token the console handed over: no room"
        );
        assert_eq!(service::to_forget_failed_line(Name::Speakr, "no room"), "speakr: taking the token away: no room");
    }

    #[test]
    fn no_secret_words() {
        assert_eq!(service::no_secret_line(Name::Speakr), "no token is kept");
        assert_eq!(NO_UPLOAD, "no upload is kept");
        let service = service();
        assert_eq!((service.address(), service.token()), (ADDRESS, "speakr-token"));
        assert_eq!(values("id 1\n", "id").collect::<Vec<_>>(), ["1"]);
    }
}
