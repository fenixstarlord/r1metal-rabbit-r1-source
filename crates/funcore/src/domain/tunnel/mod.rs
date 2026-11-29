//! The device's own tunnels: a TUN device and a WireGuard peer that carry the device's traffic to one service, up while it is wished and a config is kept.

mod machine;
mod state;

pub use machine::{Machine, Step};
pub use state::{Answer, Order, Report, State, Wishes};

use crate::net::wireguard::config::Config;
use alloc::format;
use alloc::string::String;
use core::time::Duration;

/// The directory of the tunnels' configs, under the data partition's private directory.
pub const DIRECTORY: &str = ".r1metal/tunnel";
// A sessionless tunnel keeps at most as many packets as a first request sends before its session stands.
const WAITING: usize = 16;
// Why a peer whose name has no address is not reached.
const NO_ADDRESS: &str = "the peer has no address";

/// A tunnel the device keeps, named for the service it reaches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Name {
    Hermes,
    Speakr,
}

impl Name {
    // Every tunnel the device keeps.
    pub(crate) const ALL: [Name; 2] = [Name::Hermes, Name::Speakr];

    // The named tunnel, none for a word that names none.
    pub(super) fn parse(word: &str) -> Option<Name> {
        Name::ALL.into_iter().find(|name| name.to_file_name() == word)
    }

    /// The kept file's name.
    pub const fn to_file_name(self) -> &'static str {
        match self {
            Name::Hermes => "hermes",
            Name::Speakr => "speakr",
        }
    }

    /// The tag of the tunnel's log lines.
    pub const fn to_tag(self) -> &'static str {
        match self {
            Name::Hermes => "tunnel hermes",
            Name::Speakr => "tunnel speakr",
        }
    }

    /// The name of the tunnel's TUN device, which is never the router's `tun0`.
    pub const fn to_interface(self) -> &'static str {
        match self {
            Name::Hermes => "hermes0",
            Name::Speakr => "speakr0",
        }
    }

    // The tunnel's place among `Name::ALL`.
    pub(crate) const fn to_index(self) -> usize {
        match self {
            Name::Hermes => 0,
            Name::Speakr => 1,
        }
    }
}

/// How a tunnel stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Standing {
    // Not wanted.
    Off,
    // Wanted, and no config is kept.
    Unset,
    // Wants the network or the peer's address.
    Joining,
    // The socket and the interface stand, and no session does.
    Shut,
    Up,
}

impl Standing {
    /// True where the tunnel carries a request: up, or shut with its interface and route, a session made meanwhile.
    pub const fn carries(self) -> bool {
        matches!(self, Standing::Up | Standing::Shut)
    }

    // The log line of the tunnel come to stand so.
    pub(super) fn to_log_line(self, name: Name) -> String {
        let tag = name.to_tag();
        let words = match self {
            Standing::Off => "off",
            Standing::Unset => "no config is kept, nothing is tried",
            Standing::Joining => "the network or the peer is waited for",
            Standing::Shut => "the interface and the socket stand, no session",
            Standing::Up => "up, the service's packets go through the tunnel",
        };
        format!("{tag}: {words}")
    }
}

fn to_kept_line(name: Name) -> String {
    format!("{}: a config is kept in {DIRECTORY}/{}", name.to_tag(), name.to_file_name())
}

fn to_forgotten_line(name: Name) -> String {
    format!("{}: the config is kept no more", name.to_tag())
}

fn to_unread_line(name: Name) -> String {
    format!("{}: the kept config does not read, and none counts as kept", name.to_tag())
}

fn to_unfit_line(name: Name) -> String {
    format!("{}: the connection carries too little, or the library gives no key", name.to_tag())
}

fn to_unfound_line(name: Name, reason: &str) -> String {
    format!("{}: the peer is not reached: {reason}", name.to_tag())
}

fn to_unraised_line(name: Name, reason: &str) -> String {
    format!("{}: the interface is not raised: {reason}", name.to_tag())
}

fn to_refused_line(name: Name, reason: &str) -> String {
    format!("{}: no stay in the network: {reason}", name.to_tag())
}

fn to_up_line(name: Name, took: Duration) -> String {
    format!("{}: up after {} ms", name.to_tag(), took.as_millis())
}

/// Reads the config a run before kept for that tunnel, or gives the log line of one that does not read.
pub fn read_kept(name: Name, text: &str) -> Result<Config, String> {
    Config::parse_kept(text).ok_or_else(|| to_unread_line(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::wireguard::config::tests::config;

    #[test]
    fn name_paths_and_lines() {
        assert_eq!(
            Name::ALL.map(|name| (name.to_file_name(), name.to_tag(), name.to_interface(), name.to_index())),
            [("hermes", "tunnel hermes", "hermes0", 0), ("speakr", "tunnel speakr", "speakr0", 1),]
        );
        assert_eq!(
            [Name::parse("hermes"), Name::parse("speakr"), Name::parse("TUNNEL"), Name::parse("tunnel")],
            [Some(Name::Hermes), Some(Name::Speakr), None, None]
        );
        assert_eq!(
            [Standing::Off, Standing::Unset, Standing::Joining, Standing::Shut, Standing::Up]
                .map(|standing| standing.to_log_line(Name::Hermes)),
            [
                "tunnel hermes: off",
                "tunnel hermes: no config is kept, nothing is tried",
                "tunnel hermes: the network or the peer is waited for",
                "tunnel hermes: the interface and the socket stand, no session",
                "tunnel hermes: up, the service's packets go through the tunnel",
            ]
        );
        assert_eq!(
            Standing::Up.to_log_line(Name::Speakr),
            "tunnel speakr: up, the service's packets go through the tunnel"
        );
        assert_eq!(
            [Standing::Off, Standing::Unset, Standing::Joining, Standing::Shut, Standing::Up].map(Standing::carries),
            [false, false, false, true, true],
            "a shut tunnel carries a request while its session is made anew"
        );
        assert_eq!(to_kept_line(Name::Hermes), "tunnel hermes: a config is kept in .r1metal/tunnel/hermes");
        assert_eq!(to_kept_line(Name::Speakr), "tunnel speakr: a config is kept in .r1metal/tunnel/speakr");
        assert_eq!(to_forgotten_line(Name::Speakr), "tunnel speakr: the config is kept no more");
        assert_eq!(
            to_unfound_line(Name::Speakr, "no such name"),
            "tunnel speakr: the peer is not reached: no such name"
        );
        assert_eq!(to_up_line(Name::Speakr, Duration::from_millis(1234)), "tunnel speakr: up after 1234 ms");
    }

    #[test]
    fn kept_round_trip() {
        let config = config();
        assert_eq!(read_kept(Name::Hermes, &config.to_text()), Ok(config));
        assert_eq!(
            read_kept(Name::Hermes, "private x\n"),
            Err("tunnel hermes: the kept config does not read, and none counts as kept".into())
        );
    }
}
