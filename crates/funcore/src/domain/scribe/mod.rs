//! What the scribe writes of an entry, and when.

pub mod state;

use crate::base::text::has_words;
use crate::domain::paper::names::{directory, folder, pages_file, sound_file, speakr_file, summary_file, words_file};
use crate::domain::paper::pages::to_pages;
use crate::domain::paper::sheet::{self, Subject};
use crate::domain::shelf::Shelf;
use crate::domain::speakr::{self, UploadOutcome};
use crate::gfx::palette::Roles;
use crate::openai::fault::Fault;
use crate::openai::ledger::SummaryKind;
use crate::openai::summary::Summary;
use crate::storage::Files;
use crate::storage::paths::Listed;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use state::Model;

/// An entry: its kind and its file stem.
pub type Entry = (SummaryKind, String);

/// True while the screens of notes or conversations show.
pub fn is_wanted(shelf: Option<Shelf>) -> bool {
    matches!(shelf, Some(Shelf::Notes | Shelf::Talks))
}

/// The effects of the work on an entry beside its files, one a method.
pub trait Desk {
    type Sound;
    type Stay;

    // Opens a note's sound and reads its length.
    fn open_sound(&mut self, stem: &str) -> Result<(Self::Sound, u64), Fault>;
    fn hold(&mut self) -> Result<Self::Stay, Fault>;
    // The Speakr service, where its address and token are kept.
    fn speakr(&mut self) -> Option<speakr::Service>;
    // Uploads a note's sound to Speakr, taking each step of `speakr::Upload`.
    fn upload(&mut self, sound: &Self::Sound, stem: &str, service: &speakr::Service) -> Result<UploadOutcome, Fault>;
    // Deletes a note's sound once Speakr has it.
    fn delete_sound(&mut self, stem: &str) -> Result<(), Fault>;
    fn note_written(&mut self);
    fn set_model(&mut self, model: Model);
    fn summarize(&mut self, kind: SummaryKind, words: &str) -> Result<Summary, Fault>;
    // The pages' local time and offset, and their colours.
    fn to_page_marks(&mut self) -> ((u64, i16), Roles);
}

fn is_lacking<E>(
    kind: SummaryKind,
    stem: &str,
    recording: Option<&str>,
    has_speakr: bool,
    mut has: impl FnMut(&str) -> Result<bool, E>,
) -> Result<bool, E> {
    if kind == SummaryKind::Note {
        if recording == Some(stem) || !has_speakr {
            return Ok(false);
        }
        return Ok(has(&sound_file(stem))? && !has(&speakr_file(stem))?);
    }
    if !has(&words_file(kind, stem))? {
        return Ok(false);
    }
    Ok(!has(&summary_file(stem))?)
}

/// The partition's entries that lack what they need and have their source, never the note being recorded.
pub fn scan<F: Files>(mut files: F, recording: Option<&str>, has_speakr: bool) -> Result<Vec<Entry>, F::Error> {
    let mut entries = Vec::new();
    for kind in [SummaryKind::Note, SummaryKind::Talk] {
        for stem in files.names(directory(kind), Listed::Folders)? {
            let place = folder(kind, &stem);
            if is_lacking(kind, &stem, recording, has_speakr, |name| files.has(&place, name))? {
                entries.push((kind, stem));
            }
        }
    }
    Ok(entries)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Need {
    Nothing,
    Upload,
    Summary,
}

fn needs_summary(has_summary: bool, words: &str) -> bool {
    !has_summary && has_words(words)
}

fn need_of(kind: SummaryKind, words: Option<&str>, has_summary: bool, has_speakr: bool, has_upload: bool) -> Need {
    if kind == SummaryKind::Note {
        return match (has_speakr, has_upload) {
            (false, _) | (true, true) => Need::Nothing,
            (true, false) => Need::Upload,
        };
    }
    match words {
        Some(words) if needs_summary(has_summary, words) => Need::Summary,
        _ => Need::Nothing,
    }
}

/// Writes what an entry lacks; false if it needs nothing or was deleted meanwhile.
pub fn write_entry<F: Files, D: Desk>(mut files: F, desk: &mut D, entry: &Entry) -> Result<bool, Fault> {
    let (kind, stem) = (entry.0, entry.1.as_str());
    let place = folder(kind, stem);
    let speakr = if kind == SummaryKind::Note { desk.speakr() } else { None };
    let upload_name = speakr_file(stem);
    let has_upload = speakr.is_some() && files.has(&place, &upload_name)?;
    let words_name = words_file(kind, stem);
    let stored_words = if kind == SummaryKind::Talk {
        files.read(&place, &words_name)?.map(|file| sheet::body_of(&file))
    } else {
        None
    };
    let summary_name = summary_file(stem);
    let has_summary = kind == SummaryKind::Talk && files.has(&place, &summary_name)?;
    let need = need_of(kind, stored_words.as_deref(), has_summary, speakr.is_some(), has_upload);
    match need {
        Need::Nothing => Ok(false),
        Need::Upload => {
            let Some(service) = speakr.as_ref() else {
                return Ok(false);
            };
            let (sound, seconds) = desk.open_sound(stem)?;
            desk.set_model(Model::Uploading);
            match desk.upload(&sound, stem, service)? {
                UploadOutcome::Uploaded { id, status } => {
                    let kept = speakr::Kept { id, status, seconds: Some(seconds), summary_none: false };
                    if !files.has(&place, &sound_file(stem))?
                        || !files.put_into(&place, &upload_name, speakr::to_kept_text(&kept).as_bytes())?
                    {
                        return Ok(false);
                    }
                    desk.note_written();
                    desk.delete_sound(stem)?;
                    Ok(true)
                }
                other => Err(other.to_fault().unwrap_or_else(|| Fault::Temporary(other.to_log_line()))),
            }
        }
        Need::Summary => {
            let Some(words) = stored_words else {
                return Ok(false);
            };
            let subject = Subject::from_entry(kind, stem, 0);
            let _stay = desk.hold()?;
            desk.set_model(Model::Summing);
            let summary = desk.summarize(kind, &words)?;
            let file = sheet::to_summary_file(subject, &summary.text, summary.usage.model);
            if !files.has(&place, &words_name)? || !files.put_into(&place, &summary_name, file.as_bytes())? {
                return Ok(false);
            }
            let (created, roles) = desk.to_page_marks();
            Ok(files.put_into(&place, &pages_file(stem), &to_pages(subject, &summary.text, Some(created), &roles))?)
        }
    }
}

/// The log line of the end of an entry's work.
pub fn to_log_line(stem: &str, outcome: &Result<bool, Fault>, ms: u128) -> Option<String> {
    match outcome {
        Ok(true) => Some(format!("scribe: {stem}: written in {ms} ms")),
        Ok(false) => None,
        Err(Fault::Temporary(reason)) => Some(format!("scribe: {stem}: given up after {ms} ms: {reason}")),
        Err(fault) => Some(format!("scribe: {stem}: {fault}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::Disk;
    use alloc::vec;
    use alloc::vec::Vec;

    #[derive(Default)]
    struct Clerk {
        effects: Vec<String>,
        seconds: Option<u64>,
        speakr: Option<speakr::Service>,
        uploaded: Option<UploadOutcome>,
    }

    impl Desk for Clerk {
        type Sound = ();
        type Stay = ();

        fn open_sound(&mut self, stem: &str) -> Result<((), u64), Fault> {
            self.effects.push(format!("open {stem}"));
            self.seconds.map(|seconds| ((), seconds)).ok_or(Fault::Temporary("no sound".into()))
        }

        fn hold(&mut self) -> Result<(), Fault> {
            self.effects.push("hold".into());
            Ok(())
        }

        fn speakr(&mut self) -> Option<speakr::Service> {
            self.speakr.clone()
        }

        fn upload(&mut self, (): &(), stem: &str, _: &speakr::Service) -> Result<UploadOutcome, Fault> {
            self.effects.push(format!("upload {stem}"));
            self.uploaded.clone().ok_or(Fault::Temporary("no upload".into()))
        }

        fn delete_sound(&mut self, stem: &str) -> Result<(), Fault> {
            self.effects.push(format!("delete {stem}"));
            Ok(())
        }

        fn note_written(&mut self) {
            self.effects.push("written".into());
        }

        fn set_model(&mut self, model: Model) {
            self.effects.push(format!("{model:?}"));
        }

        fn summarize(&mut self, _: SummaryKind, words: &str) -> Result<Summary, Fault> {
            self.effects.push(format!("summarize {words}"));
            Ok(Summary { text: "Summed.".into(), usage: crate::openai::tokens::Usage::default() })
        }

        fn to_page_marks(&mut self) -> ((u64, i16), Roles) {
            self.effects.push("marks".into());
            ((0, 0), Roles::default())
        }
    }

    fn note() -> Entry {
        (SummaryKind::Note, "n".into())
    }

    fn service() -> speakr::Service {
        speakr::Service::new("10.3.0.7:8000".parse().unwrap(), "speakr-token".into())
    }

    #[test]
    fn a_note_without_speakr_needs_nothing() {
        let mut disk = Disk::with_files(&[("audio/notes/n", "n.m4a")]);
        let mut clerk = Clerk { seconds: Some(7), ..Clerk::default() };
        assert_eq!(write_entry(&mut disk, &mut clerk, &note()), Ok(false));
        assert!(clerk.effects.is_empty() && disk.effects.is_empty(), "no key is read and nothing is asked");
    }

    #[test]
    fn a_note_is_uploaded_then_its_sound_goes() {
        let place = "audio/notes/n";
        let uploaded = UploadOutcome::Uploaded { id: 123, status: "PENDING".into() };
        let mut disk = Disk::with_files(&[(place, "n.m4a")]);
        let mut clerk =
            Clerk { seconds: Some(7), speakr: Some(service()), uploaded: Some(uploaded), ..Clerk::default() };
        assert_eq!(write_entry(&mut disk, &mut clerk, &note()), Ok(true));
        assert_eq!(
            clerk.effects,
            ["open n", "Uploading", "upload n", "written", "delete n"],
            "the sound goes once the upload is kept"
        );
        assert_eq!(disk.effects, ["has n_speakr.txt", "has n.m4a", "put n_speakr.txt"]);
        let kept = disk.files.iter().find(|file| file.1 == "n_speakr.txt").unwrap();
        assert_eq!(String::from_utf8(kept.2.clone()).unwrap(), "id 123\nstatus PENDING\nseconds 7\n");
    }

    #[test]
    fn a_note_upload_kept_needs_nothing() {
        let place = "audio/notes/n";
        let mut disk = Disk::with_files(&[(place, "n.m4a"), (place, "n_speakr.txt")]);
        let mut clerk = Clerk { seconds: Some(7), speakr: Some(service()), ..Clerk::default() };
        assert_eq!(write_entry(&mut disk, &mut clerk, &note()), Ok(false));
        assert!(clerk.effects.is_empty(), "nothing more is asked of it");
        assert_eq!(disk.effects, ["has n_speakr.txt"]);
    }

    #[test]
    fn a_refused_upload_deletes_no_sound() {
        let place = "audio/notes/n";
        let mut disk = Disk::with_files(&[(place, "n.m4a")]);
        let mut clerk = Clerk {
            seconds: Some(7),
            speakr: Some(service()),
            uploaded: Some(UploadOutcome::TokenRefused),
            ..Clerk::default()
        };
        assert_eq!(write_entry(&mut disk, &mut clerk, &note()), Err(Fault::SpeakrRefused), "a refused token stalls");
        assert!(!clerk.effects.iter().any(|effect| effect.starts_with("delete")));
        assert!(!disk.effects.iter().any(|effect| effect.starts_with("put")));
    }

    #[test]
    fn writing_a_conversation() {
        let place = "audio/translations/t";
        let mut disk = Disk::with_files(&[(place, "t_conversation.md")]);
        disk.files[0].2 = b"# Conversation\n\n---\n\n- Hi\n".to_vec();
        let mut clerk = Clerk::default();
        assert_eq!(write_entry(&mut disk, &mut clerk, &(SummaryKind::Talk, "t".into())), Ok(true));
        assert_eq!(clerk.effects, ["hold", "Summing", "summarize - Hi", "marks"], "its words without their head");
    }

    #[test]
    fn scan_lacking_entries() {
        let mut disk = Disk::with_files(&[
            ("audio/notes/a", "a.m4a"),
            ("audio/notes/b", "b.m4a"),
            ("audio/notes/c", "c_summary.md"),
            ("audio/translations/t", "t_conversation.md"),
        ]);
        assert_eq!(
            scan(&mut disk, Some("b"), false),
            Ok(vec![(SummaryKind::Talk, "t".into())]),
            "without Speakr a note needs nothing; the conversation needs its summary"
        );
        assert_eq!(
            scan(&mut disk, Some("b"), true),
            Ok(vec![(SummaryKind::Note, "a".into()), (SummaryKind::Talk, "t".into())]),
            "with Speakr a note lacking its upload is scanned too"
        );
        let mut uploaded = Disk::with_files(&[("audio/notes/a", "a.m4a"), ("audio/notes/a", "a_speakr.txt")]);
        assert_eq!(scan(&mut uploaded, None, true), Ok(Vec::new()), "a note with its upload kept needs nothing");
    }

    #[test]
    fn wanted_on_audio_shelves() {
        assert_eq!(
            [Some(Shelf::Notes), Some(Shelf::Talks), Some(Shelf::News), None].map(is_wanted),
            [true, true, false, false]
        );
    }

    #[test]
    fn lacking_entries() {
        let files = |names: &'static [&'static str]| move |name: &str| Ok::<bool, ()>(names.contains(&name));
        type Case = (SummaryKind, &'static str, Option<&'static str>, bool, &'static [&'static str]);
        let table: [(Case, bool); 9] = [
            ((SummaryKind::Note, "n", None, false, &["n.m4a"]), false),
            ((SummaryKind::Note, "n", Some("n"), true, &["n.m4a"]), false),
            ((SummaryKind::Note, "n", None, true, &["n.m4a"]), true),
            ((SummaryKind::Note, "n", None, true, &["n.m4a", "n_speakr.txt"]), false),
            ((SummaryKind::Note, "n", None, true, &["n_speakr.txt"]), false),
            ((SummaryKind::Note, "n", None, true, &["n_transcript.md"]), false),
            ((SummaryKind::Talk, "t", None, false, &["t_summary.md"]), false),
            ((SummaryKind::Talk, "t", None, false, &["t_conversation.md"]), true),
            ((SummaryKind::Talk, "t", None, false, &["t_conversation.md", "t_summary.md"]), false),
        ];
        for ((kind, stem, recording, has_speakr, names), expected) in table {
            assert_eq!(is_lacking(kind, stem, recording, has_speakr, files(names)), Ok(expected), "{stem} {names:?}");
        }
        assert_eq!(is_lacking(SummaryKind::Note, "n", None, true, |_| Err(())), Err(()));
    }

    #[test]
    fn notes_wait_without_speakr_and_uploads_with_it() {
        let table = [
            ((SummaryKind::Note, None, false, false, false), Need::Nothing),
            ((SummaryKind::Note, Some("Words."), false, false, false), Need::Nothing),
            ((SummaryKind::Note, None, false, true, false), Need::Upload),
            ((SummaryKind::Note, None, false, true, true), Need::Nothing),
            ((SummaryKind::Talk, None, false, false, false), Need::Nothing),
            ((SummaryKind::Talk, Some("Words."), false, false, false), Need::Summary),
            ((SummaryKind::Talk, Some("- Hi"), true, false, false), Need::Nothing),
            ((SummaryKind::Talk, Some(""), false, false, false), Need::Nothing),
            ((SummaryKind::Talk, Some(" \n"), false, false, false), Need::Nothing),
        ];
        for ((kind, words, has_summary, has_speakr, has_upload), need) in table {
            assert_eq!(need_of(kind, words, has_summary, has_speakr, has_upload), need);
        }
        assert!(needs_summary(false, "Words.") && !needs_summary(true, "Words.") && !needs_summary(false, " \n"));
    }

    #[test]
    fn log_lines() {
        let line = |outcome: Result<bool, Fault>| to_log_line("n", &outcome, 12);
        assert_eq!(
            [line(Ok(true)), line(Ok(false)), line(Err(Fault::Temporary("gone".into())))],
            [Some("scribe: n: written in 12 ms".into()), None, Some("scribe: n: given up after 12 ms: gone".into())]
        );
        assert_eq!(
            [line(Err(Fault::Refused("no".into()))), line(Err(Fault::Offline("asleep".into())))],
            [Some("scribe: n: refused: no".into()), Some("scribe: n: not in a network: asleep".into())]
        );
    }
}
