//! The Speakr service behind its tunnel: the token kept, the check's thread, a note's upload status and what a check came to.

use crate::log;
use crate::service::Handle;
use crate::storage::Data;
use crate::sync::Board;
use crate::wifi::radio::Online;
use r1_funcore::domain::paper::names::folder;
use r1_funcore::domain::service;
use r1_funcore::domain::speakr::{self, Machine, Order, Outcome, Report, State, Step};
use r1_funcore::domain::tunnel::Name;
use r1_funcore::openai::ledger::SummaryKind;
use std::io;
use std::net::SocketAddrV4;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

fn wait_carries(board: &Board<State>) -> bool {
    let state = board.lock();
    if state.does_speakr_carry() {
        return true;
    }
    board.wait_while_within(state, speakr::CARRY_WAIT, |state| !state.does_speakr_carry())
}

fn check(service: &Handle, online: &Online, board: &Board<State>, address: SocketAddrV4, carries: bool) -> Outcome {
    let token = match service.secret() {
        Ok(token) => token,
        Err(e) => {
            log!("speakr: reading the kept token: {e}");
            None
        }
    };
    let carries = carries || wait_carries(board);
    let mut machine = Machine::new(address, token, carries);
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

fn status(
    service: &Handle,
    notes: &Data,
    online: &Online,
    board: &Board<State>,
    address: SocketAddrV4,
    stem: &str,
) -> Result<String, String> {
    if !wait_carries(board) {
        return Err(service::NO_TUNNEL.to_string());
    }
    let token = service
        .secret()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| service::no_secret_line(Name::Speakr).to_string())?;
    let place = folder(SummaryKind::Note, stem);
    let text = notes.text(&place, &speakr::kept_file(stem)).map_err(|e| e.to_string())?;
    let kept = text.as_deref().and_then(speakr::parse_kept).ok_or_else(|| speakr::NO_UPLOAD.to_string())?;
    let request = speakr::to_status_request(address, &token, kept.id).ok_or_else(|| service::NO_ANSWER.to_string())?;
    let hold = online.hold().map_err(|fault| fault.to_string())?;
    let mut answer = service.ask(address, &request, hold.down()).map_err(|e| e.to_string())?;
    let status = answer.status();
    let body = answer.read_body().map_err(|e| e.to_string())?;
    let result = speakr::read_status(status, &body);
    if let Ok(word) = &result {
        let kept = kept.with_status(word.clone());
        let name = speakr::kept_file(stem);
        if let Err(e) = notes.put_into(&place, &name, speakr::to_kept_text(&kept).as_bytes()) {
            return Err(e.to_string());
        }
    }
    result
}

fn work(service: Handle, notes: Data, online: Online, board: Arc<Board<State>>) {
    service.wait_decided();
    match service.secret() {
        Ok(token) => {
            board.lock().set_has_token(Some(token.is_some()));
            board.raise();
        }
        Err(e) => log!("speakr: reading the kept token: {e}"),
    }
    loop {
        let order = board.wait(State::next_order);
        let report = match order {
            Order::Keep(token) => {
                log!("{}", service::to_given_line(Name::Speakr));
                let result = service.keep_secret(&token).map_err(|e| e.to_string());
                match &result {
                    Ok(()) => log!("{}", service::to_kept_line(Name::Speakr)),
                    Err(reason) => log!("{}", service::to_keep_failed_line(Name::Speakr, reason)),
                }
                Report::from_keep(result)
            }
            Order::Forget => {
                let result = service.forget_secret().map_err(|e| e.to_string());
                match &result {
                    Ok(()) => log!("{}", service::to_forgotten_line(Name::Speakr)),
                    Err(reason) => log!("{}", service::to_forget_failed_line(Name::Speakr, reason)),
                }
                Report::from_forget(result)
            }
            Order::Check { address, carries } => {
                let outcome = check(&service, &online, &board, address, carries);
                log!("{}", outcome.to_log_line());
                Report::from_check(outcome)
            }
            Order::Status { address, stem, is_console } => {
                let result = status(&service, &notes, &online, &board, address, &stem);
                if let Err(reason) = &result {
                    log!("{}", speakr::to_status_failed_line(&stem, reason));
                }
                Report::from_status(result, is_console)
            }
        };
        board.lock().add_report(report);
        board.raise();
    }
}

/// The main loop's handle of the Speakr check's thread.
pub struct Check {
    board: Arc<Board<State>>,
}

impl Check {
    /// Starts the thread, which keeps the token and checks the service through `online`.
    pub fn start(service: Handle, notes: Data, online: Online) -> io::Result<Check> {
        let board = Arc::new(Board::new(State::default())?);
        let worker = Arc::clone(&board);
        thread::Builder::new().name("speakr".into()).spawn(move || work(service, notes, online, worker))?;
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

    /// Takes whether the Speakr tunnel carries a request.
    pub fn set_speakr_carries(&self, carries: bool) {
        let mut state = self.board.lock();
        if state.does_speakr_carry() != carries {
            state.set_speakr_carries(carries);
            self.board.notify();
        }
    }

    /// True while no order waits and none is being done.
    pub fn is_off(&self) -> bool {
        self.board.lock().is_off()
    }

    /// True while a check or a status waits for the Speakr tunnel.
    pub fn wants_tunnel(&self) -> bool {
        self.board.lock().wants_tunnel()
    }

    /// Queues the status of each note due to be asked, as the shown list, the service and the clock say.
    pub fn ask_due<'a>(
        &self,
        notes: impl IntoIterator<Item = (&'a str, Option<&'a speakr::Kept>)>,
        is_shown: bool,
        address: Option<SocketAddrV4>,
        has_token: bool,
        now: Duration,
    ) {
        let mut state = self.board.lock();
        if state.order_statuses(notes, is_shown, address, has_token, now) {
            drop(state);
            self.board.notify();
        }
    }
}
