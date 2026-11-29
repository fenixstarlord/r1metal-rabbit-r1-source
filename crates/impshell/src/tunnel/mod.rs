//! The device's own tunnels: one TUN interface and one WireGuard peer per tunnel, carrying the device's traffic to that tunnel's service while it is wished.

use crate::crypto::Library;
use crate::log;
use crate::net::{dial, names};
use crate::storage::Data;
use crate::sync::Board;
use crate::sys::{Epoll, Wake, clocks, drain, iface, send};
use crate::wifi::radio::{Hold, NetworkDown, Online};
use r1_funcore::domain::tunnel::{self, Answer, DIRECTORY, Machine, Name, Order, Report, State, Step};
use r1_funcore::net::ipv6::OFF_WRITES;
use r1_funcore::net::wireguard::config::Config;
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const NUDGE: u64 = 0;
const TUN: u64 = 1;
const PEER: u64 = 2;
const DOWN: u64 = 3;

struct Shared {
    board: Board<State>,
    nudge: Wake,
}

impl Shared {
    fn post(&self, answer: Answer) {
        self.board.lock().add_answer(answer);
        self.nudge.raise();
    }
}

fn read_config(data: &Data, name: Name) -> Option<Config> {
    let text = data
        .text(DIRECTORY, name.to_file_name())
        .inspect_err(|e| log!("{}: reading the kept config: {e}", name.to_tag()))
        .ok()??;
    tunnel::read_kept(name, &text).inspect_err(|line| log!("{line}")).ok()
}

struct Worker<'a> {
    shared: &'a Arc<Shared>,
    data: &'a Data,
    online: &'a Online,
    epoll: Epoll,
    name: Name,
    interface: CString,
    tun: Option<File>,
    hold: Option<Hold>,
    down: Option<NetworkDown>,
    peer: Option<UdpSocket>,
}

impl Worker<'_> {
    fn unwatch(&mut self, fd: RawFd, name: &str) {
        if let Err(e) = self.epoll.remove(fd) {
            log!("{}: ending the watch of {name}: {e}", self.name.to_tag());
        }
    }

    fn watch_down(&mut self) {
        let down = self.hold.as_ref().map(|hold| hold.down().clone());
        if let Some(Err(e)) = down.as_ref().map(|down| self.epoll.add(down.fd(), DOWN)) {
            log!("{}: watching the stay's end: {e}", self.name.to_tag());
        }
        self.down = down;
    }

    // Lets go of the hold and of the watch of its stay's end, which stays readable once the stay has ended.
    fn release(&mut self) {
        if let Some(down) = self.down.take() {
            self.unwatch(down.fd(), "the stay's end");
        }
        self.hold = None;
    }

    fn disconnect(&mut self) {
        if let Some(peer) = self.peer.take() {
            self.unwatch(peer.as_raw_fd(), "the peer's socket");
        }
    }

    fn lower(&mut self) {
        if let Some(tun) = self.tun.take() {
            self.unwatch(tun.as_raw_fd(), "the interface");
        }
    }

    // Starts a thread beside the tunnel under a share of the hold, so that the stay stands while it works.
    fn spawn(&self, name: &str, work: impl FnOnce(&Arc<Shared>, &Hold) + Send + 'static) {
        let Some(hold) = self.hold.as_ref().map(Hold::share) else {
            return log!("{}: no stay for the thread {name}", self.name.to_tag());
        };
        let shared = Arc::clone(self.shared);
        if let Err(e) = thread::Builder::new().name(name.into()).spawn(move || work(&shared, &hold)) {
            log!("{}: the thread {name}: {e}", self.name.to_tag());
        }
    }

    fn raise(&mut self, address: Ipv4Addr, mtu: usize, service: Ipv4Addr) -> Result<(), String> {
        let (tag, interface) = (self.name.to_tag(), self.name.to_interface());
        let tun = iface::open_tun(&self.interface).map_err(|e| format!("opening {interface}: {e}"))?;
        self.epoll.add(tun.as_raw_fd(), TUN).map_err(|e| format!("watching {interface}: {e}"))?;
        self.tun = Some(tun);
        iface::write_ipv6(&self.interface, tag, &OFF_WRITES);
        iface::set_ipv4(&self.interface, address.octets(), [255; 4])
            .map_err(|e| format!("setting {interface}'s address: {e}"))?;
        iface::set_mtu(&self.interface, mtu as u32).map_err(|e| format!("setting {interface}'s MTU: {e}"))?;
        iface::index(&self.interface, true).map_err(|e| format!("raising {interface}: {e}"))?;
        iface::add_host_route(&self.interface, service.octets())
            .map_err(|e| format!("routing {service} over {interface}: {e}"))
    }

    fn take_ready(&self, machine: &mut Machine, token: u64) {
        let (now, utc) = clocks();
        match token {
            NUDGE => {
                self.shared.nudge.clear();
                let wishes = self.shared.board.lock().take_wishes();
                machine.take_wishes(&Library, wishes, now);
            }
            TUN => {
                let tun = self.tun.as_ref().map(AsRawFd::as_raw_fd);
                tun.into_iter().for_each(|tun| {
                    drain(tun, self.name.to_tag(), "the interface", |packet| {
                        machine.take_packet(&Library, packet, now, utc);
                    });
                });
            }
            PEER => {
                let peer = self.peer.as_ref().map(AsRawFd::as_raw_fd);
                peer.into_iter().for_each(|peer| {
                    drain(peer, self.name.to_tag(), "the peer's socket", |datagram| {
                        machine.take_datagram(&Library, datagram, now, utc);
                    });
                });
            }
            DOWN => machine.take_down(&Library, now),
            _ => {}
        }
    }

    fn wait(&mut self, machine: &mut Machine, limit: Option<Duration>) -> io::Result<()> {
        if self.shared.board.lock().note(machine, clocks().0) {
            self.shared.board.raise();
        }
        for token in self.epoll.wait(limit)? {
            self.take_ready(machine, token);
        }
        Ok(())
    }

    fn act(&mut self, machine: &mut Machine, step: Step) -> io::Result<()> {
        let now = clocks().0;
        match step {
            Step::Hold => {
                let held = match self.online.hold() {
                    Ok(hold) => {
                        let stay = hold.down().stay();
                        match CString::new(hold.down().interface())
                            .map_err(|e| e.to_string())
                            .and_then(|name| iface::mtu(&name).map_err(|e| e.to_string()))
                        {
                            Ok(mtu) => {
                                self.hold = Some(hold);
                                Ok((stay, mtu as usize))
                            }
                            Err(reason) => Err(reason),
                        }
                    }
                    Err(fault) => Err(fault.to_string()),
                };
                machine.take_hold(&Library, held, now);
            }
            Step::Release => self.release(),
            Step::Watch => self.watch_down(),
            Step::Resolve(host) => self.spawn("tunnel names", move |shared, hold| {
                let found = names::resolve_all(&[&host], hold.down()).swap_remove(0).map_err(|e| e.to_string());
                shared.post(Answer::Endpoint(hold.down().stay(), found));
            }),
            Step::Connect(addresses) => {
                self.disconnect();
                let connected = dial::open_datagrams_to(&addresses).and_then(|peer| {
                    self.epoll.add(peer.as_raw_fd(), PEER)?;
                    self.peer = Some(peer);
                    Ok(())
                });
                machine.take_connected(&Library, connected.map_err(|e| e.to_string()), now);
            }
            Step::Disconnect => self.disconnect(),
            Step::Raise { address, mtu, service } => {
                let raised = self.raise(address, mtu, service);
                machine.take_raised(&Library, raised, now);
            }
            Step::Lower => self.lower(),
            Step::ToPeer(datagram) => {
                let tag = self.name.to_tag();
                self.peer.iter().for_each(|peer| send(peer.as_raw_fd(), &datagram, tag, "the peer"));
            }
            Step::ToOwn(packet) => {
                let tag = self.name.to_tag();
                self.tun.iter().for_each(|tun| send(tun.as_raw_fd(), &packet, tag, "the interface"));
            }
            Step::Keep(config) => {
                let kept = self.data.put(DIRECTORY, self.name.to_file_name(), config.to_text().as_bytes());
                machine.take_kept(&Library, kept.map_err(|e| e.to_string()), now);
            }
            Step::Forget => {
                let forgotten = self.data.remove(DIRECTORY, self.name.to_file_name());
                if let Err(e) = &forgotten {
                    log!("{}: taking the config away: {e}", self.name.to_tag());
                }
                machine.take_forgotten(&Library, forgotten.is_ok(), now);
            }
            Step::Log(line) => log!("{line}"),
            Step::Wait(limit) => self.wait(machine, limit)?,
        }
        Ok(())
    }
}

fn work(shared: &Arc<Shared>, data: &Data, online: &Online, name: Name) -> io::Result<()> {
    let interface = CString::new(name.to_interface())?;
    let kept = data.wait_decided().then(|| read_config(data, name)).flatten();
    let mut machine = Machine::new(name, kept);
    let mut epoll = Epoll::new()?;
    epoll.add(shared.nudge.fd(), NUDGE)?;
    let mut worker =
        Worker { shared, data, online, epoll, name, interface, tun: None, hold: None, down: None, peer: None };
    loop {
        let (now, utc) = clocks();
        let step = machine.next(&Library, now, utc);
        worker.act(&mut machine, step)?;
    }
}

/// The main loop's handle of a tunnel's thread.
pub struct Tunnel {
    shared: Arc<Shared>,
}

impl Tunnel {
    /// Starts the thread, which keeps the tunnel's config on `data` and holds the network through `online`.
    pub fn start(name: Name, data: Data, online: Online) -> io::Result<Tunnel> {
        let shared = Arc::new(Shared { board: Board::new(State::default())?, nudge: Wake::new()? });
        let worker = Arc::clone(&shared);
        thread::Builder::new().name(name.to_tag().into()).spawn(move || {
            if let Err(e) = work(&worker, &data, &online, name) {
                log!("{}: the thread ends: {e}", name.to_tag());
            }
            worker.board.lock().end_thread();
            worker.board.raise();
        })?;
        Ok(Tunnel { shared })
    }

    /// Readable when the tunnel's report has news.
    pub fn fd(&self) -> RawFd {
        self.shared.board.fd()
    }

    /// Sets the service address the tunnel is wished for, or none where it is not wanted; the thread follows.
    pub fn want(&self, service: Option<Ipv4Addr>) {
        if self.shared.board.lock().want(service) {
            self.shared.nudge.raise();
        }
    }

    /// Hands the thread an order: a config to keep, or the kept one to forget.
    pub fn ask(&self, order: Order) {
        self.shared.board.lock().order(order);
        self.shared.nudge.raise();
    }

    /// Takes the thread's report.
    pub fn latest(&self) -> Report {
        self.shared.board.take(State::take_report)
    }

    /// True while no stay is held or asked for, and no order waits.
    pub fn is_off(&self) -> bool {
        self.shared.board.lock().is_off()
    }
}
