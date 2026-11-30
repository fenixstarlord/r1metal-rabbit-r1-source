//! The Hermes service behind its tunnel: the session kept, the check's thread and what a check came to.

use crate::log;
use crate::service::Handle;
use crate::sync::Board;
use crate::wifi::radio::Online;
use r1_funcore::domain::hermes::{self, Machine, Order, Outcome, Profile, Report, State, Step};
use r1_funcore::domain::service;
use r1_funcore::domain::tunnel::Name;
use std::io;
use std::net::SocketAddrV4;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

/// The session kept under `profile`, or none.
pub fn session(service: &Handle, profile: Profile) -> io::Result<Option<hermes::Kept>> {
    let text = service.text(hermes::SESSION_FILE)?;
    Ok(text.as_deref().and_then(|text| hermes::parse_session(text, profile)))
}

/// Keeps `session` as the session's under `profile`.
pub fn keep_session(service: &Handle, profile: Profile, session: &hermes::Kept) -> io::Result<()> {
    service.put(hermes::SESSION_FILE, hermes::to_session_text(profile, session).as_bytes())
}

// Forgets the session kept.
fn forget_session(service: &Handle) -> io::Result<()> {
    service.remove(hermes::SESSION_FILE)
}

fn check(service: &Handle, online: &Online, address: SocketAddrV4, profile: Profile, carries: bool) -> Outcome {
    let key = match service.secret() {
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
        match service.ask(address, &request, hold.down()) {
            Ok(answer) => machine.take_answer(answer.status(), started.elapsed()),
            Err(e) => machine.take_error(e.to_string()),
        }
    }
}

fn ask_held(service: &Handle, online: &Online, address: SocketAddrV4, request: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    let hold = online.hold().map_err(|fault| io::Error::other(fault.to_string()))?;
    let mut answer = service.ask(address, request, hold.down())?;
    let status = answer.status();
    Ok((status, answer.read_body()?))
}

fn messages(service: &Handle, online: &Online, address: SocketAddrV4, profile: Profile, offset: i16) -> hermes::Page {
    let session = match session(service, profile) {
        Ok(Some(session)) => session,
        Ok(None) => return hermes::Page::None,
        Err(e) => return hermes::Page::Failed(e.to_string()),
    };
    let key = match service.secret() {
        Ok(Some(key)) => key,
        Ok(None) => return hermes::Page::Failed(service::no_secret_line(Name::Hermes).to_string()),
        Err(e) => return hermes::Page::Failed(e.to_string()),
    };
    let request = match hermes::to_messages_request(address, profile, &session, &key) {
        Some(request) => request,
        None => return hermes::Page::Failed(service::NO_ANSWER.to_string()),
    };
    let (status, body) = match ask_held(service, online, address, &request) {
        Ok(answer) => answer,
        Err(e) => return hermes::Page::Failed(e.to_string()),
    };
    match hermes::read_messages(status, &body, offset) {
        Ok(days) => hermes::Page::Days { session, days },
        Err(words) => hermes::Page::Failed(words),
    }
}

fn list(
    service: &Handle,
    online: &Online,
    address: SocketAddrV4,
    profile: Profile,
) -> Result<Vec<hermes::Session>, String> {
    let key = match service.secret() {
        Ok(Some(key)) => key,
        Ok(None) => return Err(service::no_secret_line(Name::Hermes).to_string()),
        Err(e) => return Err(e.to_string()),
    };
    let current = session(service, profile).ok().flatten();
    let request = hermes::to_list_request(address, profile, &key).ok_or_else(|| service::NO_ANSWER.to_string())?;
    let (status, body) = ask_held(service, online, address, &request).map_err(|e| e.to_string())?;
    hermes::read_list(status, &body, current.as_ref())
}

fn work(service: Handle, online: Online, board: Arc<Board<State>>) {
    service.wait_decided();
    match service.secret() {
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
                log!("{}", service::to_given_line(Name::Hermes));
                let result = service.keep_secret(&key).map_err(|e| e.to_string());
                match &result {
                    Ok(()) => log!("{}", service::to_kept_line(Name::Hermes)),
                    Err(reason) => log!("{}", service::to_keep_failed_line(Name::Hermes, reason)),
                }
                Report::from_keep(result)
            }
            Order::Forget => {
                let result = service.forget_secret().map_err(|e| e.to_string());
                match &result {
                    Ok(()) => log!("{}", service::to_forgotten_line(Name::Hermes)),
                    Err(reason) => log!("{}", service::to_forget_failed_line(Name::Hermes, reason)),
                }
                Report::from_forget(result)
            }
            Order::Check { address, profile, carries } => {
                let outcome = check(&service, &online, address, profile, carries);
                log!("{}", outcome.to_log_line());
                Report::from_check(outcome)
            }
            Order::List { address, profile } => Report::from_list(list(&service, &online, address, profile)),
            Order::Current { profile } => match session(&service, profile) {
                Ok(Some(session)) => Report::from_current(session),
                Ok(None) => Report::from_forgotten(),
                Err(e) => {
                    log!("hermes: reading the kept session: {e}");
                    Report::from_current_failed(e.to_string())
                }
            },
            Order::Switch { profile, session: kept } => match keep_session(&service, profile, &kept) {
                Ok(()) => Report::from_current(kept),
                Err(e) => {
                    log!("hermes: keeping the session: {e}");
                    Report::from_current_failed(e.to_string())
                }
            },
            Order::New => match forget_session(&service) {
                Ok(()) => Report::from_forgotten(),
                Err(e) => {
                    log!("hermes: forgetting the session: {e}");
                    Report::from_current_failed(e.to_string())
                }
            },
            Order::Messages { address, profile, offset, number } => {
                Report::from_messages(number, messages(&service, &online, address, profile, offset))
            }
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
    pub fn start(service: Handle, online: Online) -> io::Result<Check> {
        let board = Arc::new(Board::new(State::default())?);
        let worker = Arc::clone(&board);
        thread::Builder::new().name("hermes".into()).spawn(move || work(service, online, worker))?;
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
