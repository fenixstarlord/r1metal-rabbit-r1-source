# Agents

This repo is a fork of r1metal that turns the Rabbit R1 into a push-to-talk remote for a self-hosted
Hermes agent. [PLAN.md](PLAN.md) is the plan: its decisions, its phases and what each phase's device
check is. One branch per phase; the owner merges.

## Read first

1. [README.md](README.md), [docs/overview.md](docs/overview.md) and [docs/architecture.md](docs/architecture.md), in full.
2. [PLAN.md](PLAN.md), and the phase you work on.
3. The docs page of every area you touch: the tables in `docs/overview.md` name it.

## Rules

- Every change follows [Rules for every change](docs/architecture.md#rules-for-every-change): every
  decision in `funcore`, every effect in `impshell` (F1–F5), one module per concern and one home per
  concept (S1–S6), names, comments and tests (N1–N3). Find the concept's home under
  [One home for each concept](docs/architecture.md#one-home-for-each-concept) and extend it; never build a
  second one beside it.
- Doc comments only on `pub` items, one line each; otherwise a comment only for a why the code cannot show.
- The docs change with the code, in the voice of the page they are on: what the code does, in the
  present tense. A path, verb or file named in the docs stays true.
- Keep PLAN.md true. When a fact in it turns out wrong, fix it in the same commit.
- Don't reopen PLAN.md's decisions. If the code or the device contradicts one, stop and say so.

## Adding an app

Every app touches the same places. The [recipe](docs/architecture.md#a-new-app) says what each home owns,
and [the example app](docs/app/example-app.md) builds the smallest one, `COUNTER`, step by step. Check each
against the code; the list below is the order a builder goes in.

- [ ] The words the screen and the log share in `domain::scene`, never in the ui (S4).
- [ ] Its leaf's action: a `Destination` variant, `parse_destination`, `USE_DEVICE`'s action enum and
      `Use::to_word`; the uses file keeps the word.
- [ ] Its `Screen` variant and `Scene` words; a file in `ui/screen/` with the screen's state, its `open_*`,
      its click and wheel arms and its view; its state a field of the `Ui`; the arms in `shows.rs` and
      `input.rs`.
- [ ] Its drawing in `ui/view/` with the elements and the theme's roles (S6), and its robot's mood in
      `ui/view/seat.rs` where it is not the usual one.
- [ ] Its node in `TREE` (`ui/screen/tree.rs`), with `Presence` where it is not always shown, and its arms
      in `open_destination` and `write_node_word`; `Screen::parent` says where back goes.
- [ ] Its kept file: the directory and name as `pub const`s in the funcore module that owns the format,
      `to_*` and `parse` beside them (F3), the path in `fixtures::file_paths_stable`, the row in
      [Storage](docs/firmware/storage.md#layout), and a round-trip test.
- [ ] Its funcore state in one module (S5): one `State` on a `Board`, one `Report`, `is_off`, and a test
      for every decision and format (N3).
- [ ] Its part in `impshell`: its thread and handle, `mod` in `main.rs`, a name in `sources!`, a `Parts`
      field, its `is_off()` in `Parts::is_quiet`, and one line each in `start.rs`, `serve.rs` and
      `steer.rs`; its layer in `crates/impshell/tests/boundaries.rs`.
- [ ] Its rows in [Interface](docs/app/interface.md) (the screen tree, the subtitles and the uses), in
      [Storage](docs/firmware/storage.md#layout), in [Overview](docs/overview.md#pages), and in the shot's
      `SCREENS` (`crates/funcore/examples/shot/main.rs`) for the renders.
- [ ] The narrow tests, the shot's renders and `scripts/gates.sh`; the screen itself is judged on the
      device, never by a host test.

## The gates

`scripts/gates.sh` runs the six gates the README lists (tests, ignored tests, clippy twice, fmt,
visibility) and exits non-zero if any failed. On macOS it runs itself in the Lima VM `r1metal`; a single
command runs there as `limactl shell --workdir "$PWD" r1metal cargo test -p r1-funcore`. A clean run takes
about 5 minutes. The gates are green before every commit; they are a floor, not proof.

## Without the device

- `cargo run -p r1-funcore --example shot -- debug out/debug.png` renders a screen to a PNG.
- `cargo run -p r1-funcore --release --example shot -- live` runs the interface on the Mac with every part
  faked, at `http://127.0.0.1:8480/`, steered by the wheel, the button and a finger from the page.

## The device

- Only the agent the owner talks to touches the R1 (`cargo r1 flash`, `sh`, `logs`, `push`, `pull` and the
  rest). `r1` runs natively on macOS, for USB; the VM has no USB.
- Ask the owner before the first flash of a session, before `flash --wipe` and before `r1 stock`: each can
  erase the R1.
- macOS asks "Allow accessory to connect?" after every reboot of the R1, unless the owner has set accessories
  to connect automatically when unlocked.
- `scripts/loop.sh` is the device loop in one command: gates (`--no-gates` skips them), build, flash,
  ping, the safe opened with the passphrase from the macOS Keychain item `r1metal-safe`, `scripts/smoke.r1`,
  a screenshot and the log's tail into `logs/loop/`. It stops at the first failing step.
- A phase is done only when its device check in PLAN.md has passed on the R1. Say what was run and seen;
  say plainly what could not be checked.

## Secrets and private data

- Never ask for a key, token or passphrase in a chat, and never commit or log one. The owner types it at
  the tool's own prompt (`r1 flash`, `r1 key`) or on the R1.
- `logs/` and `stock/` are untracked: logs hold network names, addresses and device identifiers, and
  `stock/` is Rabbit's firmware. Neither is committed or sent anywhere.

## Workers

Coding tasks may go to worker agents, one task brief each. A worker:

- edits only the working tree of this repo, and only the files its task needs;
- runs `scripts/gates.sh`, or single cargo commands in the VM, until they pass;
- never commits, pushes, switches branches or changes git history;
- never touches the R1, `adb`, `fastboot` or the VM's configuration, and never runs `cargo r1` beyond
  `build` and `visibility`;
- never reads `logs/`;
- ends with what it changed, why, and what the gates said, including anything it could not finish.

The agent that gave the task reviews the diff against these rules, runs the gates and commits.
