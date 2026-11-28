# R1 Hermes remote: fork plan

A fork of r1metal that turns the Rabbit R1 into a push-to-talk remote for a self-hosted Hermes agent.
This file is for the coding agent that does the work. Read `docs/overview.md` and `docs/architecture.md`
in full first, as upstream's README demands; every path below is relative to the source repo.

Read on 2026-11-28. Nothing here has been run on a device.

| Source | Pin |
|---|---|
| https://github.com/nesdeq/r1metal-rabbit-r1-source | `2fea7d6` (2026-11-25, v0.2.0, GPL-2.0-or-later) |
| https://github.com/nesdeq/r1metal-rabbit-r1 (images, `r1` CLI docs) | `190e394` (2026-11-23) |
| https://github.com/NousResearch/hermes-agent `gateway/platforms/api_server.py` | `29bbd2d` (2026-11-28) |
| https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server | read 2026-11-28 |
| https://murtaza-nasir.github.io/speakr/user-guide/api-reference/ | read 2026-11-28, first 100,000 characters |
| https://docs.netbird.io/client/environment-variables and https://docs.netbird.io/use-cases/netbird-on-faas | search excerpts read 2026-11-28; read both pages in full before phase 1 |

## Decisions (owner, 2026-11-28)

| Topic | Decision |
|---|---|
| Base | Fork `r1metal-rabbit-r1-source`. Stays GPL-2.0-or-later. |
| Network | NetBird's own client runs on the R1 as a real peer. No gateway, and none of upstream's WireGuard. The battery cost is accepted. SIM data, WiFi when a known network is in reach (upstream behaviour). |
| Speech | OpenAI direct from the R1 for transcription and the spoken reply, as upstream does. This traffic does not use NetBird. Speech stays on a hosted service: the Mac has not the computing power to run it (owner, 2026-11-28). Another hosted speech service may replace OpenAI later (phase 8). |
| Apps | Native firmware only, a hard requirement. Every app is Rust in `funcore` + `impshell`. There will be few. |
| Keep | Voice conversation (re-pointed at Hermes), session list, settings, WiFi, mobile data, all six themes, the camera driver (photos sent to Hermes), the notes recorder (uploads to Speakr). |
| Remove | Signal, calls, news, browser, bell, translator, pixel cam, Pokédex, rolls and video, the robot's memory and tools, lending the SIM to a computer, and with it the router, its address translation and upstream's WireGuard. |
| Later | Proactive alerts from Hermes. Not in this plan. |
| Machines | One Mac is the dev machine (the R1 on its USB cable), the Hermes machine and a NetBird peer. |

## Target shape

```
R1 (fork)                                                   the Mac (NetBird peer)
  hold-to-talk ── audio ─────────────────────────────────▶ OpenAI (direct, TLS)
  conversation ─┐
  notes ────────┴ SOCKS5 127.0.0.1:1080 ─▶ netbird (child process, netstack mode)
                                              └─ NetBird's WireGuard, P2P or relayed ─▶ Hermes API :8642, Speakr
```

- NetBird's Go client runs as a child process in netstack mode (`NB_USE_NETSTACK_MODE=true`): WireGuard
  and its TCP/IP stack in userspace, no TUN device, no routes, no netfilter, which upstream's kernel
  has compiled out. It exposes the NetBird network as a SOCKS5 proxy on loopback
  (`NB_SOCKS5_LISTENER_PORT`, default 1080). The firmware dials Hermes and Speakr through that proxy.
- Netstack mode has no DNS: peers are reached by NetBird IP only. The Hermes address is kept as an IP.
- The tunnel is end to end between the R1 and the Mac, so plain HTTP to Hermes inside it is acceptable.
- Hermes must listen on the Mac's NetBird address (`API_SERVER_HOST`), not only `127.0.0.1`, and the
  NetBird access policy must let the R1's group reach ports 8642 and Speakr's.
- This departs from upstream's "one static binary, no second process" design. That is the accepted price
  of not rewriting NetBird's management, signal, ICE and relay protocols in Rust.

## What upstream already provides

- **Dev loop.** `cargo r1 build`, `cargo r1 flash` (inactive A/B slot, user data kept), `cargo r1 sh VERB`
  (`input ptt down|up`, `input wheel N`, `input touch X Y`, `chat TEXT`), `cargo r1 logs -f`,
  `cargo r1 record FILE.mp4`, `cargo r1 pull|push`. On macOS the build runs in the Lima VM `r1metal`.
- **Host checks.** `scripts/gates.sh` (tests, clippy twice, fmt, visibility), about 2,900 tests, and
  `cargo run -p r1-funcore --example shot -- ...` renders screens to PNG with no device.
- **Recipes** in `docs/architecture.md`: a new part, a new screen in the tree, a new voice job, a new kept
  file, a new user of the network. Follow them; do not build a second home for a concept.

## What has to change

| Area | Today | Change |
|---|---|---|
| NetBird | None. Process 1 (`impshell/src/pid1.rs`) starts and supervises one program, the app. The disk has no shell, no libc, no `/etc/resolv.conf` and no CA bundle; the radio is powered only while a thread holds the network (`Online::hold`). | A new part that owns the `netbird` child: starts it while the device is awake and the service is wanted, holds the network for it, stops it before sleep, reports up, down and why. Each of the gaps in the left column has to be filled for a Go program (see Test first). |
| Dialling | `impshell/src/net/dial.rs` connects directly; `codec::http` refuses `http` and `ws`; every connection gets TLS (`tls::Stream`). | A SOCKS5 client (the handshake's bytes in `funcore/src/net/`, the connection in `dial.rs`) and plain HTTP only for a connection made through it. Nothing else loses TLS. |
| Conversation | `impshell/src/chat/turn.rs` + `funcore/src/openai/chat/` speak OpenAI's Responses WebSocket, with instructions, memory, tools and compaction. | A Hermes turn: `POST /api/sessions/{id}/chat/stream`, body `{"message": ...}`, bearer key, SSE (`assistant.delta`, `tool.started`, `tool.completed`, `tool.failed`, then `run.completed` / `run.failed` / `run.cancelled`; skip lines starting with `:`). `funcore/src/openai/sse.rs` already parses SSE. Instructions, memory, recollection and tools go: Hermes owns them. |
| Speech | `openai::transcript::transcribe` (`gpt-transcribe`) and the reader (`gpt-realtime-2.1-mini`, passages from `domain::chat::passage`). | Kept as is. Keep the boundary narrow so speech can move to another service later. |
| Sessions | One endless conversation. | New screen: `GET /api/sessions?limit=&offset=`, `POST /api/sessions`, pick one, keep the current id as a kept file. Wheel scrolls, button picks, a line for NEW. |
| Photos | `Beckon::Look` makes a 1024x1024 `camera::Shot` that waits for the next message (`Chore::Show`, `Turns::take_photo`). | Same flow, sent to Hermes as an inline image. Hermes accepts inline images only, no file uploads. Verify the session chat body takes image content; if not, use `/v1/responses` with `X-Hermes-Session-Id`. |
| Notes | `impshell/src/memos/` records AAC at 64 kbit/s; the scribe (`memos/scribe.rs`) transcribes and summarizes through OpenAI. | Scribe uploads instead: `POST /api/v1/recordings/upload`, multipart field `file` (+ `title`, `idempotency_key`), `Authorization: Bearer`. Status: `GET /api/v1/recordings/{id}/status`. Keep the backlog and retry rules. |
| Secrets | OpenAI key via `r1 flash` / `r1 key`; tunnel config via console `tunnel BASE64` or QR. | Add the NetBird setup key (and management URL if self-hosted), the Hermes address + key and the Speakr address + token the same way: console verbs and kept files in the safe. NetBird's own state directory lives in the safe too. |
| Start-up | The safe's passphrase is typed on the device at every start. | Blocks an unattended flash loop. Add a console verb, in debug-shell builds only, that hands the passphrase to the safe's window. |

## Phases

Each phase ends with the gates green and a check on the device. Do not start a phase before the last one's
device check has passed.

**0. Baseline and loop**
1. Fork the source repo and clone the fork. On the Mac: `brew install lima`, then
   `scripts/setupcodebase.sh` (first build fetches about 17 GB). Commit this file at the root.
2. Flash an unmodified build to the R1. Confirm chat, LTE and WiFi work. Record build and flash times.
3. Add `AGENTS.md` (and `CLAUDE.md` pointing at it): read-first pages, the gates, the loop below.
4. Add `scripts/loop.sh`: gates, build, flash, wait for `r1 sh ping`, open the safe, run a smoke file
   through `r1 sh -`, save a screenshot and the log tail. One command, non-zero exit on any failure.
5. Add `r1 shot FILE.png` to the flasher (one frame of the live screen; the recording function already
   streams frames) so an agent can look at the device.
6. Console verb for the safe's passphrase (debug-shell builds).
7. `shot live`: the real interface run on the Mac with every part faked, shown on a page at
   `127.0.0.1:8480` that sends the wheel, the button and a finger, so screens can be tried without the R1.
   A mode of `crates/funcore/examples/shot/`, reusing its fakes and its event words.

**1. NetBird on the R1**
Do it in this order, and stop at the first step that fails:
1. Spike, no firmware design yet: get NetBird's linux arm64 client onto the device, start it by hand from
   a throwaway build in netstack mode with a setup key (`netbird up -F`), and see the R1 appear as a peer
   in the NetBird dashboard. This proves or kills the approach.
2. The part that owns the child process, its network hold, its start and stop around sleep, its log lines.
3. The SOCKS5 client and plain HTTP through it; console verbs for the setup key, the Hermes address and key.

Check: a console verb fetches Hermes `GET /health` through NetBird over LTE with WiFi off, and again after
a sleep and wake. Record how long from wake to first byte, and whether the path is P2P or relayed.

**2. Hermes conversation**
Replace the OpenAI turn with the Hermes turn; keep transcription and the spoken reply. Check:
`r1 sh chat hello` and a held-button turn both show and speak Hermes's reply.

**3. Sessions**
List, new, switch, current session kept across restarts and shown in the bar. Check: a session started on
the R1 appears in Hermes, and switching changes what Hermes remembers.

**4. Photos**
A photo taken for the robot goes with the next message. Check: Hermes describes it.

**5. Notes to Speakr**
Check: a note recorded on LTE appears in Speakr and reaches `COMPLETED`; one recorded offline uploads later.

**6. Strip**
First hide: take the removed features out of `TREE` (`ui/screen/tree.rs`), the way the `extras` feature
hides the Pokédex, and stop starting their parts. Then delete module by module, gates green after each.
Hiding first keeps upstream merges possible while the fork settles.

**7. App recipe**
A worked example app (smallest possible: one screen, one part, one kept file) and an `AGENTS.md` section
that lists every place a new app touches, taken from `docs/architecture.md`.

**8. Other speech service (optional)**
No speech runs on the Mac. If the owner wants one, behind a setting, send transcription and the spoken
reply to another hosted speech service instead of OpenAI, direct from the R1 like OpenAI's. Measure
release-to-first-word and release-to-first-sound against OpenAI on the same phrases, on LTE. Keep
whichever the owner prefers; the other stays selectable.

## Test first: things that could change the plan

1. **Session ownership.** Hermes refuses with 409 to bind a session another surface owns (CLI, messaging
   apps). Find out whether sessions started in Conduit or the dashboard can be continued through the API
   server. If not, the session list filters to its own, or the fork speaks the dashboard API (port 9119)
   as Conduit does.
2. **Build and flash time.** Release builds use full LTO in one codegen unit. If a loop is too slow, add a
   faster dev profile for iteration and keep release for what stays on the device. Measured on the Mac
   (24 cores, VM with all of them and 32 GiB), 2026-11-28: first setup and build 9 min 23 s from a fresh
   clone; `r1 build` with nothing changed 12 s, after a change to impshell 75 s, after a change to funcore
   127 s; `scripts/gates.sh` 5 min 12 s. Flash time not measured yet.
3. **NetBird as a child process.** None of this is proven on the device; the phase 1 spike answers it.
   - Where the binary lives: in the boot image's ramdisk (check the `boot` partition's size first; the
     image is about 20 MB today) or on the data partition, pushed with `r1 push`.
   - What a Go program expects and the device lacks: a resolver (`/etc/resolv.conf`; upstream resolves
     names itself over TLS), CA roots (`SSL_CERT_FILE`; upstream compiles its roots in), a loopback
     interface that is up, a writable state directory, a home for its log.
   - Memory and CPU beside a firmware that draws at 60 fps on the same four small cores.
   - Connect time after each wake, and the path on carrier NAT: expect relayed more often than P2P.
   - IPv6-only APNs, where upstream reaches IPv4 through NAT64 itself and a Go program will not.
   - `crates/impshell/tests/boundaries.rs`: the new part must pass the layer rules, with every decision
     about the child (when to start, stop, retry) in `funcore`.
   - Fallback if the spike fails: NetBird in TUN mode, which needs kernel options upstream removed
     (policy routing), or the gateway design this plan first had.
4. **Reply latency.** A Hermes turn with tools can run long. Upstream fails a turn after 120 s without
   data; Hermes sends keepalive comments every 10 s, which should count as data.
5. **Upstream churn.** One developer. The source repo has no tags: each release lands as one commit whose
   `Cargo.toml` names the version (`2fea7d6` is 0.2.0), and the release tags (`v0.2.0`) are in the
   images repo. Rebase on such a release commit, matched to its tag in the images repo.
