//! The Hermes service behind the device's own tunnel: the key it is asked with, and a check of the service and the key.

use crate::log;
use crate::net::dial;
use crate::storage::Data;
use crate::sync::Board;
use crate::wifi::radio::{NetworkDown, Online};
use r1_funcore::domain::hermes::{self, Machine, Order, Outcome, Report, State, Step};
use r1_funcore::domain::tunnel::Name;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, SocketAddrV4};
use std::os::fd::RawFd;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

fn read_key(data: &Data) -> io::Result<Option<String>> {
    let text = data.text(hermes::DIRECTORY, hermes::FILE)?;
    Ok(text.as_deref().and_then(hermes::parse_key).map(str::to_string))
}

// One request on a connection of its own through the tunnel, read as far as the head of its answer.
fn ask(address: SocketAddr, interface: &str, request: &[u8], down: &NetworkDown) -> io::Result<u16> {
    let mut wire = dial::connect_through(address, interface, down)?;
    wire.write_all(request)?;
    let mut answer = Vec::new();
    let mut chunk = [0u8; r1_funcore::codec::http::READ_BYTES];
    loop {
        match hermes::head_status(&answer) {
            hermes::HeadStatus::Status(status) => return Ok(status),
            hermes::HeadStatus::Malformed => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, hermes::NO_ANSWER));
            }
            hermes::HeadStatus::Incomplete => {}
        }
        let count = wire.read(&mut chunk)?;
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, hermes::NO_ANSWER));
        }
        answer.extend_from_slice(&chunk[..count]);
    }
}

fn check(online: &Online, data: &Data, address: SocketAddrV4, carries: bool) -> Outcome {
    let key = match read_key(data) {
        Ok(key) => key,
        Err(e) => {
            log!("hermes: reading the kept key: {e}");
            None
        }
    };
    let mut machine = Machine::new(address, key, carries);
    let interface = Name::Hermes.to_interface();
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
        match ask(SocketAddr::V4(address), interface, &request, hold.down()) {
            Ok(status) => machine.take_answer(status, started.elapsed()),
            Err(e) => machine.take_error(e.to_string()),
        }
    }
}

fn work(data: Data, online: Online, board: Arc<Board<State>>) {
    data.wait_decided();
    match read_key(&data) {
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
                let result = data
                    .put(hermes::DIRECTORY, hermes::FILE, hermes::to_file_text(&key).as_bytes())
                    .map_err(|e| e.to_string());
                match &result {
                    Ok(()) => log!("{}", hermes::to_kept_line()),
                    Err(reason) => log!("{}", hermes::to_keep_failed_line(reason)),
                }
                Report::from_keep(result)
            }
            Order::Forget => {
                let result = data.remove(hermes::DIRECTORY, hermes::FILE).map_err(|e| e.to_string());
                match &result {
                    Ok(()) => log!("{}", hermes::to_forgotten_line()),
                    Err(reason) => log!("{}", hermes::to_forget_failed_line(reason)),
                }
                Report::from_forget(result)
            }
            Order::Check { address, carries } => {
                let outcome = check(&online, &data, address, carries);
                log!("{}", outcome.to_log_line());
                Report::from_check(outcome)
            }
        };
        board.lock().add_report(report);
        board.raise();
    }
}

/// The main loop's handle of the Hermes service's thread.
pub struct Hermes {
    board: Arc<Board<State>>,
}

impl Hermes {
    /// Starts the thread, which keeps the key in `data` and checks the service through `online`.
    pub fn start(data: Data, online: Online) -> io::Result<Hermes> {
        let board = Arc::new(Board::new(State::default())?);
        let worker = Arc::clone(&board);
        thread::Builder::new().name("hermes".into()).spawn(move || work(data, online, worker))?;
        Ok(Hermes { board })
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
