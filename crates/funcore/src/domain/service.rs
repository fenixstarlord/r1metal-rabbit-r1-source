//! A service reached through one of the device's own tunnels: the secret it is asked with, the address it is set by and the words for both.

use crate::codec::http::Target;
use crate::domain::tunnel::Name;
use alloc::format;
use alloc::string::{String, ToString};
use core::net::SocketAddrV4;

/// No address is set for a service.
pub const NO_ADDRESS: &str = "no address is set";
/// The service's tunnel is not up.
pub const NO_TUNNEL: &str = "the tunnel is not up";
/// The service did not answer.
pub const NO_ANSWER: &str = "the service did not answer";
// A request could not be made.
pub(super) const NO_REQUEST: &str = "the request could not be made";

const NONE: &str = "none";

/// The directory of a service's kept secret, under the data partition's private directory.
pub const fn directory(name: Name) -> &'static str {
    match name {
        Name::Hermes => ".r1metal/hermes",
        Name::Speakr => ".r1metal/speakr",
    }
}

/// The file of a service's kept secret.
pub const fn secret_file(name: Name) -> &'static str {
    match name {
        Name::Hermes => "key",
        Name::Speakr => "token",
    }
}

// The word a service's secret goes by: a key or a token.
const fn secret_word(name: Name) -> &'static str {
    match name {
        Name::Hermes => "key",
        Name::Speakr => "token",
    }
}

// The tag of a service's log lines.
pub(super) const fn tag(name: Name) -> &'static str {
    match name {
        Name::Hermes => "hermes",
        Name::Speakr => "speakr",
    }
}

/// The words of a service's secret not kept.
pub const fn no_secret_line(name: Name) -> &'static str {
    match name {
        Name::Hermes => "no key is kept",
        Name::Speakr => "no token is kept",
    }
}

/// The kept secret's text: trimmed, as a line of its own.
pub fn to_file_text(secret: &str) -> String {
    format!("{}\n", secret.trim())
}

/// The trimmed secret of a file's or a console line's text; none for an empty one or one with a control character.
pub fn parse_secret(text: &str) -> Option<&str> {
    let secret = text.trim();
    (!secret.is_empty() && !secret.chars().any(char::is_control)).then_some(secret)
}

/// The log line of a secret the console handed over.
pub fn to_kept_line(name: Name) -> String {
    format!(
        "{}: a {} the console handed over is kept in {}/{}",
        tag(name),
        secret_word(name),
        directory(name),
        secret_file(name)
    )
}

/// The log line of a secret forgotten.
pub fn to_forgotten_line(name: Name) -> String {
    format!("{}: the {} is kept no more", tag(name), secret_word(name))
}

/// The log line of a secret that could not be kept.
pub fn to_keep_failed_line(name: Name, reason: &str) -> String {
    format!("{}: keeping a {} the console handed over: {reason}", tag(name), secret_word(name))
}

/// The log line of a secret that could not be forgotten.
pub fn to_forget_failed_line(name: Name, reason: &str) -> String {
    format!("{}: taking the {} away: {reason}", tag(name), secret_word(name))
}

/// The words of a secret the console must not show.
pub fn to_given_line(name: Name) -> String {
    format!("{} key (given)", tag(name))
}

// A setting's address: the address it names, none for `none`, none where the word is no address.
pub(super) fn parse_address(word: &str) -> Option<Option<SocketAddrV4>> {
    match word.trim() {
        NONE => Some(None),
        word => word.parse().ok().map(Some),
    }
}

// A setting's line for an address, `none` where there is none.
pub(super) fn address_word(address: Option<SocketAddrV4>) -> String {
    address.map_or_else(|| NONE.into(), |address| address.to_string())
}

// The target of a plain request through the service's tunnel.
pub(super) fn to_target(address: SocketAddrV4, path: &str) -> Target {
    Target { host: address.ip().to_string(), port: address.port(), path: path.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_files_and_words() {
        assert_eq!(
            [Name::Hermes, Name::Speakr].map(|name| {
                (directory(name), secret_file(name), secret_word(name), tag(name), no_secret_line(name))
            }),
            [
                (".r1metal/hermes", "key", "key", "hermes", "no key is kept"),
                (".r1metal/speakr", "token", "token", "speakr", "no token is kept"),
            ]
        );
    }

    #[test]
    fn secret_text_round_trip() {
        for secret in ["secret-key", "speakr-token"] {
            assert_eq!(parse_secret(&to_file_text(secret)), Some(secret));
        }
        assert_eq!(parse_secret(""), None, "an empty line is no secret");
        assert_eq!(parse_secret(" \n "), None);
        assert_eq!(parse_secret("key\r\x00"), None, "nor does a control character belong in one");
        assert_eq!(to_file_text(" speakr-token "), "speakr-token\n");
    }

    #[test]
    fn lines_of_each_service() {
        assert_eq!(
            [Name::Hermes, Name::Speakr]
                .map(|name| { (to_kept_line(name), to_forgotten_line(name), to_given_line(name)) }),
            [
                (
                    "hermes: a key the console handed over is kept in .r1metal/hermes/key".to_string(),
                    "hermes: the key is kept no more".to_string(),
                    "hermes key (given)".to_string(),
                ),
                (
                    "speakr: a token the console handed over is kept in .r1metal/speakr/token".to_string(),
                    "speakr: the token is kept no more".to_string(),
                    "speakr key (given)".to_string(),
                ),
            ]
        );
        assert_eq!(
            [Name::Hermes, Name::Speakr]
                .map(|name| { (to_keep_failed_line(name, "no room"), to_forget_failed_line(name, "no room")) }),
            [
                (
                    "hermes: keeping a key the console handed over: no room".to_string(),
                    "hermes: taking the key away: no room".to_string(),
                ),
                (
                    "speakr: keeping a token the console handed over: no room".to_string(),
                    "speakr: taking the token away: no room".to_string(),
                ),
            ]
        );
    }

    #[test]
    fn addresses_read_and_write() {
        let address = "10.2.0.5:8642".parse::<SocketAddrV4>().unwrap();
        assert_eq!(parse_address("10.2.0.5:8642"), Some(Some(address)));
        assert_eq!(parse_address("none"), Some(None));
        assert_eq!(parse_address("off"), None);
        assert_eq!(address_word(Some(address)), "10.2.0.5:8642");
        assert_eq!(address_word(None), NONE);
    }
}
