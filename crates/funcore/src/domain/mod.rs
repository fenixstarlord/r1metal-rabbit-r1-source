//! Layer 4: what the device does for its owner.

use core::time::Duration;

// A stay refused is asked for anew no sooner than a host that waits for its lease asks again (RFC 2131, 4.1).
const ASK_AGAIN: Duration = crate::net::dhcp::FIRST_WAIT;
// The peer's address that was not found, or not reached, is looked for anew as a handshake nobody answered is tried anew.
const FIND_AGAIN: Duration = crate::net::wireguard::REKEY_TIMEOUT;

pub mod aloud;
pub mod app;
pub mod backlog;
pub mod backup;
pub(crate) mod battery;
pub mod bell;
pub mod calls;
pub mod camera;
pub mod cause;
pub mod chat;
pub mod clock;
pub mod console;
pub mod cost;
pub mod device;
pub mod dialogue;
pub mod flash;
pub mod gallery;
pub mod hermes;
pub mod keeper;
pub mod magic;
pub mod memos;
pub mod news;
pub mod paper;
pub mod partition;
pub mod pid1;
pub mod place;
pub mod pokedex;
pub mod recording;
pub mod router;
pub mod rundown;
pub mod scene;
pub mod scribe;
pub mod service;
pub mod settings;
pub mod shelf;
pub mod signal;
pub mod speakr;
pub mod tally;
pub mod todo;
pub mod translator;
pub mod tunnel;
pub mod uses;
pub mod voice;
pub mod web;
