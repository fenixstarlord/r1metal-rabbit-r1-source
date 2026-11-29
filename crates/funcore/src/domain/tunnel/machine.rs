use super::state::{Answer, Order, Wishes};
use super::{
    NO_ADDRESS, Name, Standing, WAITING, to_forgotten_line, to_kept_line, to_refused_line, to_unfit_line,
    to_unfound_line, to_unraised_line, to_up_line,
};
use crate::domain::{ASK_AGAIN, FIND_AGAIN};
use crate::net::wireguard::config::Config;
use crate::net::wireguard::{self, Crypto, Peer};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::time::Duration;

/// What the tunnel's thread does next, one effect each.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Step {
    // Holds the network, and waits for it; `Machine::take_hold` takes what came of it.
    Hold,
    // Lets go of the hold.
    Release,
    // Watches for the end of the stay held; `Machine::take_down` takes it.
    Watch,
    // Has a thread beside the tunnel look the peer's name up; its `Answer` comes with the wishes.
    Resolve(String),
    // Opens the tunnel's socket toward the first of these addresses that the stay reaches; `Machine::take_connected` takes what came of it.
    Connect(Vec<SocketAddr>),
    // Closes the tunnel's socket.
    Disconnect,
    // Makes the interface, gives it the config's `address` and `mtu` bytes, raises it and routes the service's address over it; `Machine::take_raised` takes what came of it.
    Raise { address: Ipv4Addr, mtu: usize, service: Ipv4Addr },
    // Lets the interface go, also where its raise failed before it stood.
    Lower,
    // A datagram for the tunnel's peer.
    ToPeer(Vec<u8>),
    // A packet out of the tunnel, for the interface.
    ToOwn(Vec<u8>),
    // Writes the config's file, its text `Config::to_text`; `Machine::take_kept` takes what came of it.
    Keep(Config),
    // Removes the config's file; `Machine::take_forgotten` takes what came of it.
    Forget,
    Log(String),
    // Waits for news, that long at the most.
    Wait(Option<Duration>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hold {
    None,
    Asked,
    Held,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    // Nothing stands, or what stood was let go.
    Off,
    // Held, and the chain from the peer's address to the interface is to begin.
    Holding,
    // The stay's connection carries too little for the config, or the library gives no key.
    Unfit,
    Finding,
    Connecting,
    Raising,
    // The socket and the interface stand; the peer's session may not.
    Ready,
    // A lookup, a connection or a raise came to nothing at that time.
    Failed(Duration),
}

/// The tunnel: what it is asked for, the config, the stay it is open in, the peer and its waiting packets.
pub struct Machine {
    name: Name,
    config: Option<Config>,
    keeping: VecDeque<Config>,
    stored: Option<Result<(), String>>,
    service: Option<Ipv4Addr>,
    hold: Hold,
    refused: Option<Duration>,
    stay: Option<u64>,
    stay_mtu: usize,
    stage: Stage,
    mtu: usize,
    has_socket: bool,
    is_raised: bool,
    peer: Option<Peer>,
    waiting: VecDeque<Vec<u8>>,
    asked_at: Option<Duration>,
    logged: Option<Standing>,
    steps: VecDeque<Step>,
}

impl Machine {
    /// A tunnel of that name, with the config a run before kept.
    pub fn new(name: Name, config: Option<Config>) -> Machine {
        Machine {
            name,
            config,
            keeping: VecDeque::new(),
            stored: None,
            service: None,
            hold: Hold::None,
            refused: None,
            stay: None,
            stay_mtu: 0,
            stage: Stage::Off,
            mtu: 0,
            has_socket: false,
            is_raised: false,
            peer: None,
            waiting: VecDeque::new(),
            asked_at: None,
            logged: None,
            steps: VecDeque::new(),
        }
    }

    fn log(&mut self, line: impl Into<String>) {
        self.steps.push_back(Step::Log(line.into()));
    }

    fn is_open(&self) -> bool {
        self.service.is_some() && self.config.is_some()
    }

    // True while a config is kept.
    pub(super) const fn has_config(&self) -> bool {
        self.config.is_some()
    }

    // True while a stay is held or asked for.
    pub(super) const fn is_serving(&self) -> bool {
        !matches!(self.hold, Hold::None)
    }

    // Takes what keeping a config came to.
    pub(super) const fn take_stored(&mut self) -> Option<Result<(), String>> {
        self.stored.take()
    }

    // How the tunnel stands at `now`.
    pub(super) fn standing(&self, now: Duration) -> Standing {
        if self.service.is_none() {
            return Standing::Off;
        }
        if self.config.is_none() {
            return Standing::Unset;
        }
        match self.stage {
            Stage::Ready if self.peer.as_ref().is_some_and(|peer| peer.is_up(now)) => Standing::Up,
            Stage::Ready => Standing::Shut,
            _ => Standing::Joining,
        }
    }

    fn drop_link(&mut self) {
        if self.has_socket {
            self.steps.push_back(Step::Disconnect);
            self.has_socket = false;
        }
        if self.is_raised {
            self.steps.push_back(Step::Lower);
            self.is_raised = false;
        }
        (self.peer, self.stage) = (None, Stage::Off);
    }

    fn close(&mut self) {
        self.drop_link();
        self.waiting.clear();
    }

    fn fail(&mut self, now: Duration, line: String) {
        self.drop_link();
        self.stage = Stage::Failed(now);
        self.log(line);
    }

    fn find_endpoint(&mut self) {
        let Some(config) = self.config.as_ref() else {
            return;
        };
        let endpoint = &config.endpoint;
        match endpoint.to_address() {
            Some(address) => {
                self.stage = Stage::Connecting;
                self.steps.push_back(Step::Connect(vec![address]));
            }
            None => {
                self.stage = Stage::Finding;
                self.steps.push_back(Step::Resolve(endpoint.host.clone()));
            }
        }
    }

    fn begin_chain(&mut self, crypto: &impl Crypto) {
        let (Some(config), mtu) = (self.config.as_ref(), self.stay_mtu) else {
            self.stage = Stage::Off;
            return;
        };
        let made = config.mtu_within(mtu).and_then(|mtu| Some((mtu, config.to_keys(crypto)?)));
        let Some((mtu, keys)) = made else {
            self.stage = Stage::Unfit;
            return self.log(to_unfit_line(self.name));
        };
        self.mtu = mtu;
        self.peer = Some(Peer::new(keys, config.keepalive(), mtu));
        (self.has_socket, self.is_raised) = (false, false);
        self.find_endpoint();
    }

    fn run_peer(&mut self, steps: Vec<wireguard::Step>, now: Duration) {
        for step in steps {
            match step {
                wireguard::Step::Send(datagram) => self.steps.push_back(Step::ToPeer(datagram)),
                wireguard::Step::Deliver(packet) => self.steps.push_back(Step::ToOwn(packet)),
                wireguard::Step::Lost => {
                    self.drop_link();
                    self.stage = Stage::Failed(now);
                    return;
                }
            }
        }
    }

    fn flush(&mut self, crypto: &impl Crypto, now: Duration, utc: Duration) {
        let is_up = self.stage == Stage::Ready && self.peer.as_ref().is_some_and(|peer| peer.is_up(now));
        if !is_up {
            return;
        }
        while let Some(packet) = self.waiting.pop_front() {
            let steps = self.peer.as_mut().map(|peer| peer.send(crypto, &packet, now, utc)).unwrap_or_default();
            self.run_peer(steps, now);
        }
    }

    // Brings what is held and tunnelled to what is wished, and tells the log where the tunnel's standing changed.
    fn settle(&mut self, crypto: &impl Crypto, now: Duration) {
        if self.is_open() {
            if self.hold == Hold::None {
                let may_ask = self.refused.is_none_or(|at| now.saturating_sub(at) >= ASK_AGAIN);
                if may_ask {
                    self.hold = Hold::Asked;
                    self.asked_at = Some(now);
                    self.steps.push_back(Step::Hold);
                }
            }
            if self.hold == Hold::Held && self.stay.is_some() {
                match self.stage {
                    Stage::Holding => self.begin_chain(crypto),
                    Stage::Failed(at) if now.saturating_sub(at) >= FIND_AGAIN => self.begin_chain(crypto),
                    _ => {}
                }
            }
        } else {
            if self.hold == Hold::Held {
                self.hold = Hold::None;
                self.steps.push_back(Step::Release);
            }
            self.close();
        }
        let standing = self.standing(now);
        if self.logged.replace(standing) != Some(standing) {
            self.log(standing.to_log_line(self.name));
            if standing == Standing::Up
                && let Some(at) = self.asked_at.take()
            {
                self.log(to_up_line(self.name, now.saturating_sub(at)));
            }
        }
    }

    /// Takes what the main loop asks, the orders it handed over and what the threads beside the tunnel found.
    pub fn take_wishes(&mut self, crypto: &impl Crypto, wishes: Wishes, now: Duration) {
        if self.service != wishes.service {
            self.service = wishes.service;
            self.refused = None;
            self.close();
            self.stage = if self.is_open() { Stage::Holding } else { Stage::Off };
        }
        for order in wishes.orders {
            match order {
                Order::Keep(config) => {
                    self.steps.push_back(Step::Keep(config.clone()));
                    self.keeping.push_back(config);
                }
                Order::Forget => self.steps.push_back(Step::Forget),
            }
        }
        for answer in wishes.answers {
            match answer {
                Answer::Endpoint(stay, found) => self.take_endpoint(stay, found, now),
            }
        }
        self.settle(crypto, now);
    }

    fn is_of_stay(&self, number: u64) -> bool {
        self.stay == Some(number)
    }

    fn take_endpoint(&mut self, stay: u64, found: Result<Vec<IpAddr>, String>, now: Duration) {
        if !self.is_of_stay(stay) || self.stage != Stage::Finding {
            return;
        }
        let port = self.config.as_ref().map_or(0, |config| config.endpoint.port);
        let found =
            found.and_then(|addresses| if addresses.is_empty() { Err(NO_ADDRESS.into()) } else { Ok(addresses) });
        match found {
            Ok(addresses) => {
                self.stage = Stage::Connecting;
                let ends = addresses.into_iter().map(|address| SocketAddr::new(address, port)).collect();
                self.steps.push_back(Step::Connect(ends));
            }
            Err(reason) => self.fail(now, to_unfound_line(self.name, &reason)),
        }
    }

    /// Takes what writing the config's file came to.
    pub fn take_kept(&mut self, crypto: &impl Crypto, result: Result<(), String>, now: Duration) {
        let Some(config) = self.keeping.pop_front() else {
            return;
        };
        if result.is_ok() {
            self.config = Some(config);
            self.close();
            self.stage = if self.is_open() { Stage::Holding } else { Stage::Off };
            self.log(to_kept_line(self.name));
        }
        self.stored = Some(result);
        self.settle(crypto, now);
    }

    /// Takes whether the config's file is gone.
    pub fn take_forgotten(&mut self, crypto: &impl Crypto, is_gone: bool, now: Duration) {
        if is_gone {
            self.config = None;
            self.close();
            self.log(to_forgotten_line(self.name));
        }
        self.settle(crypto, now);
    }

    /// Takes what holding the network came to: the stay's number and the bytes its interface carries, or why there is none.
    pub fn take_hold(&mut self, crypto: &impl Crypto, held: Result<(u64, usize), String>, now: Duration) {
        match held {
            Ok((number, mtu)) => {
                self.refused = None;
                if self.is_open() {
                    self.hold = Hold::Held;
                    self.stay = Some(number);
                    self.stay_mtu = mtu;
                    self.stage = Stage::Holding;
                    self.steps.push_back(Step::Watch);
                } else {
                    self.hold = Hold::None;
                    self.steps.push_back(Step::Release);
                }
            }
            Err(reason) => {
                self.hold = Hold::None;
                if self.is_open() {
                    self.refused = Some(now);
                    self.log(to_refused_line(self.name, &reason));
                }
            }
        }
        self.settle(crypto, now);
    }

    /// Takes the end of the stay.
    pub fn take_down(&mut self, crypto: &impl Crypto, now: Duration) {
        self.close();
        self.stay = None;
        if self.hold == Hold::Held {
            self.hold = Hold::None;
            self.steps.push_back(Step::Release);
        }
        self.refused = None;
        self.asked_at = None;
        self.stage = if self.is_open() { Stage::Holding } else { Stage::Off };
        self.settle(crypto, now);
    }

    /// Takes what opening the tunnel's socket came to.
    pub fn take_connected(&mut self, crypto: &impl Crypto, result: Result<(), String>, now: Duration) {
        if self.stage != Stage::Connecting {
            return;
        }
        match result {
            Ok(()) => {
                let Some(config) = self.config.as_ref() else {
                    return;
                };
                let Some(service) = self.service else {
                    return;
                };
                self.has_socket = true;
                self.is_raised = true;
                self.stage = Stage::Raising;
                self.steps.push_back(Step::Raise { address: config.address, mtu: self.mtu, service });
            }
            Err(reason) => self.fail(now, to_unfound_line(self.name, &reason)),
        }
        self.settle(crypto, now);
    }

    /// Takes what making and raising the interface came to.
    pub fn take_raised(&mut self, crypto: &impl Crypto, result: Result<(), String>, now: Duration) {
        if self.stage != Stage::Raising {
            return;
        }
        match result {
            Ok(()) => self.stage = Stage::Ready,
            Err(reason) => self.fail(now, to_unraised_line(self.name, &reason)),
        }
        self.settle(crypto, now);
    }

    /// Takes a packet the kernel routed into the interface.
    pub fn take_packet(&mut self, crypto: &impl Crypto, packet: &[u8], now: Duration, utc: Duration) {
        if self.stage != Stage::Ready {
            return;
        }
        let is_up = self.peer.as_ref().is_some_and(|peer| peer.is_up(now));
        if is_up {
            let steps = self.peer.as_mut().map(|peer| peer.send(crypto, packet, now, utc)).unwrap_or_default();
            self.run_peer(steps, now);
        } else {
            if self.waiting.len() >= WAITING {
                self.waiting.pop_front();
            }
            self.waiting.push_back(packet.to_vec());
            let steps = self.peer.as_mut().map(|peer| peer.begin(crypto, now, utc)).unwrap_or_default();
            self.run_peer(steps, now);
        }
    }

    /// Takes a datagram the tunnel's peer sent.
    pub fn take_datagram(&mut self, crypto: &impl Crypto, datagram: &[u8], now: Duration, utc: Duration) {
        if self.stage != Stage::Ready {
            return;
        }
        let steps = self.peer.as_mut().map(|peer| peer.take(crypto, datagram, now, utc)).unwrap_or_default();
        self.run_peer(steps, now);
        self.flush(crypto, now, utc);
        self.settle(crypto, now);
    }

    fn tick(&mut self, crypto: &impl Crypto, now: Duration, utc: Duration) {
        if self.stage == Stage::Ready {
            let steps = self.peer.as_mut().map(|peer| peer.tick(crypto, now, utc)).unwrap_or_default();
            self.run_peer(steps, now);
            if self.stage == Stage::Ready && self.peer.as_ref().is_none_or(|peer| !peer.is_up(now)) {
                let steps = self.peer.as_mut().map(|peer| peer.begin(crypto, now, utc)).unwrap_or_default();
                self.run_peer(steps, now);
            }
            self.flush(crypto, now, utc);
        }
        self.settle(crypto, now);
    }

    fn next_wait(&self, now: Duration) -> Option<Duration> {
        let ask = self.refused.filter(|_| self.hold == Hold::None && self.is_open()).map(|at| at + ASK_AGAIN);
        let failed = match self.stage {
            Stage::Failed(at) => Some(at + FIND_AGAIN),
            _ => None,
        };
        let peer = self
            .peer
            .as_ref()
            .filter(|_| self.stage == Stage::Ready)
            .and_then(|peer| peer.next_wait(now).map(|wait| now.saturating_add(wait)));
        [ask, failed, peer].into_iter().flatten().min().map(|due| due.saturating_sub(now))
    }

    /// The thread's next step at `now`, the clock at `utc`: what is due is done first, and the wait comes last.
    pub fn next(&mut self, crypto: &impl Crypto, now: Duration, utc: Duration) -> Step {
        if self.steps.is_empty() {
            self.tick(crypto, now, utc);
        }
        self.steps.pop_front().unwrap_or_else(|| Step::Wait(self.next_wait(now)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::X25519;
    use crate::net::wireguard::config::tests::TEXT;
    use crate::net::wireguard::tests::{FarSide, Toy};
    use alloc::vec::Vec;

    const UTC: Duration = Duration::from_secs(1_800_000_000);
    const SERVICE: Ipv4Addr = Ipv4Addr::new(10, 2, 0, 5);
    const STAY: u64 = 7;
    const OUTER_MTU: usize = 1500;
    const MTU: usize = 1300;

    fn second(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    // The config's peer key must be what the far side's private key in `wireguard::tests::pair` comes to.
    fn config_to(host: &str) -> Config {
        let public = crate::base::code::base64(&Toy::default().public_of(&[0x22; 32]).unwrap());
        let text =
            TEXT.replace("IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI=", &public).replace("vpn.example.org", host);
        Config::parse(&text).unwrap()
    }

    fn addressed() -> Config {
        config_to("203.0.113.5")
    }

    fn replaced(host: &str) -> Config {
        config_to(host)
    }

    fn packet(marker: u8) -> Vec<u8> {
        let mut packet = alloc::vec![marker];
        packet.resize(20, b'x');
        packet
    }

    fn wishes(service: Option<Ipv4Addr>) -> Wishes {
        Wishes { service, ..Wishes::default() }
    }

    // The steps up to the next wait, the log's lines left out.
    fn drain(machine: &mut Machine, crypto: &Toy, now: Duration) -> Vec<Step> {
        let mut steps = Vec::new();
        loop {
            match machine.next(crypto, now, UTC + now) {
                Step::Wait(_) => return steps,
                Step::Log(_) => {}
                step => steps.push(step),
            }
        }
    }

    // A tunnel held and its socket opened, and the handshake's message away.
    fn raising(crypto: &Toy, config: Config) -> (Machine, FarSide) {
        let mut machine = Machine::new(Name::Hermes, Some(config));
        let far = FarSide::new(crypto);
        machine.take_wishes(crypto, wishes(Some(SERVICE)), second(1));
        assert_eq!(drain(&mut machine, crypto, second(1)), [Step::Hold]);
        machine.take_hold(crypto, Ok((STAY, OUTER_MTU)), second(1));
        let steps = drain(&mut machine, crypto, second(1));
        assert!(matches!(&steps[..], [Step::Watch, Step::Connect(_)]), "{steps:?}");
        machine.take_connected(crypto, Ok(()), second(1));
        let steps = drain(&mut machine, crypto, second(1));
        assert!(matches!(&steps[..], [Step::Raise { .. }]), "{steps:?}");
        machine.take_raised(crypto, Ok(()), second(1));
        (machine, far)
    }

    // A tunnel up: its session stands after `raising` and the far side's answer.
    fn up(crypto: &Toy, config: Config) -> (Machine, FarSide) {
        let (mut machine, mut far) = raising(crypto, config);
        let steps = drain(&mut machine, crypto, second(1));
        let [Step::ToPeer(handshake)] = &steps[..] else { panic!("not one handshake: {steps:?}") };
        let answer = far.answer(crypto, handshake).expect("the far side answers");
        machine.take_datagram(crypto, &answer, second(1), UTC + second(1));
        let steps = drain(&mut machine, crypto, second(1));
        let [Step::ToPeer(alive)] = &steps[..] else { panic!("not one word: {steps:?}") };
        assert!(far.open(crypto, alive).expect("under the session").is_empty());
        assert_eq!(machine.standing(second(1)), Standing::Up);
        (machine, far)
    }

    #[test]
    fn comes_up_in_order() {
        let (crypto, config) = (Toy::default(), addressed());
        let mut machine = Machine::new(Name::Hermes, Some(config.clone()));
        let mut far = FarSide::new(&crypto);
        machine.take_wishes(&crypto, wishes(Some(SERVICE)), second(1));
        assert_eq!(drain(&mut machine, &crypto, second(1)), [Step::Hold], "the network held");
        assert_eq!(machine.standing(second(1)), Standing::Joining);
        machine.take_hold(&crypto, Ok((STAY, OUTER_MTU)), second(1));
        assert_eq!(
            drain(&mut machine, &crypto, second(1)),
            [Step::Watch, Step::Connect(vec!["203.0.113.5:51820".parse().unwrap()])],
            "the stay's end watched and the socket opened"
        );
        machine.take_connected(&crypto, Ok(()), second(1));
        assert_eq!(
            drain(&mut machine, &crypto, second(1)),
            [Step::Raise { address: config.address, mtu: MTU, service: SERVICE }],
            "the interface made, addressed, raised and routed"
        );
        machine.take_raised(&crypto, Ok(()), second(1));
        let steps = drain(&mut machine, &crypto, second(1));
        let [Step::ToPeer(handshake)] = &steps[..] else { panic!("not one handshake: {steps:?}") };
        assert_eq!(handshake.len(), 148, "the handshake begun at once");
        assert_eq!(machine.standing(second(1)), Standing::Shut, "no session yet");
        let answer = far.answer(&crypto, handshake).expect("the far side answers");
        machine.take_datagram(&crypto, &answer, second(1), UTC + second(1));
        let steps = drain(&mut machine, &crypto, second(1));
        let [Step::ToPeer(alive)] = &steps[..] else { panic!("not one word: {steps:?}") };
        assert!(far.open(&crypto, alive).expect("under the session").is_empty());
        assert_eq!(machine.standing(second(1)), Standing::Up);
        machine.take_packet(&crypto, &packet(9), second(2), UTC + second(2));
        let steps = drain(&mut machine, &crypto, second(2));
        let [Step::ToPeer(data)] = &steps[..] else { panic!("not one packet: {steps:?}") };
        assert_eq!(far.open(&crypto, data).expect("under the session")[0], 9, "the packet goes under the session");
    }

    #[test]
    fn packet_waits_for_session() {
        let crypto = Toy::default();
        let (mut machine, mut far) = raising(&crypto, addressed());
        let steps = drain(&mut machine, &crypto, second(1));
        let [Step::ToPeer(handshake)] = &steps[..] else { panic!("not one handshake: {steps:?}") };
        machine.take_packet(&crypto, &packet(3), second(1), UTC + second(1));
        assert_eq!(drain(&mut machine, &crypto, second(1)), [], "no session: the packet waits");
        let answer = far.answer(&crypto, handshake).expect("the far side answers");
        machine.take_datagram(&crypto, &answer, second(1), UTC + second(1));
        let steps = drain(&mut machine, &crypto, second(1));
        let [Step::ToPeer(alive), Step::ToPeer(data)] = &steps[..] else { panic!("not two words: {steps:?}") };
        assert!(far.open(&crypto, alive).expect("under the session").is_empty());
        assert_eq!(
            far.open(&crypto, data).expect("under the session")[0],
            3,
            "the waiting packet goes once the session stands"
        );
    }

    #[test]
    fn waiting_keeps_sixteen() {
        let crypto = Toy::default();
        let (mut machine, mut far) = raising(&crypto, addressed());
        let steps = drain(&mut machine, &crypto, second(1));
        let [Step::ToPeer(handshake)] = &steps[..] else { panic!("not one handshake: {steps:?}") };
        for marker in 0..17 {
            machine.take_packet(&crypto, &packet(marker), second(1), UTC + second(1));
        }
        let answer = far.answer(&crypto, handshake).expect("the far side answers");
        machine.take_datagram(&crypto, &answer, second(1), UTC + second(1));
        let steps = drain(&mut machine, &crypto, second(1));
        let mut messages = steps.iter().filter_map(|step| match step {
            Step::ToPeer(message) => Some(message),
            _ => None,
        });
        let alive = messages.next().expect("the session's first word");
        assert!(far.open(&crypto, alive).expect("under the session").is_empty());
        let sent: Vec<u8> = messages.map(|message| far.open(&crypto, message).expect("under the session")[0]).collect();
        assert_eq!(sent, (1..17).collect::<Vec<u8>>(), "the oldest pushed out, and sixteen go");
    }

    #[test]
    fn session_ages_out_and_is_made_anew() {
        let crypto = Toy::default();
        let (mut machine, mut far) = up(&crypto, addressed());
        let steps = drain(&mut machine, &crypto, second(181));
        let [Step::ToPeer(handshake)] = &steps[..] else { panic!("not one handshake: {steps:?}") };
        assert_eq!(handshake.len(), 148, "three minutes on, a handshake begins by itself");
        let answer = far.answer(&crypto, handshake).expect("the far side answers");
        machine.take_datagram(&crypto, &answer, second(181), UTC + second(181));
        let steps = drain(&mut machine, &crypto, second(181));
        let [Step::ToPeer(alive)] = &steps[..] else { panic!("not one word: {steps:?}") };
        assert!(far.open(&crypto, alive).expect("under the session").is_empty());
        assert_eq!(machine.standing(second(181)), Standing::Up);
    }

    #[test]
    fn packet_waits_after_the_session_aged() {
        let crypto = Toy::default();
        let (mut machine, mut far) = up(&crypto, addressed());
        machine.take_packet(&crypto, &packet(4), second(181), UTC + second(181));
        let steps = drain(&mut machine, &crypto, second(181));
        let [Step::ToPeer(handshake)] = &steps[..] else { panic!("not one handshake: {steps:?}") };
        let answer = far.answer(&crypto, handshake).expect("the far side answers");
        machine.take_datagram(&crypto, &answer, second(181), UTC + second(181));
        let steps = drain(&mut machine, &crypto, second(181));
        let [Step::ToPeer(alive), Step::ToPeer(data)] = &steps[..] else { panic!("not two words: {steps:?}") };
        assert!(far.open(&crypto, alive).expect("under the session").is_empty());
        assert_eq!(
            far.open(&crypto, data).expect("under the session")[0],
            4,
            "the packet goes once the session stands"
        );
    }

    #[test]
    fn not_wanted_lets_everything_go() {
        let crypto = Toy::default();
        let (mut machine, _) = up(&crypto, addressed());
        machine.take_wishes(&crypto, Wishes::default(), second(2));
        assert_eq!(
            drain(&mut machine, &crypto, second(2)),
            [Step::Disconnect, Step::Lower, Step::Release],
            "the socket, the interface and the hold let go"
        );
        assert_eq!(machine.standing(second(2)), Standing::Off);
        assert!(!machine.is_serving());
        let mut state = super::super::State::default();
        state.note(&mut machine, second(2));
        assert!(state.is_off(), "nothing is held, asked for or waited");
    }

    #[test]
    fn no_config_stands_unset() {
        let crypto = Toy::default();
        let mut machine = Machine::new(Name::Hermes, None);
        machine.take_wishes(&crypto, wishes(Some(SERVICE)), second(1));
        assert_eq!(drain(&mut machine, &crypto, second(1)), [], "nothing is held without a config");
        assert_eq!(machine.standing(second(1)), Standing::Unset);
        assert!(!machine.is_serving());
    }

    #[test]
    fn refused_hold_asked_again_after_the_wait() {
        let crypto = Toy::default();
        let mut machine = Machine::new(Name::Hermes, Some(addressed()));
        machine.take_wishes(&crypto, wishes(Some(SERVICE)), second(1));
        assert_eq!(drain(&mut machine, &crypto, second(1)), [Step::Hold]);
        machine.take_hold(&crypto, Err("the network is not there".into()), second(2));
        assert_eq!(
            machine.next(&crypto, second(2), UTC + second(2)),
            Step::Log("tunnel hermes: no stay in the network: the network is not there".into()),
            "why, once"
        );
        assert_eq!(machine.next(&crypto, second(2), UTC + second(2)), Step::Wait(Some(second(4))));
        assert_eq!(machine.next(&crypto, second(5), UTC + second(5)), Step::Wait(Some(second(1))));
        assert_eq!(
            machine.next(&crypto, second(6), UTC + second(6)),
            Step::Hold,
            "four seconds after the refusal, the network is asked for again"
        );
    }

    #[test]
    fn stay_end_lowers_releases_and_holds_anew() {
        let crypto = Toy::default();
        let (mut machine, _) = up(&crypto, addressed());
        machine.take_down(&crypto, second(2));
        assert_eq!(
            drain(&mut machine, &crypto, second(2)),
            [Step::Disconnect, Step::Lower, Step::Release, Step::Hold],
            "what stood let go, the hold released, and the network held anew while still open"
        );
        assert_eq!(machine.standing(second(2)), Standing::Joining);
        machine.take_hold(&crypto, Ok((8, OUTER_MTU)), second(2));
        let steps = drain(&mut machine, &crypto, second(2));
        assert!(matches!(&steps[..], [Step::Watch, Step::Connect(_)]), "{steps:?}");
    }

    #[test]
    fn lost_looks_the_peer_up_anew() {
        let crypto = Toy::default();
        let mut machine = Machine::new(Name::Hermes, Some(config_to("vpn.example.org")));
        machine.take_wishes(&crypto, wishes(Some(SERVICE)), second(1));
        assert_eq!(drain(&mut machine, &crypto, second(1)), [Step::Hold]);
        machine.take_hold(&crypto, Ok((STAY, OUTER_MTU)), second(1));
        assert_eq!(
            drain(&mut machine, &crypto, second(1)),
            [Step::Watch, Step::Resolve("vpn.example.org".into())],
            "a peer told by its name is looked up"
        );
        let found = Answer::Endpoint(STAY, Ok(vec![IpAddr::from([203, 0, 113, 5])]));
        machine.take_wishes(
            &crypto,
            Wishes { service: Some(SERVICE), answers: vec![found], ..Wishes::default() },
            second(1),
        );
        assert_eq!(
            drain(&mut machine, &crypto, second(1)),
            [Step::Connect(vec!["203.0.113.5:51820".parse().unwrap()])]
        );
        machine.take_connected(&crypto, Ok(()), second(1));
        drain(&mut machine, &crypto, second(1));
        machine.take_raised(&crypto, Ok(()), second(1));
        drain(&mut machine, &crypto, second(1));
        assert_eq!(
            drain(&mut machine, &crypto, second(91)),
            [Step::Disconnect, Step::Lower],
            "no handshake answered for ninety seconds: the socket and the interface let go"
        );
        assert_eq!(machine.standing(second(91)), Standing::Joining);
        assert_eq!(
            drain(&mut machine, &crypto, second(96)),
            [Step::Resolve("vpn.example.org".into())],
            "five seconds on, the peer's name is looked up anew"
        );
    }

    #[test]
    fn config_kept_replaces_the_tunnel() {
        let crypto = Toy::default();
        let (mut machine, _) = up(&crypto, addressed());
        let replacement = replaced("198.51.100.9");
        machine.take_wishes(
            &crypto,
            Wishes { service: Some(SERVICE), orders: vec![Order::Keep(replacement.clone())], ..Wishes::default() },
            second(2),
        );
        assert_eq!(drain(&mut machine, &crypto, second(2)), [Step::Keep(replacement)]);
        machine.take_kept(&crypto, Ok(()), second(2));
        assert_eq!(
            drain(&mut machine, &crypto, second(2)),
            [Step::Disconnect, Step::Lower, Step::Connect(vec!["198.51.100.9:51820".parse().unwrap()])],
            "the socket, the interface and the peer made anew with the config"
        );
        assert!(machine.has_config());
    }

    #[test]
    fn forgotten_config_stands_unset() {
        let crypto = Toy::default();
        let (mut machine, _) = up(&crypto, addressed());
        machine.take_wishes(
            &crypto,
            Wishes { service: Some(SERVICE), orders: vec![Order::Forget], ..Wishes::default() },
            second(2),
        );
        assert_eq!(drain(&mut machine, &crypto, second(2)), [Step::Forget]);
        machine.take_forgotten(&crypto, true, second(2));
        assert_eq!(
            drain(&mut machine, &crypto, second(2)),
            [Step::Disconnect, Step::Lower, Step::Release],
            "everything let go, the hold too"
        );
        assert_eq!(machine.standing(second(2)), Standing::Unset);
        assert!(!machine.has_config() && !machine.is_serving());
    }

    #[test]
    fn interface_not_raised_tried_again() {
        let crypto = Toy::default();
        let mut machine = Machine::new(Name::Hermes, Some(addressed()));
        machine.take_wishes(&crypto, wishes(Some(SERVICE)), second(1));
        drain(&mut machine, &crypto, second(1));
        machine.take_hold(&crypto, Ok((STAY, OUTER_MTU)), second(1));
        drain(&mut machine, &crypto, second(1));
        machine.take_connected(&crypto, Ok(()), second(1));
        drain(&mut machine, &crypto, second(1));
        machine.take_raised(&crypto, Err("no room for a device".into()), second(1));
        assert_eq!(drain(&mut machine, &crypto, second(1)), [Step::Disconnect, Step::Lower], "what stood let go");
        assert_eq!(
            drain(&mut machine, &crypto, second(6)),
            [Step::Connect(vec!["203.0.113.5:51820".parse().unwrap()])],
            "five seconds on, the socket is opened anew"
        );
        assert_eq!(machine.standing(second(6)), Standing::Joining);
    }
}
