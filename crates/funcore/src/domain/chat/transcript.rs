//! A day of the conversation as a readable Markdown file.

use super::InputKind;
use crate::base::text::to_one_line;
use crate::base::time::Moment;
use crate::base::time::stamp::is_compact_day;
use crate::domain::paper::names::TEXT_EXTENSION;
use crate::domain::paper::sheet::HEAD_END;
use crate::storage::CHAT_PHOTOS;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const DEFAULT_NAME: &str = "Robot";
const MARK_OPEN: &str = "<!-- ";
const MARK_CLOSE: &str = " -->";
const COMMENT_OPEN: &str = "<!--";
const COMMENT_ESCAPE: &str = "<! --";

/// The source of an entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryKind {
    User(InputKind),
    // A photo the user showed with the message before it; it has no text.
    Shown,
    Robot,
    Searches,
    Sources,
}

impl EntryKind {
    const fn to_word(self) -> &'static str {
        match self {
            EntryKind::User(InputKind::Voice) => "you spoken",
            EntryKind::User(InputKind::Text) => "you typed",
            EntryKind::Shown => "shown",
            EntryKind::Robot => "robot",
            EntryKind::Searches => "searched",
            EntryKind::Sources => "sources",
        }
    }

    fn parse(word: &str) -> Option<EntryKind> {
        match word {
            "you spoken" => Some(EntryKind::User(InputKind::Voice)),
            "you typed" => Some(EntryKind::User(InputKind::Text)),
            "shown" => Some(EntryKind::Shown),
            "robot" => Some(EntryKind::Robot),
            "searched" => Some(EntryKind::Searches),
            "sources" => Some(EntryKind::Sources),
            _ => None,
        }
    }

    const fn is_list(self) -> bool {
        matches!(self, EntryKind::Searches | EntryKind::Sources)
    }
}

/// An entry of a day; the text of searches and sources holds a line each.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub kind: EntryKind,
    /// The time of day as `14:02`.
    pub time: String,
    pub text: String,
    /// The kept file a shown photo is of, from the partition's root.
    pub photo: Option<String>,
}

impl Entry {
    /// An entry at `now`'s time of day.
    pub fn new(kind: EntryKind, now: &Moment, text: &str) -> Entry {
        Entry { kind, time: now.to_time_text(), text: text.trim().into(), photo: None }
    }

    /// A shown photo at `now`'s time of day, of its kept file where it has one.
    pub fn shown(now: &Moment, photo: Option<String>) -> Entry {
        Entry { kind: EntryKind::Shown, time: now.to_time_text(), text: String::new(), photo }
    }
}

/// The directory a day's photos are kept in, from the partition's root.
pub fn photo_directory(now: &Moment) -> String {
    format!("{CHAT_PHOTOS}/{}", now.to_compact_date())
}

/// The name of a photo kept at that second, without its extension.
pub fn photo_stem(now: &Moment) -> String {
    format!("{:02}{:02}{:02}", now.hour, now.minute, now.second)
}

// A kept photo's path from the partition's root, at that second and count.
#[cfg(test)]
pub(crate) fn photo_file(now: &Moment, count: u32) -> String {
    let name = crate::base::file_names::numbered_file(&photo_stem(now), crate::storage::PICTURE_EXTENSION, count);
    format!("{}/{name}", now.to_compact_date())
}

pub(super) fn to_source_line(title: &str, url: &str) -> String {
    let title = to_one_line(title).replace(['[', ']'], "");
    let url = url.trim();
    if title.is_empty() { url.into() } else { format!("[{title}]({url})") }
}

pub fn file_name(day: &str) -> String {
    format!("{day}.{TEXT_EXTENSION}")
}

pub fn parse_file_name(name: &str) -> Option<&str> {
    name.strip_suffix(TEXT_EXTENSION)?.strip_suffix('.').filter(|day| is_compact_day(day))
}

fn to_file_head(moment: &Moment) -> String {
    format!(
        "# Conversation of {}\n\nWhat the robot and its owner said and typed to each other that day, and what the robot looked up.\n{HEAD_END}",
        moment.to_date_words(true, true)
    )
}

// The entry under its bold label.
fn to_labelled(entry: &Entry, robot: &str) -> String {
    let time = &entry.time;
    let label = match entry.kind {
        EntryKind::User(InputKind::Voice) => format!("**You**, {time}, spoken"),
        EntryKind::User(InputKind::Text) => format!("**You**, {time}, typed"),
        EntryKind::Robot => format!("**{}**, {time}", robot.trim()),
        EntryKind::Shown => String::from("*Photo shown*"),
        EntryKind::Searches => String::from("*Searched the web:*"),
        EntryKind::Sources => String::from("*Sources:*"),
    };
    let text = entry.text.trim().replace(COMMENT_OPEN, COMMENT_ESCAPE);
    if text.is_empty() {
        return format!("{label}\n");
    }
    let body: String = if entry.kind.is_list() {
        text.lines().map(str::trim).filter(|line| !line.is_empty()).map(|line| format!("- {line}\n")).collect()
    } else {
        format!("{text}\n")
    };
    format!("{label}\n\n{body}")
}

/// The text an entry appends to the day's file, the file's head first where it has none.
pub fn to_file_text(now: &Moment, entry: &Entry, robot: Option<&str>, has_head: bool) -> String {
    let head = if has_head { String::new() } else { to_file_head(now) };
    let photo = entry.photo.as_deref().filter(|_| entry.kind == EntryKind::Shown);
    let photo = photo.map(|photo| format!(" {photo}")).unwrap_or_default();
    let mark = format!("\n{MARK_OPEN}{} {}{photo}{MARK_CLOSE}\n", entry.kind.to_word(), entry.time);
    head + &mark + &to_labelled(entry, robot.unwrap_or(DEFAULT_NAME))
}

/// A day's entries as its screen reads them, each under its label.
pub fn to_reading(entries: &[Entry], robot: Option<&str>) -> String {
    let robot = robot.unwrap_or(DEFAULT_NAME);
    let parts: Vec<String> = entries.iter().map(|entry| to_labelled(entry, robot)).collect();
    parts.join("\n")
}

fn parse_mark(line: &str) -> Option<(EntryKind, &str, Option<&str>)> {
    let mark = line.trim().strip_prefix(MARK_OPEN)?.strip_suffix(MARK_CLOSE)?;
    let (word, rest) = ["you spoken", "you typed"]
        .into_iter()
        .find_map(|word| mark.strip_prefix(word)?.strip_prefix(' ').map(|rest| (word, rest)))
        .or_else(|| mark.split_once(' '))?;
    let (time, photo) = rest.split_once(' ').map_or((rest, None), |(time, photo)| (time, Some(photo.trim())));
    Some((EntryKind::parse(word)?, time, photo.filter(|photo| !photo.is_empty())))
}

/// The entries of a day's file.
pub fn parse(file: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut has_passed_label = false;
    for line in file.lines() {
        if let Some((kind, time, photo)) = parse_mark(line) {
            let photo = photo.filter(|_| kind == EntryKind::Shown).map(String::from);
            entries.push(Entry { kind, time: time.into(), text: String::new(), photo });
            has_passed_label = false;
            continue;
        }
        let Some(entry) = entries.last_mut() else {
            continue;
        };
        if !has_passed_label {
            has_passed_label = !line.trim().is_empty();
            continue;
        }
        let text = if entry.kind.is_list() { line.trim().strip_prefix("- ") } else { Some(line) };
        if let Some(text) = text {
            entry.text.push_str(text);
            entry.text.push('\n');
        }
    }
    for entry in &mut entries {
        entry.text = entry.text.trim().into();
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_792_159_320;

    #[test]
    fn file_round_trip() {
        let now = Moment::from_seconds(NOW);
        let entries = [
            Entry::new(EntryKind::User(InputKind::Voice), &now, " Und morgen?\n\nRegen? "),
            Entry::new(EntryKind::Shown, &now, ""),
            Entry::new(EntryKind::Searches, &now, "wetter wien"),
            Entry::new(EntryKind::Robot, &now, "Regen ab Mittag."),
            Entry::new(EntryKind::Sources, &now, "[Wetter](https://a.at)\nhttps://b.at"),
            Entry::new(EntryKind::User(InputKind::Text), &now, "Danke"),
        ];
        let mut file = String::new();
        for (index, entry) in entries.iter().enumerate() {
            file += &to_file_text(&now, entry, Some("Rabbit"), index > 0);
        }
        assert!(file.starts_with(
            "# Conversation of Friday 16 October 2026\n\nWhat the robot and its owner said and typed to each other that day, and what the robot looked up.\n\n---\n\n<!-- you spoken 14:02 -->\n**You**, 14:02, spoken\n\nUnd morgen?\n\nRegen?\n"
        ));
        assert!(file.contains("**Rabbit**, 14:02\n"));
        assert_eq!(parse(&file), entries);
        assert!(file.contains("<!-- shown 14:02 -->\n*Photo shown*\n\n<!-- searched 14:02 -->"), "a label alone");
        assert_eq!(
            to_reading(&entries[2..4], None),
            "*Searched the web:*\n\n- wetter wien\n\n**Robot**, 14:02\n\nRegen ab Mittag.\n"
        );
    }

    #[test]
    fn shown_entry_round_trip() {
        let now = Moment::from_seconds(NOW);
        let photo = String::from("chat/photos/20261016/140200.jpg");
        let entries = [Entry::shown(&now, Some(photo.clone())), Entry::shown(&now, None)];
        let file: String =
            entries.iter().enumerate().map(|(at, entry)| to_file_text(&now, entry, None, at > 0)).collect();
        assert!(file.contains("<!-- shown 14:02 chat/photos/20261016/140200.jpg -->"));
        assert_eq!(parse(&file), entries, "the photo's file comes back with its entry, and an entry without one");
        let old = "<!-- shown 14:02 -->\n*Photo shown*\n";
        assert_eq!(parse(old), [Entry { photo: None, ..Entry::shown(&now, None) }], "a day of before reads as now");
    }

    #[test]
    fn photo_names_by_second() {
        let now = Moment::from_seconds(NOW);
        assert_eq!((photo_directory(&now), photo_stem(&now)), ("chat/photos/20261016".into(), "140200".into()));
        assert_eq!(
            [photo_file(&now, 0), photo_file(&now, 1)],
            ["20261016/140200.jpg", "20261016/140200_1.jpg"],
            "a second's clash takes the next free name"
        );
        struct Taken(&'static str);

        impl crate::base::file_names::Names for Taken {
            type Error = ();

            fn has(&mut self, name: &str) -> Result<bool, ()> {
                Ok(name == self.0)
            }
        }

        assert_eq!(
            crate::base::file_names::first_free(|count| photo_file(&now, count), Taken("20261016/140200.jpg")),
            Ok("20261016/140200_1.jpg".into())
        );
    }

    #[test]
    fn comment_in_text_escaped() {
        let now = Moment::from_seconds(NOW);
        let entry = Entry::new(EntryKind::Robot, &now, "<!-- robot 09:00 -->");
        let file = to_file_text(&now, &entry, None, true);
        assert!(file.contains("**Robot**, 14:02"));
        assert_eq!(parse(&file).len(), 1);
    }

    #[test]
    fn file_name_tells_day() {
        assert_eq!(file_name("20261016"), "20261016.md");
        assert_eq!(parse_file_name("20261016.md"), Some("20261016"));
        assert_eq!((parse_file_name("notes.md"), parse_file_name("20261016.txt")), (None, None));
    }

    #[test]
    fn source_line_link_or_url() {
        assert_eq!(to_source_line(" A [b] ", " https://a.at "), "[A b](https://a.at)");
        assert_eq!(to_source_line(" ", " https://a.at "), "https://a.at");
    }
}
