use super::Standing;
use super::machine::Machine;
use crate::net::wireguard::config::Config;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;

/// An order to the tunnel's thread, done in order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Order {
    // Keeps a config in place of any before it.
    Keep(Config),
    Forget,
}

/// What a thread beside the tunnel found for the stay of that number.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Answer {
    // The addresses of the tunnel's peer, in the order to try them.
    Endpoint(u64, Result<Vec<IpAddr>, String>),
}

/// What the main loop hands the tunnel since it last looked.
#[derive(Default)]
pub struct Wishes {
    pub(super) service: Option<Ipv4Addr>,
    pub(super) orders: Vec<Order>,
    pub(super) answers: Vec<Answer>,
}

/// The tunnel's report.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    /// How the tunnel stands, where that changed.
    pub standing: Option<Standing>,
    /// Whether a config of the tunnel is kept, where that changed.
    pub has_config: Option<bool>,
    /// What keeping a config came to, with the reason it failed.
    pub store: Option<Result<(), String>>,
}

/// The state the tunnel's thread and the main loop share.
#[derive(Default)]
pub struct State {
    service: Option<Ipv4Addr>,
    orders: Vec<Order>,
    answers: Vec<Answer>,
    report: Report,
    standing: Option<Standing>,
    has_config: Option<bool>,
    is_serving: bool,
}

impl State {
    /// Sets the service address the tunnel is wished for, or none where it is not wanted; true where that is news for the thread.
    pub fn want(&mut self, service: Option<Ipv4Addr>) -> bool {
        let is_news = self.service != service;
        self.service = service;
        is_news
    }

    /// Queues an order.
    pub fn order(&mut self, order: Order) {
        self.orders.push(order);
    }

    /// Queues what a thread beside the tunnel found.
    pub fn add_answer(&mut self, answer: Answer) {
        self.answers.push(answer);
    }

    /// Takes what the tunnel is to follow.
    pub fn take_wishes(&mut self) -> Wishes {
        Wishes {
            service: self.service,
            orders: core::mem::take(&mut self.orders),
            answers: core::mem::take(&mut self.answers),
        }
    }

    /// Notes how the tunnel stands at `now`; true where that is news for the main loop.
    pub fn note(&mut self, machine: &mut Machine, now: Duration) -> bool {
        let (standing, has_config, store) = (machine.standing(now), machine.has_config(), machine.take_stored());
        let was_serving = core::mem::replace(&mut self.is_serving, machine.is_serving());
        let mut is_news = was_serving != self.is_serving || store.is_some();
        if self.standing.replace(standing) != Some(standing) {
            (self.report.standing, is_news) = (Some(standing), true);
        }
        if self.has_config.replace(has_config) != Some(has_config) {
            (self.report.has_config, is_news) = (Some(has_config), true);
        }
        self.report.store = store.or(self.report.store.take());
        is_news
    }

    /// Notes that the thread ended: the tunnel stands off from then on.
    pub fn end_thread(&mut self) {
        (self.is_serving, self.standing, self.report.standing) = (false, Some(Standing::Off), Some(Standing::Off));
    }

    /// Takes the report.
    pub fn take_report(&mut self) -> Report {
        core::mem::take(&mut self.report)
    }

    /// True while no stay is held or asked for, and no order waits.
    pub fn is_off(&self) -> bool {
        !self.is_serving && self.orders.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::tunnel::Name;
    use crate::net::wireguard::config::tests::config;
    use crate::net::wireguard::tests::Toy;

    const NOW: Duration = Duration::from_secs(9);

    const fn service() -> Ipv4Addr {
        Ipv4Addr::new(10, 2, 0, 5)
    }

    #[test]
    fn wishes_and_orders() {
        let mut state = State::default();
        assert!(!state.want(None), "as a new device has it");
        assert!(state.want(Some(service())) && !state.want(Some(service())) && state.want(None));
        state.order(Order::Keep(config()));
        state.order(Order::Forget);
        state.add_answer(Answer::Endpoint(3, Err("no such name".into())));
        assert!(!state.is_off(), "an order waits");
        let wishes = state.take_wishes();
        assert_eq!(wishes.service, None);
        assert_eq!(wishes.orders, [Order::Keep(config()), Order::Forget]);
        assert_eq!(wishes.answers, [Answer::Endpoint(3, Err("no such name".into()))]);
        let again = state.take_wishes();
        assert!(again.orders.is_empty() && again.answers.is_empty(), "orders and answers once");
        assert!(state.is_off());
    }

    #[test]
    fn report_of_changes() {
        let (crypto, mut state) = (Toy::default(), State::default());
        let mut machine = Machine::new(Name::Hermes, None);
        assert!(state.note(&mut machine, NOW), "how it stands at first is news");
        assert_eq!(state.take_report(), Report { standing: Some(Standing::Off), has_config: Some(false), store: None });
        assert!(!state.note(&mut machine, NOW) && state.take_report() == Report::default(), "told once");
        let wishes = Wishes { service: Some(service()), ..Wishes::default() };
        machine.take_wishes(&crypto, wishes, NOW);
        assert!(state.note(&mut machine, NOW), "a wish is news");
        assert_eq!(state.take_report().standing, Some(Standing::Unset));
        assert!(state.is_off(), "no config kept: nothing is held");
        let mut served = Machine::new(Name::Hermes, Some(config()));
        assert!(state.note(&mut served, NOW) && state.take_report().has_config == Some(true));
        let wishes = Wishes { service: Some(service()), ..Wishes::default() };
        served.take_wishes(&crypto, wishes, NOW);
        assert!(state.note(&mut served, NOW) && !state.is_off(), "a stay is asked for");
        assert_eq!(state.take_report().standing, Some(Standing::Joining));
        state.end_thread();
        assert_eq!(state.take_report().standing, Some(Standing::Off));
    }
}
