//! The device's answers to a ping, a key and a recording.

use crate::base::time::NANOS_PER_MICRO;
use crate::domain::hermes::Profile;
use crate::domain::tunnel::{Name, Standing};
use alloc::format;
use alloc::string::{String, ToString};
use core::net::SocketAddrV4;

const PONG: &str = "pong";
const NONE: &str = "none";
/// The answer to `key` where an OpenAI key is stored.
pub const KEY_STORED: &str = "kept";
const NO_KEY: &str = "none";

/// The answer to `key`, by the keeper's last word on a stored key; none before it.
pub fn key_answer(has_key: Option<bool>) -> &'static str {
    if has_key == Some(true) { KEY_STORED } else { NO_KEY }
}

/// The answer to `hermes`: the profile, the service's address kept or `none`, and whether a key is kept.
pub fn to_hermes_answer(profile: Profile, address: Option<SocketAddrV4>, has_key: Option<bool>) -> String {
    let address = address.map_or_else(|| NONE.into(), |address| address.to_string());
    let key = match has_key {
        Some(true) => "a key is kept",
        Some(false) => "no key is kept",
        None => "whether a key is kept is not yet told",
    };
    format!("profile {profile}, {address}, {key}")
}

/// The answer to `tunnel NAME`: how the device's own tunnel stands and whether its config is kept.
pub fn to_tunnel_answer(name: Name, standing: Option<Standing>, has_config: Option<bool>) -> String {
    let standing =
        standing.map_or_else(|| format!("{}: not yet told", name.to_tag()), |standing| standing.to_log_line(name));
    let config = match has_config {
        Some(true) => "a config is kept",
        Some(false) => "no config is kept",
        None => "whether a config is kept is not yet told",
    };
    format!("{standing}; {config}")
}

/// The answer to `speakr`: the service's address kept or `none`, and whether a token is kept.
pub fn to_speakr_answer(address: Option<SocketAddrV4>, has_token: Option<bool>) -> String {
    let address = address.map_or_else(|| NONE.into(), |address| address.to_string());
    let token = match has_token {
        Some(true) => "a token is kept",
        Some(false) => "no token is kept",
        None => "whether a token is kept is not yet told",
    };
    format!("{address}, {token}")
}

pub(super) fn keep_refusal(reason: &str) -> String {
    format!("not kept: {reason}")
}

/// The answer to a ping: the word it carries, or `PONG`.
pub fn pong_answer(word: Option<&str>) -> &str {
    word.unwrap_or(PONG)
}

// The start tells the host its recording from earlier leftovers.
fn record_answer(at_ns: u64) -> String {
    (at_ns / NANOS_PER_MICRO).to_string()
}

/// The answer to `record`; `record off` has none.
pub fn to_record_answer(is_on: bool, at_ns: u64) -> Option<String> {
    is_on.then(|| record_answer(at_ns))
}

/// A recording's start in microseconds from the answer to `record on`.
pub fn parse_record_answer(answer: &str) -> Option<u64> {
    answer.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_key_and_record_answers() {
        assert_eq!(
            (pong_answer(None), pong_answer(Some("4711"))),
            (PONG, "4711"),
            "the word a ping carries comes back"
        );
        assert_eq!(keep_refusal("no room"), "not kept: no room");
        assert_eq!(record_answer(1_792_000_000_123_456_789), "1792000000123456", "in microseconds");
        assert_eq!(
            (parse_record_answer(&record_answer(7_000)), parse_record_answer("soon")),
            (Some(7), None),
            "and read back by the host"
        );
        assert_eq!([key_answer(Some(true)), key_answer(Some(false)), key_answer(None)], [KEY_STORED, NO_KEY, NO_KEY]);
        assert_eq!(
            [
                to_hermes_answer(
                    Profile::default(),
                    Some("10.2.0.5:8642".parse::<SocketAddrV4>().unwrap()),
                    Some(true)
                ),
                to_hermes_answer(
                    Profile::default(),
                    Some("10.2.0.5:8642".parse::<SocketAddrV4>().unwrap()),
                    Some(false)
                ),
                to_hermes_answer(Profile::default(), None, None),
            ],
            [
                "profile post-assistant, 10.2.0.5:8642, a key is kept",
                "profile post-assistant, 10.2.0.5:8642, no key is kept",
                "profile post-assistant, none, whether a key is kept is not yet told",
            ],
            "the profile, the address and whether a key is kept, never the key"
        );
        assert_eq!(
            [
                to_tunnel_answer(Name::Hermes, Some(Standing::Up), Some(true)),
                to_tunnel_answer(Name::Hermes, Some(Standing::Unset), Some(false)),
                to_tunnel_answer(Name::Speakr, None, None),
            ],
            [
                "tunnel hermes: up, the service's packets go through the tunnel; a config is kept",
                "tunnel hermes: no config is kept, nothing is tried; no config is kept",
                "tunnel speakr: not yet told; whether a config is kept is not yet told",
            ]
        );
        assert_eq!(
            [
                to_speakr_answer(Some("10.3.0.7:8000".parse::<SocketAddrV4>().unwrap()), Some(true)),
                to_speakr_answer(Some("10.3.0.7:8000".parse::<SocketAddrV4>().unwrap()), Some(false)),
                to_speakr_answer(None, None),
            ],
            [
                "10.3.0.7:8000, a token is kept",
                "10.3.0.7:8000, no token is kept",
                "none, whether a token is kept is not yet told",
            ],
            "the address and whether a token is kept, never the token"
        );
    }

    #[test]
    fn record_off_unanswered() {
        assert_eq!((to_record_answer(true, 7_000).as_deref(), to_record_answer(false, 7_000)), (Some("7"), None));
    }
}
