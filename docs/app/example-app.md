# The example app

Every app of the R1 is Rust in `funcore` and `impshell`, and every app touches the same places: the words
the screen and the log share, the tree, a screen, a part with its own thread, and a kept file. This page
builds the smallest one, `COUNTER`: one screen and one number, a wheel that turns it and a click that
keeps it, in `.r1metal/counter/value`.

The example is not in the firmware. It is built once in a clean checkout to prove the page, and taken out
again; the app shown here is what a new app of the device adds. Apply the steps in order; the code compiles
when they are all in. The rules each step follows are in [Architecture](../architecture.md#rules-for-every-change).

`COUNTER` stands after `CALLS` in the tree's top level, shown always, with Material's `counter_1` icon. It
holds a number from 0 to 999999. The wheel turns it by one a detent; a click has its part write it; the
part reads the file at the start and reports the number it found. A number the file cannot give, or one
outside that range, reads as 0.

## 1. The words the screen and the log share

**`crates/funcore/src/domain/scene.rs`.** The screen's name is a word the log's `shows:` line and the
screen's bar both say, so it lives in the domain and the ui shows it from there (S4). Add the constant,
the `Scene` variant and its two words, and the test's row:

```rust
pub(crate) const COUNTER: &str = "COUNTER";
```

```rust
pub enum Scene {
    // ...
    Counter,
}
```

```rust
// in Scene::to_words
Scene::Counter => (COUNTER, ""),
```

```rust
// in the test's table
(Scene::Counter, ("COUNTER", "")),
```

The scene's second word is empty: a counter tells nothing about itself in its name.

## 2. The action that opens it

**`crates/funcore/src/domain/chat/tools.rs`** and **`crates/funcore/src/domain/uses.rs`.** A leaf of the
tree runs a `Use`, and `Use::Open` names a `Destination`. The same destination is what the conversation may
open, so it has one home, the model's tool, and both the screen tree and the tool read it (S3, S4). The
uses file keeps the word `counter` with the others (N3).

```rust
// Destination, with a word on what it is
// The worked example's screen: one number the wheel turns and a click keeps.
Counter,
```

```rust
// parse_destination
"open_counter" => Destination::Counter,
```

```rust
// USE_DEVICE's action enum, in its place
"open_counter",
```

```rust
// Use::to_word
Destination::Counter => "counter",
```

The tool's own description names the screen too, beside `wifi`: `..., wifi, the counter, brightness, ...`.
In the same file's tests, `action_acts` reads the new action, and `declared_words_parse`'s counts grow by
one each: the actions `use_device` declares, and of them those that open a screen (the loop in that test
then reads `open_counter` too):

```rust
// action_acts, in its table
(act("open_counter", None), Some(Act::Open(Destination::Counter))),
```

In `uses.rs`, `use_lines` gains an assertion of its own; the one there pins the words earlier firmware
kept, so it is not added to:

```rust
assert_eq!(
    [Destination::Counter, Destination::Brightness].map(|destination| Use::Open(destination).to_word()),
    ["counter", "brightness"]
);
```

## 3. The screen's state and its view

**`crates/funcore/src/ui/screen/mod.rs`** names the screen and the view; **`crates/funcore/src/ui/screen/counter.rs`**
holds what the screen decides; **`crates/funcore/src/ui/mod.rs`** gives the `Ui` the field. A screen maps
state to elements and input to actions, and draws nothing itself (S6). The number is the screen's state
because it is what the screen shows; the file is the part's.

```rust
// ui/screen/mod.rs, with the other modules and screens
pub(super) mod counter;

// Screen
// The worked example's screen.
Counter,

// View
Counter {
    name: &'a str,
    words: BarWords<'a>,
    value: &'a str,
},
```

```rust
// ui/screen/counter.rs, whole
//! The worked example's screen: one number the wheel turns and a click keeps.

use super::bar::BarWords;
use super::{Screen, View};
use crate::domain::counter::{self, Report};
use crate::domain::scene::COUNTER;
use crate::ui::Ui;
use alloc::string::String;
use core::fmt::Write;

#[derive(Default)]
pub(in crate::ui) struct Counter {
    pub(in crate::ui) number: i64,
    has_read: bool,
    pending_keep: Option<i64>,
}

impl Ui {
    pub(super) fn open_counter(&mut self) {
        self.screen = Some(Screen::Counter);
    }

    pub(super) fn turn_counter(&mut self, detents: i32) {
        self.counter.number = counter::step(self.counter.number, detents);
    }

    pub(super) fn keep_counter(&mut self) {
        self.counter.pending_keep = Some(self.counter.number);
    }

    /// Takes the number the part read from its file; true if the screen changed.
    #[must_use]
    pub fn take_counter_report(&mut self, report: Report) -> bool {
        let Some(number) = report.number.filter(|_| !self.counter.has_read) else {
            return false;
        };
        self.counter.has_read = true;
        let is_changed = self.counter.number != number;
        self.counter.number = number;
        is_changed && self.screen == Some(Screen::Counter)
    }

    /// Takes the number the screen asks to keep.
    pub fn take_counter_keep(&mut self) -> Option<i64> {
        self.counter.pending_keep.take()
    }

    pub(super) fn view_counter<'a>(&'a self, word: &'a mut String) -> View<'a> {
        word.clear();
        let _ = write!(word, "{}", self.counter.number);
        let value: &'a str = word;
        let words = BarWords { subject: Some(value), ..BarWords::default() };
        View::Counter { name: COUNTER, words, value }
    }
}
```

```rust
// ui/mod.rs, the field and its start
counter: screen::counter::Counter,
// ...
counter: screen::counter::Counter::default(),
```

`has_read` is what keeps a report from overwriting a number the owner has already turned: the part reports
once, at the start.

**`crates/funcore/src/ui/screen/shows.rs`** says what the screen is called in the scene and which view it
makes:

```rust
Screen::Counter => Scene::Counter,
// ...
Screen::Counter => self.view_counter(word),
```

## 4. Input and drawing

**`crates/funcore/src/ui/screen/input.rs`** routes the two controls. A click keeps, and a wheel step turns,
one detent a step. A left swipe goes back: the screen has no parent, so `go_back` returns to the menu, as
on every screen of the tree.

```rust
// a click
Some(Screen::Counter) => self.keep_counter(),
// the wheel
Some(Screen::Counter) => self.turn_counter(detents),
```

**`crates/funcore/src/ui/view/mod.rs`** draws the number large, three times the heading font, centred in
the room, then the bar. Drawing is composition's, not the screen's (S6).

```rust
// the number is three times the heading font
const COUNTER_SCALE: i32 = 3;

// in draw_view
View::Counter { name, words, value } => self.draw_counter(pen, name, &words, value),

// beside the other drawings
fn draw_counter(&self, pen: &mut Pen<'_, '_>, name: &str, words: &BarWords<'_>, value: &str) {
    pen.fill(pen.bounds(), self.roles.background);
    let (ruler, room) = (&self.ruler, self.ruler.room());
    let width = value.len() as i32 * ruler.cell() * COUNTER_SCALE;
    let left = ruler.centre_left(width);
    let top = room.y + (room.h - ruler.large() * COUNTER_SCALE) / 2;
    pen.text(None, &ruler.heading, (left, top), value, self.roles.text, COUNTER_SCALE);
    self.draw_bar(pen, name, words);
}
```

**`crates/funcore/src/ui/view/seat.rs`** puts the robot's mood at `Free` on this screen, as on brightness,
with no sight to follow:

```rust
None | Some(Screen::Volume | Screen::Brightness | Screen::Counter) => (Scene::Free, None),
```

## 5. The tree

**`crates/funcore/src/ui/screen/tree.rs`.** The node is a leaf whose content is the action, so the tree
builds it with `screen`; the `TREE` array grows by one, after `CALLS`; and the two places that act on a
destination, opening it and writing its subtitle, get their arm. A new app is a node like any other, and
its subtitle is its value (S4, N3).

```rust
const COUNTER_NODE: Node = screen(scene::COUNTER, icon!("counter_1"), Destination::Counter);
```

`TREE` grows to `[Node; 13]`, with `COUNTER_NODE` between `CALLS` and `CAMERA`.

```rust
// open_destination
Destination::Counter => self.open_counter(),

// write_node_word
Destination::Counter => drop(write!(text, "{}", self.counter.number)),
```

```rust
// the test beside the others
#[test]
fn counter_stands_after_calls() {
    let at = place(scene::COUNTER);
    assert_eq!(at, place(scene::CALLS) + 1, "the worked example's screen stands after CALLS");
    assert!(matches!(TREE[at].content, Content::Action(Use::Open(Destination::Counter))));
}
```

## 6. The decisions and the file's format

**`crates/funcore/src/domain/counter.rs`**, added to `domain/mod.rs` as `pub mod counter;`. Everything the
app decides is here: what the wheel does, the ends, what the file holds, how it reads, and the log line
(F3, S5). It does no I/O: the part reads and writes.

```rust
//! The counter's number, its kept file and its part's state.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;

/// The counter's directory in the safe.
pub const DIRECTORY: &str = ".r1metal/counter";
/// The file the number is kept in.
pub const FILE: &str = "value";
/// The number a file that reads nothing stands at.
pub const START: i64 = 0;
/// The most the wheel turns the number to.
pub const MAX: i64 = 999_999;

/// The number as its file holds it.
pub fn to_text(number: i64) -> String {
    format!("{number}\n")
}

/// The number a kept file's first line holds; `START` where it holds no number from `START` to `MAX`.
pub fn parse(text: &str) -> i64 {
    text.lines()
        .next()
        .and_then(|line| line.trim().parse::<i64>().ok())
        .filter(|number| (START..=MAX).contains(number))
        .unwrap_or(START)
}

/// The number after `steps` turns of the wheel.
pub fn step(number: i64, steps: i32) -> i64 {
    number.saturating_add(i64::from(steps)).clamp(START, MAX)
}

/// The log line of the number kept.
pub fn to_kept_line(number: i64) -> String {
    format!("counter: kept {number}")
}

/// The part's report.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    /// The number read from the kept file, at the start.
    pub number: Option<i64>,
}

/// The state the part's thread and the main loop share.
#[derive(Default)]
pub struct State {
    report: Report,
    keeps: VecDeque<i64>,
    is_working: bool,
}

impl State {
    /// Queues a number to keep.
    pub fn keep(&mut self, number: i64) {
        self.keeps.push_back(number);
    }

    /// The thread's next number to keep, which it then writes.
    pub fn next_keep(&mut self) -> Option<i64> {
        let number = self.keeps.pop_front()?;
        self.is_working = true;
        Some(number)
    }

    /// Merges the thread's report into the waiting one.
    pub fn add_report(&mut self, report: Report) {
        self.is_working = false;
        self.report.number = report.number.or(self.report.number);
    }

    /// Takes the report.
    pub fn take_report(&mut self) -> Report {
        core::mem::take(&mut self.report)
    }

    /// True while no number waits to be kept and none is being written.
    pub fn is_off(&self) -> bool {
        self.keeps.is_empty() && !self.is_working
    }
}
```

Its tests hold every rule, as N3 asks:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_text_round_trip() {
        assert_eq!(to_text(7), "7\n");
        assert_eq!(parse(&to_text(7)), 7);
    }

    #[test]
    fn unreadable_file_starts_from_zero() {
        for text in ["", "\n", "a word", "-1", "1000000"] {
            assert_eq!(parse(text), START, "{text:?}");
        }
    }

    #[test]
    fn wheel_steps_and_stops_at_the_ends() {
        assert_eq!(step(7, 1), 8);
        assert_eq!(step(7, -1), 6);
        assert_eq!(step(START, -1), START);
        assert_eq!(step(MAX, 1), MAX);
    }

    #[test]
    fn report_and_keeps() {
        let mut state = State::default();
        assert!(state.is_off());
        state.keep(7);
        assert!(!state.is_off());
        assert_eq!(state.next_keep(), Some(7));
        assert!(!state.is_off(), "a number being written is work");
        state.add_report(Report::default());
        assert!(state.is_off());
        state.add_report(Report { number: Some(5) });
        state.add_report(Report::default());
        assert_eq!(state.take_report().number, Some(5), "the read number stays until it is taken");
        assert_eq!(state.take_report().number, None);
    }
}
```

## 7. The part and its thread

**`crates/impshell/src/counter/mod.rs`**, added to `main.rs` as `mod counter;`. A part has one thread, one
`Board` of its funcore state, and a handle the main loop keeps; the thread performs effects and decides
nothing (F1, F2, F5). Reading the file is an effect, parsing is `counter::parse`, writing is `to_text`, and
the log line is `to_kept_line`.

```rust
//! The counter's part: its thread reads the kept number at the start and writes it when the screen keeps it.

use crate::log;
use crate::storage::Data;
use crate::sync::Board;
use r1_funcore::domain::counter::{self, Report, State};
use std::io;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::thread;

fn read(data: &Data) -> i64 {
    if !data.wait_decided() {
        return counter::START;
    }
    match data.text(counter::DIRECTORY, counter::FILE) {
        Ok(Some(text)) => counter::parse(&text),
        Ok(None) => counter::START,
        Err(e) => {
            log!("counter: reading the kept number: {e}");
            counter::START
        }
    }
}

fn work(data: Data, board: Arc<Board<State>>) {
    let number = read(&data);
    board.lock().add_report(Report { number: Some(number) });
    board.raise();
    loop {
        let number = board.wait(State::next_keep);
        match data.put(counter::DIRECTORY, counter::FILE, counter::to_text(number).as_bytes()) {
            Ok(()) => log!("{}", counter::to_kept_line(number)),
            Err(e) => log!("counter: writing the number: {e}"),
        }
        board.lock().add_report(Report::default());
        board.raise();
    }
}

/// The main loop's handle of the counter's thread.
pub struct Counter {
    board: Arc<Board<State>>,
}

impl Counter {
    /// Starts the thread, which reads the kept number from `data`.
    pub fn start(data: Data) -> io::Result<Counter> {
        let board = Arc::new(Board::new(State::default())?);
        let worker = Arc::clone(&board);
        thread::Builder::new().name("counter".into()).spawn(move || work(data, worker))?;
        Ok(Counter { board })
    }

    /// Readable when the thread has news.
    pub fn fd(&self) -> RawFd {
        self.board.fd()
    }

    /// Hands the thread a number to keep.
    pub fn ask(&self, number: i64) {
        self.board.lock().keep(number);
        self.board.notify();
    }

    /// Takes the thread's report.
    pub fn latest(&self) -> Report {
        self.board.take(State::take_report)
    }

    /// True while the thread writes nothing.
    pub fn is_off(&self) -> bool {
        self.board.lock().is_off()
    }
}
```

`data.wait_decided()` waits for the storage thread to mount the partition or decide it has none; a file
written before that would fail. The part is handed `storage.within(&[counter::DIRECTORY])`, so it reaches
that directory and no other, and the directory is made by `put` the first time the number is kept.

**`crates/impshell/tests/boundaries.rs`** gains `"counter"` in the features' layer, beside `"cost"` and
`"gallery"`; a module in no layer fails that test.

## 8. The main loop

**`crates/impshell/src/app/mod.rs`, `start.rs`, `serve.rs` and `steer.rs`.** A part costs one name in
`sources!`, a field of `Parts`, a line in `Parts::is_quiet`, a line to start it, an arm in `serve` and a
line in `steer` (F4, F5).

```rust
// app/mod.rs
use crate::counter::Counter;
// sources!
Speakr, Calls, Counter,
// Parts
counter: Counter,
// Parts::is_quiet
self.counter.is_off(),
```

```rust
// app/start.rs
use crate::counter::Counter;
use r1_funcore::domain::{counter, device, /* ... */};
// ...
let counter = Counter::start(storage.within(&[counter::DIRECTORY]));
let counter = require(&mut epoll, Epoll::add, Source::Counter, counter, Counter::fd);
// ...
parts: Parts {
    // ...
    counter,
}
```

```rust
// app/serve.rs, in the Source match
Source::Counter => {
    let report = self.parts.counter.latest();
    self.cycle.note_change(self.ui.take_counter_report(report));
}
```

```rust
// app/steer.rs, after the other requests each pass
if let Some(number) = self.ui.take_counter_keep() {
    self.parts.counter.ask(number);
}
```

The click only records what the screen wants; the pass that steers hands it to the part. The report comes
back on the board and the main loop gives it to the screen, so the screen never touches the file.

## 9. The docs a real app changes

A real app, kept in the firmware, also changes these; the example leaves them out because it is not kept.

- **`crates/funcore/src/fixtures.rs`**: a row in `file_paths_stable`, so the path stays as an updated
  device finds it:

  ```rust
  (counter::DIRECTORY, counter::FILE, ".r1metal/counter/value"),
  ```

- **`docs/app/interface.md`**: the `COUNTER` row in the screen tree's top level, the `COUNTER` row in the
  subtitles, the word `counter` in the uses list, and a section on what the screen does.
- **`docs/firmware/storage.md`**: a row in the layout table:

  ```markdown
  | `.r1metal/counter/value` | the counter's number, one line: `N` ([the example](../app/example-app.md)) |
  ```

- **`docs/overview.md`**: the page in the App table's list, and the module in the source tree's rows.
- **`docs/architecture.md`**: nothing per app; the [Recipes](../architecture.md#recipes) are the list of
  places, and this page is the new app's.

## 10. Check it

**`crates/funcore/examples/shot/main.rs`.** The shot renders only the screens its `SCREENS` lists, so the
app gets a row there, the array's length growing by one:

```rust
("counter", &[Open("COUNTER")]),
```

The narrow tests first, then the whole gates:

```
cargo test -p r1-funcore --lib counter
cargo test -p r1-funcore --lib file_paths_stable
cargo test -p r1-funcore --lib use_lines
cargo test -p r1-funcore --lib scene_words
cargo test -p r1-funcore --lib action_acts
cargo test -p r1-funcore --lib declared_words_parse
cargo test -p r1-impshell --test boundaries
cargo run -p r1-funcore --release --example shot -- themes out/counter
scripts/gates.sh
```

The shot writes `out/counter/stage_counter.png` and the same screen in the other five themes; look at it
against the [Style guide](style-guide.md), then on the device. `scripts/gates.sh` runs the tests, both
clippy builds, the formatter and the visibility check, in the Lima VM on macOS. The screen has no host test:
the [Testing table](../architecture.md#tests) sends every screen to the shot's renders alone.
