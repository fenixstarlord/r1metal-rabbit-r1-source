//! A message as the model gets it.

use super::InputKind;
use crate::base::time::Moment;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

/// The stamp a message begins with: `[Friday 16 October 2026, 14:02, Vienna, spoken]`.
pub fn to_stamp(local: u64, city: Option<&str>, kind: Option<InputKind>) -> String {
    let now = Moment::from_seconds(local);
    let mut stamp = format!("[{}, {}", now.to_date_words(true, true), now.to_time_text());
    if let Some(city) = city.map(str::trim).filter(|city| !city.is_empty()) {
        let _ = write!(stamp, ", {city}");
    }
    stamp.push_str(match kind {
        Some(InputKind::Voice) => ", spoken]",
        Some(InputKind::Text) => ", typed]",
        None => "]",
    });
    stamp
}

pub(crate) fn without_stamp(message: &str) -> (&str, Option<InputKind>) {
    let message = message.trim_start();
    if let Some(after) = message.strip_prefix('[')
        && let Some((head, rest)) = after.split_once("] ")
        && let Some(kind) = stamp_kind(head)
    {
        return (rest.trim_start(), kind);
    }
    (message, None)
}

// The kind a stamp's head names, none for a head without one; a head that is no stamp gives no stamp either.
fn stamp_kind(head: &str) -> Option<Option<InputKind>> {
    let (rest, kind) = match head.strip_suffix(", spoken") {
        Some(rest) => (rest, Some(InputKind::Voice)),
        None => match head.strip_suffix(", typed") {
            Some(rest) => (rest, Some(InputKind::Text)),
            None => (head, None),
        },
    };
    let (date, rest) = rest.split_once(", ")?;
    let mut fields = rest.split(", ");
    let time = fields.next()?;
    let place: Vec<&str> = fields.collect();
    let is_time = time.len() == 5
        && time.as_bytes().get(2) == Some(&b':')
        && time.bytes().enumerate().all(|(at, byte)| at == 2 || byte.is_ascii_digit());
    let is_place = match place.as_slice() {
        [] => true,
        [place] => !place.trim().is_empty(),
        _ => false,
    };
    (is_time && is_place && date.contains(|character: char| character.is_ascii_digit())).then_some(kind)
}

const PHOTO_SENT_WORDS: &str = " [With this message, a photo the user took with the device's camera.]";
const PHOTO_KEPT_WORDS: &str = " [You saw it in that turn and no longer see it.]";

pub(crate) fn without_photo_words(message: &str) -> &str {
    let message = message.trim_end();
    let message = message.strip_suffix(PHOTO_KEPT_WORDS).unwrap_or(message);
    message.strip_suffix(PHOTO_SENT_WORDS).unwrap_or(message).trim_end()
}

pub(super) fn to_heard_part(passages: &[String], heard_count: usize) -> Option<String> {
    (heard_count < passages.len()).then(|| passages[..heard_count].join(" "))
}

fn last_sentence(text: &str) -> &str {
    let parts = text.rsplit(['.', '!', '?']).map(str::trim);
    parts.into_iter().find(|part| !part.is_empty()).unwrap_or(text)
}

/// A message for the model: its stamp, the heard part of the last reply, and its words.
pub fn to_message(stamp: &str, heard: Option<&str>, words: &str) -> String {
    let words = words.trim();
    match heard.map(str::trim) {
        None => format!("{stamp} {words}"),
        Some("") => format!("{stamp} [The user cut your last reply short before a word of it was heard.] {words}"),
        Some(heard) => format!(
            "{stamp} [The user cut your last reply short: the last they heard of it was \"{}\".] {words}",
            last_sentence(heard)
        ),
    }
}

/// The message of the robot's first wake.
pub fn to_wake_message(stamp: &str) -> String {
    format!("{stamp} [You have just been switched on for the first time. Nobody has said anything yet: speak first.]")
}

/// A message with the photo that goes with it: as the request sends it, and as the thread keeps it, the photo no longer with it.
pub fn to_shown_messages(message: &str) -> (String, String) {
    let sent = format!("{message}{PHOTO_SENT_WORDS}");
    let kept = format!("{sent}{PHOTO_KEPT_WORDS}");
    (sent, kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_792_159_320;

    #[test]
    fn stamp_and_message() {
        let spoken = to_stamp(NOW, Some(" Vienna "), Some(InputKind::Voice));
        assert_eq!(spoken, "[Friday 16 October 2026, 14:02, Vienna, spoken]");
        assert_eq!(to_stamp(NOW + 59, None, Some(InputKind::Text)), "[Friday 16 October 2026, 14:02, typed]");
        assert_eq!(
            to_message(&spoken, None, " Und morgen? "),
            "[Friday 16 October 2026, 14:02, Vienna, spoken] Und morgen?"
        );
        assert_eq!(
            to_message(&spoken, Some("Regen ab Mittag. Nimm den Schirm, sonst"), "Stopp."),
            "[Friday 16 October 2026, 14:02, Vienna, spoken] [The user cut your last reply short: the last they heard of it was \"Nimm den Schirm, sonst\".] Stopp."
        );
        assert!(to_message(&spoken, Some(""), "Stopp.").contains("before a word of it was heard.] Stopp."));
        assert!(
            to_wake_message(&to_stamp(NOW, None, None))
                .starts_with("[Friday 16 October 2026, 14:02] [You have just been switched on")
        );
    }

    #[test]
    fn heard_part_ends_at_passage() {
        let passages = [String::from("Ja."), String::from("Regen ab Mittag.")];
        assert_eq!(to_heard_part(&[], 0), None);
        assert_eq!(to_heard_part(&passages, 0).as_deref(), Some(""));
        assert_eq!(to_heard_part(&passages, 1).as_deref(), Some("Ja."));
        assert_eq!((to_heard_part(&passages, 2), to_heard_part(&passages, 5)), (None, None));
    }

    #[test]
    fn stamp_taken_off() {
        let spoken = to_stamp(NOW, Some("Vienna"), Some(InputKind::Voice));
        let stamped = to_message(&spoken, None, "Und morgen?");
        assert_eq!(without_stamp(&stamped), ("Und morgen?", Some(InputKind::Voice)));
        let typed = to_stamp(NOW, None, Some(InputKind::Text));
        assert_eq!(without_stamp(&format!("{typed} Danke")), ("Danke", Some(InputKind::Text)));
        assert_eq!(without_stamp("[no stamp] Hallo"), ("[no stamp] Hallo", None), "a bracket that is no stamp stays");
        assert_eq!(without_stamp("Plain words"), ("Plain words", None));
    }

    #[test]
    fn photo_words_taken_off() {
        let (sent, kept) = to_shown_messages("[Friday] Was ist das?");
        assert_eq!(without_photo_words(&sent), "[Friday] Was ist das?");
        assert_eq!(without_photo_words(&kept), "[Friday] Was ist das?");
        assert_eq!(without_photo_words("plain"), "plain");
    }

    #[test]
    fn shown_photo_told() {
        let (sent, kept) = to_shown_messages("[Friday] Was ist das?");
        assert_eq!(sent, "[Friday] Was ist das? [With this message, a photo the user took with the device's camera.]");
        assert_eq!(kept, format!("{sent} [You saw it in that turn and no longer see it.]"));
    }
}
