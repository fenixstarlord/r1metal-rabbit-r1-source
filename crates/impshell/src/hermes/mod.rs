//! The Hermes service behind the device's own tunnel: its handle for the key, the session and one request, and the check's thread.

use crate::log;
use crate::net::dial::{self, Wire};
use crate::storage::Data;
use crate::sync::Board;
use crate::wifi::radio::{NetworkDown, Online};
use r1_funcore::codec::http::{BAD_CHUNKS, Framing, Head, POST, READ_BYTES};
use r1_funcore::domain::hermes::{self, Machine, Order, Outcome, Profile, Report, State, Step};
use r1_funcore::domain::tunnel::Name;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, SocketAddrV4};
use std::os::fd::RawFd;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// The handle of the Hermes key, the kept session and one request through the device's own tunnel.
#[derive(Clone)]
pub struct Hermes {
    data: Data,
}

impl Hermes {
    /// The handle of the files on `data`, narrowed to the service's directory.
    pub fn new(data: Data) -> Hermes {
        Hermes { data }
    }

    /// The key kept, or none.
    pub fn key(&self) -> io::Result<Option<String>> {
        let text = self.data.text(hermes::DIRECTORY, hermes::FILE)?;
        Ok(text.as_deref().and_then(hermes::parse_key).map(str::to_string))
    }

    /// True where a key is kept.
    pub fn has_key(&self) -> io::Result<bool> {
        Ok(self.key()?.is_some())
    }

    // Keeps `key` as the service's.
    fn keep_key(&self, key: &str) -> io::Result<()> {
        self.data.put(hermes::DIRECTORY, hermes::FILE, hermes::to_file_text(key).as_bytes())
    }

    // Forgets the key kept.
    fn forget_key(&self) -> io::Result<()> {
        self.data.remove(hermes::DIRECTORY, hermes::FILE)
    }

    /// The session kept under `profile`, or none.
    pub fn session(&self, profile: Profile) -> io::Result<Option<hermes::Kept>> {
        let text = self.data.text(hermes::DIRECTORY, hermes::SESSION_FILE)?;
        Ok(text.as_deref().and_then(|text| hermes::parse_session(text, profile)))
    }

    /// Keeps `session` as the session's under `profile`.
    pub fn keep_session(&self, profile: Profile, session: &hermes::Kept) -> io::Result<()> {
        self.data.put(hermes::DIRECTORY, hermes::SESSION_FILE, hermes::to_session_text(profile, session).as_bytes())
    }

    // Forgets the session kept.
    fn forget_session(&self) -> io::Result<()> {
        self.data.remove(hermes::DIRECTORY, hermes::SESSION_FILE)
    }

    /// Sends `request` to `address` through the tunnel and reads the head of its answer.
    pub fn ask(&self, address: SocketAddrV4, request: &[u8], down: &NetworkDown) -> io::Result<Connection> {
        let mut wire = dial::connect_through(SocketAddr::V4(address), Name::Hermes.to_interface(), down)?;
        wire.write_all(request)?;
        let mut input = Vec::new();
        let head = loop {
            match Head::take(&mut input) {
                Ok(Some(head)) => break head,
                Ok(None) if read_more(&mut wire, &mut input)? => {}
                Ok(None) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, hermes::NO_ANSWER)),
                Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error.message())),
            }
        };
        let (framing, _) = Framing::from_head(&head, POST)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, hermes::NO_ANSWER))?;
        Ok(Connection { head, wire, input, body: Vec::new(), offset: 0, framing })
    }
}

fn read_more(wire: &mut Wire, input: &mut Vec<u8>) -> io::Result<bool> {
    let length = input.len();
    input.resize(length + READ_BYTES, 0);
    let result = wire.read(&mut input[length..]);
    input.truncate(length + *result.as_ref().unwrap_or(&0));
    Ok(result? > 0)
}

/// An answer over a plain connection through the tunnel: its head, and `Read` over its body.
pub struct Connection {
    head: Head,
    wire: Wire,
    input: Vec<u8>,
    body: Vec<u8>,
    offset: usize,
    framing: Framing,
}

impl Connection {
    /// The status of the head.
    pub fn status(&self) -> u16 {
        self.head.status
    }

    /// Waits at most `timeout` for each read from here on.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.wire.set_timeout(timeout);
    }

    /// Reads the body whole.
    pub fn read_body(&mut self) -> io::Result<Vec<u8>> {
        let mut body = Vec::new();
        self.read_to_end(&mut body)?;
        Ok(body)
    }

    fn refill(&mut self) -> io::Result<()> {
        self.body.clear();
        self.offset = 0;
        if self.input.is_empty() && !read_more(&mut self.wire, &mut self.input)? {
            return if self.framing.close() {
                Ok(())
            } else {
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, hermes::NO_ANSWER))
            };
        }
        self.framing
            .take(&mut self.input, &mut self.body)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, BAD_CHUNKS))
    }
}

impl Read for Connection {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.offset == self.body.len() {
            if self.framing.is_ended() {
                return Ok(0);
            }
            self.refill()?;
        }
        let count = buffer.len().min(self.body.len() - self.offset);
        buffer[..count].copy_from_slice(&self.body[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

fn check(hermes: &Hermes, online: &Online, address: SocketAddrV4, profile: Profile, carries: bool) -> Outcome {
    let key = match hermes.key() {
        Ok(key) => key,
        Err(e) => {
            log!("hermes: reading the kept key: {e}");
            None
        }
    };
    let mut machine = Machine::new(address, profile, key, carries);
    let mut hold = None;
    loop {
        let request = match machine.next_step() {
            Step::Done(outcome) => return outcome,
            Step::Send(request) => request,
        };
        if hold.is_none() {
            match online.hold() {
                Ok(taken) => hold = Some(taken),
                Err(fault) => {
                    machine.take_refusal(fault.to_string());
                    continue;
                }
            }
        }
        let Some(hold) = hold.as_ref() else { continue };
        let started = Instant::now();
        match hermes.ask(address, &request, hold.down()) {
            Ok(answer) => machine.take_answer(answer.status(), started.elapsed()),
            Err(e) => machine.take_error(e.to_string()),
        }
    }
}

fn ask_held(hermes: &Hermes, online: &Online, address: SocketAddrV4, request: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    let hold = online.hold().map_err(|fault| io::Error::other(fault.to_string()))?;
    let mut answer = hermes.ask(address, request, hold.down())?;
    let status = answer.status();
    Ok((status, answer.read_body()?))
}

fn list(
    hermes: &Hermes,
    online: &Online,
    address: SocketAddrV4,
    profile: Profile,
) -> Result<Vec<hermes::Session>, String> {
    let key = match hermes.key() {
        Ok(Some(key)) => key,
        Ok(None) => return Err(hermes::NO_KEY.to_string()),
        Err(e) => return Err(e.to_string()),
    };
    let current = hermes.session(profile).ok().flatten();
    let request = hermes::to_list_request(address, profile, &key).ok_or_else(|| hermes::NO_ANSWER.to_string())?;
    let (status, body) = ask_held(hermes, online, address, &request).map_err(|e| e.to_string())?;
    hermes::read_list(status, &body, current.as_ref())
}

fn work(hermes: Hermes, online: Online, board: Arc<Board<State>>) {
    hermes.data.wait_decided();
    match hermes.key() {
        Ok(key) => {
            board.lock().set_has_key(Some(key.is_some()));
            board.raise();
        }
        Err(e) => log!("hermes: reading the kept key: {e}"),
    }
    loop {
        let order = board.wait(State::next_order);
        let report = match order {
            Order::Keep(key) => {
                log!("{}", hermes::GIVEN_LINE);
                let result = hermes.keep_key(&key).map_err(|e| e.to_string());
                match &result {
                    Ok(()) => log!("{}", hermes::to_kept_line()),
                    Err(reason) => log!("{}", hermes::to_keep_failed_line(reason)),
                }
                Report::from_keep(result)
            }
            Order::Forget => {
                let result = hermes.forget_key().map_err(|e| e.to_string());
                match &result {
                    Ok(()) => log!("{}", hermes::to_forgotten_line()),
                    Err(reason) => log!("{}", hermes::to_forget_failed_line(reason)),
                }
                Report::from_forget(result)
            }
            Order::Check { address, profile, carries } => {
                let outcome = check(&hermes, &online, address, profile, carries);
                log!("{}", outcome.to_log_line());
                Report::from_check(outcome)
            }
            Order::List { address, profile } => Report::from_list(list(&hermes, &online, address, profile)),
            Order::Current { profile } => match hermes.session(profile) {
                Ok(Some(session)) => Report::from_current(session),
                Ok(None) => Report::from_forgotten(),
                Err(e) => {
                    log!("hermes: reading the kept session: {e}");
                    Report::from_current_failed(e.to_string())
                }
            },
            Order::Switch { profile, session } => match hermes.keep_session(profile, &session) {
                Ok(()) => Report::from_current(session),
                Err(e) => {
                    log!("hermes: keeping the session: {e}");
                    Report::from_current_failed(e.to_string())
                }
            },
            Order::New => match hermes.forget_session() {
                Ok(()) => Report::from_forgotten(),
                Err(e) => {
                    log!("hermes: forgetting the session: {e}");
                    Report::from_current_failed(e.to_string())
                }
            },
        };
        board.lock().add_report(report);
        board.raise();
    }
}

/// The main loop's handle of the Hermes check's thread.
pub struct Check {
    board: Arc<Board<State>>,
}

impl Check {
    /// Starts the thread, which keeps the key and checks the service through `online`.
    pub fn start(hermes: Hermes, online: Online) -> io::Result<Check> {
        let board = Arc::new(Board::new(State::default())?);
        let worker = Arc::clone(&board);
        thread::Builder::new().name("hermes".into()).spawn(move || work(hermes, online, worker))?;
        Ok(Check { board })
    }

    /// Readable when the thread has news.
    pub fn fd(&self) -> RawFd {
        self.board.fd()
    }

    /// Hands the thread an order.
    pub fn ask(&self, order: Order) {
        self.board.lock().order(order);
        self.board.notify();
    }

    /// Takes the thread's report.
    pub fn latest(&self) -> Report {
        self.board.take(State::take_report)
    }

    /// True while no order waits and none is being done.
    pub fn is_off(&self) -> bool {
        self.board.lock().is_off()
    }
}
