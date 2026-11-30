# R1 Hermes remote: fork plan

A fork of r1metal that turns the Rabbit R1 into a push-to-talk remote for a self-hosted Hermes agent.
This file is for the coding agent that does the work. Read `docs/overview.md` and `docs/architecture.md`
in full first, as upstream's README demands; every path below is relative to the source repo.

Read on 2026-11-28. Nothing here has been run on a device. The network changed from NetBird to two
WireGuard tunnels the same day (owner, 2026-11-28).

| Source | Pin |
|---|---|
| https://github.com/nesdeq/r1metal-rabbit-r1-source | `2fea7d6` (2026-11-25, v0.2.0, GPL-2.0-or-later) |
| https://github.com/nesdeq/r1metal-rabbit-r1 (images, `r1` CLI docs) | `190e394` (2026-11-23) |
| https://github.com/NousResearch/hermes-agent `gateway/platforms/api_server.py` | `29bbd2d` (2026-11-28) |
| https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server | read 2026-11-28 |
| https://murtaza-nasir.github.io/speakr/user-guide/api-reference/ | read 2026-11-28, first 100,000 characters |
| Ubiquiti's help pages on the UniFi WireGuard VPN server | not read yet; read before phase 1 |

## Decisions (owner, 2026-11-28)

| Topic | Decision |
|---|---|
| Base | Fork `r1metal-rabbit-r1-source`. Stays GPL-2.0-or-later. |
| Network | Two WireGuard tunnels from the R1, each to the UniFi router of one site, which runs WireGuard's server: one to the Hermes site, one to the Speakr site. Upstream's own WireGuard carries both; no NetBird, no gateway, no second program. SIM data, WiFi when a known network is in reach (upstream behaviour). |
| Speech | OpenAI direct from the R1 for transcription and the spoken reply, as upstream does. This traffic does not use the tunnels. Speech stays on a hosted service: the Mac has not the computing power to run it (owner, 2026-11-28). Another hosted speech service may replace OpenAI later (phase 8). |
| Apps | Native firmware only, a hard requirement. Every app is Rust in `funcore` + `impshell`. There will be few. |
| Keep | Voice conversation (re-pointed at Hermes), session list, settings, WiFi, mobile data, all six themes, the camera driver (photos sent to Hermes), the notes recorder (uploads to Speakr), upstream's WireGuard (it carries the tunnels). |
| Remove | In phase 13, once every phase before it has passed its check; until then every built-in app stays and works (owner, 2026-11-28): news, browser, translator, Pokédex, the robot's memory and tools, with upstream's OpenAI turn and the OpenAI scribe. Kept (owner, 2026-11-29): the bell, Signal and its calls, the pixel cam, the cameras with the photo and video rolls, and lending the SIM to a computer with the router and its address translation. |
| Later | Proactive alerts from Hermes. An offline maps app (map tiles on the data partition, drawn by the R1), after phase 14 shows whether the R1 can know where it is. Not in this plan. The bell's reminders pulled from Hermes, which syncs them with the owner's Apple Reminders (owner, 2026-11-29). |
| Machines | One Mac is the dev machine (the R1 on its USB cable) and the Hermes machine, on the Hermes site's network. Speakr runs on a machine on another network, the Speakr site. Each site's gateway is a UniFi router with WireGuard built in. |

## Target shape

```
R1 (fork)
  hold-to-talk ── audio ───────────────────────────────────────▶ OpenAI (direct, TLS)
  conversation ── tunnel "hermes" ─▶ UniFi router, Hermes site ─▶ the Mac: Hermes API :8642
  notes ───────── tunnel "speakr" ─▶ UniFi router, Speakr site ─▶ Speakr's machine
```

- Each tunnel is upstream's WireGuard (`net::wireguard`, the side that begins) to that site's router. The
  firmware makes a TUN device per tunnel and a kernel route for the one address of the tunnel's service
  over it; the kernel's own TCP does the rest, so no TCP/IP stack in userspace. Plain routes need no
  policy routing, which upstream's kernel has compiled out; `CONFIG_TUN` is in, and `sys/iface.rs`
  already opens TUN devices and adds routes.
- Only the service's address is routed into its tunnel, whatever the config's `AllowedIPs` say, so a
  config exported from UniFi is imported as it is. Hermes and Speakr are kept as LAN IP addresses; no DNS
  inside a tunnel.
- The Hermes tunnel is up while the device is awake and a Hermes config is kept, and goes down before
  sleep. The Speakr tunnel is up only for an upload and goes down after it. Each holds the network while
  up (`Online::hold`).
- The R1 always begins; nothing reaches it from outside, so no `PersistentKeepalive` is needed. A
  carrier's NAT that forgets the tunnel's port between packets is met by the R1's next packet.
- Each tunnel ends at a router, not at the service. Inside it, plain HTTP to Hermes and Speakr; the last
  hop, router to service, is plain HTTP on the owner's own LAN, the Hermes key and the Speakr token with it.
- Hermes listens on the Mac's loopback alone (`API_SERVER_HOST`). A relay on the Mac's LAN address, port
  8642, passes plain TCP on to it and takes connections from the R1's tunnel address only. Each router's
  firewall must let the R1's VPN client reach only its service's port (Hermes 8642, Speakr's), not the
  rest of the LAN.
- Upstream's one static binary, with no second process, stays as it is.

## What upstream already provides

- **Dev loop.** `cargo r1 build`, `cargo r1 flash` (inactive A/B slot, user data kept), `cargo r1 sh VERB`
  (`input ptt down|up`, `input wheel N`, `input touch X Y`, `chat TEXT`), `cargo r1 logs -f`,
  `cargo r1 record FILE.mp4`, `cargo r1 pull|push`. On macOS the build runs in the Lima VM `r1metal`.
- **Host checks.** `scripts/gates.sh` (tests, clippy twice, fmt, visibility), about 2,900 tests, and
  `cargo run -p r1-funcore --example shot -- ...` renders screens to PNG with no device.
- **WireGuard.** `funcore/src/net/wireguard/`: the side that begins, its handshake (Noise IKpsk2), cookies,
  replay window, one peer's sessions and timers as the whitepaper sets them, and `Config::parse` of the
  text `wg-quick` takes. X25519 and the ciphers over AWS-LC in `impshell/src/crypto/wireguard.rs`. The
  peer's name is looked up again when it stops answering. Today only the router uses it.
- **Homes** in `docs/architecture.md` ("One home for each concept"): where a part, a screen in the tree,
  a voice job, a kept file and a user of the network belong. Follow them; do not build a second home for a
  concept. Step-by-step recipes are phase 7's.

## What has to change

| Area | Today | Change |
|---|---|---|
| Tunnels | Upstream's WireGuard serves the router alone: one config, kept in `.r1metal/router/tunnel`, carrying a computer's packets on the cable, never the R1's own. `Config::parse` refuses a config without `AllowedIPs = 0.0.0.0/0` or without an IPv4 `DNS`. The radio is powered only while a thread holds the network (`Online::hold`). | A new part that owns the device's own tunnels, one per kept config (`hermes`, `speakr`): the TUN device, the route for the service's address, the WireGuard peer between them, the network held while up; up and down as funcore decides (Hermes: while awake; Speakr: for an upload); reports up, down and why. It uses `net::wireguard` and `crypto/wireguard.rs` as they are, with no second WireGuard. `Config::parse` stops holding every config to the router's rules: the router keeps its checks, and a tunnel of the device's own takes a config whose `AllowedIPs` name only the far network and that has no `DNS`. |
| Dialling | `impshell/src/net/dial.rs` connects directly; `codec::http` refuses `http` and `ws`; every connection gets TLS (`tls::Stream`). | Plain HTTP only for a connection to a service's kept address while its tunnel is up. Nothing else loses TLS. |
| Conversation | `impshell/src/chat/turn.rs` + `funcore/src/openai/chat/` speak OpenAI's Responses WebSocket, with instructions, memory, tools and compaction. | A Hermes turn: `POST /api/sessions/{id}/chat/stream`, body `{"message": ...}`, bearer key, SSE (`assistant.delta`, `tool.started`, `tool.completed`, `tool.failed`, then `run.completed` / `run.failed` / `run.cancelled`; skip lines starting with `:`). `funcore/src/openai/sse.rs` already parses SSE. Hermes owns instructions, memory, recollection and tools. Upstream's OpenAI turn stays in the code with its own, and is what the conversation uses while no Hermes address and key are kept, until phase 13 removes it. |
| Speech | `openai::transcript::transcribe` (`gpt-transcribe`) and the reader (`gpt-realtime-2.1-mini`, passages from `domain::chat::passage`). | Kept as is. Keep the boundary narrow so speech can move to another service later. |
| Sessions | One endless conversation. | New screen: `GET /api/sessions?limit=&offset=`, `POST /api/sessions`, pick one, keep the current id as a kept file. Wheel scrolls, button picks, a line for NEW. |
| Photos | `Beckon::Look` makes a 1024x1024 `camera::Shot` that waits for the next message (`Chore::Show`, `Turns::take_photo`). | Same flow, sent to Hermes as an inline image. Hermes accepts inline images only, no file uploads. Verify the session chat body takes image content; if not, use `/v1/responses` with `X-Hermes-Session-Id`. |
| Notes | `impshell/src/memos/` records AAC at 64 kbit/s; the scribe (`memos/scribe.rs`) transcribes and summarizes through OpenAI. | While a Speakr address and token are kept, the scribe uploads instead, through the Speakr tunnel (upstream's OpenAI scribe stays for the translator, until phase 13; notes no longer use it, owner, 2026-11-29): `POST /api/v1/recordings/upload`, multipart field `file` (+ `title`, `idempotency_key`), `Authorization: Bearer`. Status: `GET /api/v1/recordings/{id}/status`. Keep the backlog and retry rules. |
| Secrets | OpenAI key via `r1 flash` / `r1 key`; the router's tunnel config via console `tunnel BASE64` or QR. | The two tunnel configs (UniFi's export, as text or QR) by name, the Hermes address + key and the Speakr address + token the same way: console verbs and kept files in the safe. |
| Start-up | The safe's passphrase is typed on the device at every start. | Blocks an unattended flash loop. Add a console verb, in debug-shell builds only, that hands the passphrase to the safe's window. |

## Phases

Each phase ends with the gates green and a check on the device. Do not start a phase before the last one's
device check has passed.

**0. Baseline and loop**
1. Fork the source repo and clone the fork. On the Mac: `brew install lima`, then
   `scripts/setupcodebase.sh` (first build fetches about 17 GB). Commit this file at the root.
2. Flash an unmodified build to the R1. Confirm chat, LTE and WiFi work. Record build and flash times.
   Done 2026-11-28 from a TrebleDroid GSI with the bootloader already unlocked: r1metal runs on slot b,
   WiFi joins (in the network 241 ms after the look for it began) and a chat turn is answered and spoken
   (answered in 2264 ms, the voice began 376 ms after its passage was asked for). LTE is not checked: the
   R1 has no SIM, and will have none until Hermes works (owner, 2026-11-28).
3. Add `AGENTS.md` (and `CLAUDE.md` pointing at it): read-first pages, the gates, the loop below.
4. Add `scripts/loop.sh`: gates, build, flash, wait for `r1 sh ping`, open the safe, run a smoke file
   through `r1 sh -`, save a screenshot and the log tail. One command, non-zero exit on any failure.
5. Add `r1 shot FILE.png` to the flasher (one frame of the live screen; the recording function already
   streams frames) so an agent can look at the device.
6. Console verb for the safe's passphrase (debug-shell builds).
   Steps 3 to 6 passed on the R1 on 2026-11-28: the loop flashed this fork's build, opened the safe with
   the passphrase from the Keychain, ran the smoke file and saved a screenshot of home.
7. `shot live`: the real interface run on the Mac with every part faked, shown on a page at
   `127.0.0.1:8480` that sends the wheel, the button and a finger, so screens can be tried without the R1.
   A mode of `crates/funcore/examples/shot/`, reusing its fakes and its event words.

**1. The Hermes tunnel**
Do it in this order, and stop at the first step that fails:
1. The owner, no firmware: on the Hermes site's UniFi router, a WireGuard VPN server, a client for the R1,
   and a firewall rule that lets that client reach only the Mac's port 8642. Hermes keeps listening on the
   Mac's loopback alone; a relay on the Mac's LAN address, port 8642, passes plain TCP on to it and takes
   connections from the R1's tunnel address only.
   Done 2026-11-28, but for the firewall rule, which is not confirmed: the owner's phone brought the tunnel
   up, and the relay runs under launchd (`ai.hermes.r1-wireguard-relay`). Hermes was not fetched from the
   phone; step 2 fetched it from the R1.
2. Spike, no firmware design yet: from a throwaway build, take that config, bring the tunnel up with a TUN
   device and a route for the Mac's address, and fetch `/health` from outside the Hermes site.
   Done 2026-11-28 on the local branch `spike/hermes-tunnel`, which is never merged. `Config::parse` took
   UniFi's export unchanged. Upstream's `Peer` between a TUN device and a UDP socket, with one host route
   for the Mac's address, carried the kernel's TCP: `GET /health` answered `200 OK` every 10 s, on the
   Hermes site's WiFi (the tunnel up 26 ms after its handshake began, an answer in 30 to 115 ms) and from a
   neighbour's WiFi (up after 52 ms, an answer in 150 to 430 ms, two of seven near 1.2 s). When that WiFi
   was lost and the R1 joined the Hermes site's again, the tunnel was up 1.1 s after the loss. Not checked:
   a carrier's network, the R1's own LTE, sleep and wake.
3. The part that owns a tunnel: its config, TUN device, route and network hold, up while awake and down
   before sleep, its log lines; every decision in `funcore`. A request waits for the tunnel's session: the
   spike's first fetch of each stay took 1.0 to 1.2 s, because `Peer` drops a packet sent before a session
   stands and the kernel sends its SYN again only a second later.
   Done 2026-11-28 (`domain::tunnel`, `tunnel/`, the verbs `hermes ADDRESS:PORT` and `tunnel hermes`). On
   the R1 the tunnel came up 8 ms after its interface stood, made its session anew every 180 s in 6 to
   8 ms with nothing sent, went off 29 to 44 ms after the screen went off for sleep, and was up again 718 ms
   after a wake on the Hermes site's WiFi.
4. Plain HTTP only through a tunnel; console verbs for the Hermes tunnel config, the Hermes address and key.
   Done 2026-11-28 (`domain::hermes`, `hermes/`, `net::dial::connect_through`, the verbs `hermes key` and
   `hermes check`). A plain connection is bound to the tunnel's interface before it connects, so it
   leaves no other way. The UniFi firewall lets the R1's tunnel address reach the Mac's port 8642 alone:
   from the R1, port 5000 on the Mac, which answers on the LAN, stayed silent through the tunnel.

Check: a console verb fetches Hermes `GET /health` through the tunnel from outside the Hermes site, again
on the Hermes site's WiFi, and again after a sleep and wake. Record how long from wake to first byte.
Until the R1 has a SIM, outside is a phone's hotspot on its carrier's network, WiFi to the R1; the same
check over the R1's own LTE with WiFi off, and the IPv6-only APN's, wait for the SIM.
Results 2026-11-28, `hermes check` (`/health`, then a sessions call with the key):
- The Hermes site's WiFi: the service answered in 15 to 29 ms.
- A neighbour's WiFi, outside the Hermes site but no carrier's network, heard at -74 dBm: the service in
  96 to 160 ms and the key accepted in 117 to 182 ms, with single requests up to 8 s on that link.
- After a sleep of 22 s and a wake on that WiFi: the network back after 4.5 s, the tunnel up after 5.0 s,
  and the first check that passed answered 6.5 s after the wake, the console asking once a second.
- A phone's hotspot on its carrier's network, the R1's router the phone's: the tunnel up 1.1 s after the
  network was asked for, the service in 148 to 496 ms (219 the median) and the key accepted in 160 to
  1313 ms (292 the median) over more than 100 checks, none failed while the tunnel stood.
- After a sleep of 16 s and a wake on the hotspot: the network back after 0.56 s, the tunnel up after
  1.39 s, and the first byte of the first check that passed 2.2 s after the wake, the console asking every
  half second.

Phase 1 passed its check on 2026-11-28, but for LTE and the IPv6-only APN, which wait for the SIM.

**2. Hermes conversation**
The conversation speaks to Hermes while a Hermes address and key are kept; transcription and the spoken
reply stay as they are. Upstream's OpenAI turn is not deleted: it is what the conversation uses without
them, until phase 13. The R1 speaks to the Hermes profile `post-assistant` (owner, 2026-11-28): one gateway
serves every profile, each under `/p/PROFILE` with a key of its own, and the R1 makes a session of its own
there on its first turn and keeps its id. Check:
`r1 sh chat hello` and a held-button turn both show and speak Hermes's reply.
Passed on the R1 2026-11-28 over the Hermes site's WiFi. `r1 sh chat hello`: the turn went to Hermes, the
R1 made its session `Rabbit R1` on `post-assistant`, and the reply was kept in the day's file and spoken in
two passages, the reader's session standing 1.8 s after the turn began. A held-button turn: the recording
written down in 2.5 s, the first passage spoken 37 s later, the reading over after 61 s. Hermes's own time
to its first words was not logged then; phase 3 adds it to the turn's log line
(`hermes::Stream::to_log_line`).

**3. Sessions**
List, new, switch, current session kept across restarts and shown in the bar. Check: a session started on
the R1 appears in Hermes, and switching changes what Hermes remembers.
A click on a session loads it: its latest 200 messages show in the conversation itself, in their days and at their times, and what the owner says there is added to it (owner, 2026-11-29). A session another surface made (the desktop app, the command line) refuses a turn with `permission_denied`: the R1 forks it, `POST /p/PROFILE/api/sessions/{id}/fork`, keeps the fork as the current session and sends the same message into it, so the owner's words are kept and not said twice (owner, 2026-11-29). A second refusal, or a refusal after a reply began, ends the turn as `NOT YOURS`.
Passed on the R1 2026-11-28 over the Hermes site's WiFi, with three spoken turns. NEW, then a turn: the
session `Rabbit R1, 28 Nov 20:46` appeared in `post-assistant`. A switch to the older `Rabbit R1`, a turn,
and a switch back, a turn: Hermes's own message lists show each turn in the session picked, and none in the
other. Hermes's memory outside a session (its tools) answers in every session alike, so what a session
remembers is its own messages alone. The turns' log lines: the first words after 15.9 s with no tool,
after 4.3 s with two (the end at 20.5 s), after 15.6 s with three; Hermes sends a reply's words late, so
most of a turn's wait is the agent's. Not checked on the R1: a turn in a session another surface started,
which Hermes refuses with `permission_denied` and the R1 forks (owner, 2026-11-29; "Test first" item 1 is
answered).

**4. Photos**
A photo taken for the robot goes with the next message. A camera icon in the conversation's bar opens the
photo viewfinder over the conversation, so a photo can be taken from the chat as well as from the camera
(owner, 2026-11-28). In the viewfinder the chat opened, the button takes the photo for the robot, as a
touch on the robot does, not one for the pixel cam (owner, 2026-11-29). Check: Hermes describes a photo
taken either way, and a click in the chat's viewfinder takes one.
In the conversation a photo shows as a paper-clip icon, the one waiting for the next message and every one
sent, and a touch on it opens the photo; a photo sent is kept on the data partition beside the day's
conversation, so it opens later too (owner, 2026-11-28). A cross beside the waiting paper clip lets go of the
photo before it is sent (owner, 2026-11-29). Check: a tap on a sent photo's paper clip opens it after a
restart, and a tap on the cross removes a waiting photo, the next message going without it.
A double click of the button turns the screen off, as a long task darkens it: backlight and panel off,
everything else running, and the next press turns it on; standby's own timeout then sleeps the device as
before. A click waits 0.3 s for a second before it acts, to be made shorter once tried (owner,
2026-11-28). Check: a double click darkens the screen on any screen, on battery and on a cable, and a
single click still acts after the wait.
Passed on the R1 2026-11-28 and 2026-11-29, checked by the owner. A photo taken with a touch on the robot
in the camera's viewfinder went to Hermes, its first words after 21.9 s with two tools. On the fixed build,
a photo taken with the button in the chat's viewfinder came back to the conversation as a paper clip and
went with the next spoken message, the first words after 20.8 s with one tool; Hermes described it. The
cross let go of a waiting photo, the next message going without it. A sent photo's paper clip opened after
the R1 restarted. A double click darkened the screen on battery and on a cable, and a single click acted
after its wait.

**5. Notes to Speakr**
The owner sets up the Speakr site's router as in phase 1, step 1, for Speakr's port. The Speakr tunnel
is a second config for the same part, up for an upload and down after it. Check: a note recorded on LTE
(a phone's hotspot until the R1 has a SIM) appears in Speakr and reaches `COMPLETED`; one recorded offline uploads later; the tunnel is down between
uploads.
Speakr takes over the notes (owner, 2026-11-29). `SPEAKR`, with the `interpreter_mode` icon, stands in
the tree after `SESSIONS` and opens what was the notes' list: `RECORD`, then a line per recording, newest
first, named by when it was recorded, its subtitle `PENDING`, `UPLOADING`, `TRANSCRIBING`, `TRANSCRIBED` or
`FAILED`. A note uploads once it is recorded; once Speakr has it, the R1 deletes its sound and keeps its
line, with Speakr's id and status. While the list shows, the R1 asks Speakr how each line not yet
`TRANSCRIBED` or `FAILED` stands. A `FAILED` one failed on Speakr's side: the owner sees to it in Speakr's
own app, and the R1 does not retry it. Without Speakr's address and token a note waits as `PENDING`: the R1
writes no note's transcript or summary of its own any more. The notes app goes, and with it the `MIC` menu;
`TRANSLATOR` stands in the tree further down, before `SETTINGS`. A note records at 24 kbit/s, keeping
only speech's band up to 8 kHz: about 11 MB an hour, 22 MB for two hours, where 64 kbit/s took 58 MB (owner,
2026-11-29). Once Speakr has transcribed a note, the R1 fetches Speakr's summary into it, which the note's
page opens; a touch on the robot over it reads it aloud, as over a translation's summary (owner,
2026-11-29). A click on a note that keeps a summary opens the summary at once, a `delete` icon at its foot
(a first touch arms it, a second deletes the note), so the note's page is passed by (owner, 2026-11-29).
Check: a note's line goes from `PENDING` or `UPLOADING` to `TRANSCRIBING` to `TRANSCRIBED`, its
sound is gone from the R1 once uploaded, and its line stays after a restart; Speakr transcribes a note at
the new rate as well as before; a transcribed note's page opens its summary, which a touch on the robot
reads aloud.
Passed on the R1 2026-11-29 over the Hermes site's WiFi, the owner's checks and the agent's. The Speakr
site's router has a WireGuard client for the R1 (tunnel address `172.16.2.2`, Speakr at `10.10.2.123:8899`)
and the token has `upload` and `read`. `speakr check`: the tunnel up in 98 ms, the token accepted. A note
of 8 s uploaded 830 ms after it ended, the tunnel down right after; Speakr said `SUMMARIZING`, then
`COMPLETED` about 1.5 min after the upload. Under Speakr's takeover the owner saw a note's line go through
its states and its sound deleted once Speakr had it (the agent found only its `_speakr.txt` left in its
folder), the line staying until deleted. `speakr summary` fetched a transcribed note's summary through the
tunnel, which went down 5.1 s after the answer (the linger). Not checked: a note over the hotspot (the
owner's choice: live use will tell), a note recorded offline uploading later, how Speakr transcribes a note
at 24 kbit/s, and by hand a summary opening at once, read aloud, and deleted from its icon.

**6.** Moved: Strip is the last phase (owner, 2026-11-28), now phase 13, with only Location after it (owner, 2026-11-29).

**7. App recipe**
A worked example app (smallest possible: one screen, one part, one kept file) and an `AGENTS.md` section
that lists every place a new app touches, taken from `docs/architecture.md`. The example is not on the
device (owner, 2026-11-29): it is built once in the working tree to prove it, its code goes step by step
into a docs page, and it is taken out again, so the firmware does not change. `docs/architecture.md` names
each concept's home but holds no step-by-step recipes; this phase writes them. Check, with no device: the
worked example, applied as its page says to a clean checkout, builds and passes the gates.
Passed 2026-11-29, with no device: a worker given only `docs/app/example-app.md` and `AGENTS.md` applied
the page to a tree as committed; its eight tests and every gate passed, and the shot rendered the counter in
all six themes. It found four places the page fell short (a test it named wrongly, an assertion to add
rather than extend, the counter's tests not spelled out, the shot's row not listed); the page now has each.
The tree was put back as committed: the firmware does not change.

**8. Other speech service (optional, deferred by the owner, 2026-11-29)**
No speech runs on the Mac. If the owner wants one, behind a setting, send transcription and the spoken
reply to another hosted speech service instead of OpenAI, direct from the R1 like OpenAI's. Measure
release-to-first-word and release-to-first-sound against OpenAI on the same phrases, on LTE. Keep
whichever the owner prefers; the other stays selectable.

**9. SMS (owner, 2026-11-29; deferred by the owner until a SIM comes, 2026-11-29)**
Texts through the R1's SIM. An `SMS` app lists the texts that came, newest first, reads one aloud on a
touch on the robot, and sends a reply said by voice. Hermes is told of the texts that come and sends a
text when asked in the conversation. Do it in this order, and stop at the first step that fails:
1. Spike, no firmware design yet: from a throwaway build, with a SIM, read and send a text through the
   modem's AT port (`docs/hardware/modem.md`: `AT+CMGF`, `AT+CMGL`, `AT+CMGS`, `AT+CNMI`), and see how a
   text that comes is told (an unsolicited `+CMTI`, or a poll) and whether it wakes the R1 from sleep.
2. Find out how Hermes's API lets a client give it a tool the client runs (a text sent by the R1), or
   else how Hermes asks the R1 to send one; and how texts that came reach Hermes (in the next message's
   head, as the place does, or a message of their own).
3. The part that owns texts, every decision in `funcore`; the app; then Hermes.
Check: a text that comes shows in the app and is read aloud; a reply by voice reaches the phone that sent
it; asked in the conversation, Hermes tells what came and sends a text that arrives.

**10. To Do (owner, 2026-11-29)**
A `TO DO` app with Hermes: the owner says a to-do on the R1 and Hermes adds it to Apple Reminders, the
source of truth; the R1 lists the open ones and ticks one done. Hermes answers nothing back but a question
when it cannot tell what to add. The list is the Reminders `Work` list, which the `post-assistant` profile
already lets Hermes write to without asking (its approved exception 3). Hermes's side is set up by the
owner's other agent; the R1 changes nothing in Hermes. Do it in this order, and stop at the first step that
fails:
1. Hermes's side, by the owner's other agent: `remindctl` allowed to use Reminders; a `post-assistant`
   instruction that a message tagged `[R1 To Do]` is a to-do for the `Work` list, added with `remindctl`
   without confirmation, answered exactly `ADDED: TITLE`, or with one question where it cannot tell; and
   an `r1-todo` plugin whose routes on the API server, behind the profile's key, list the `Work` list's open
   items as JSON and complete one by its id, with no model in between. The agent reports the routes' exact
   paths and the JSON's fields.
   Done 2026-11-29 by the owner's other agent, live behind the `post-assistant` key: `GET
   /p/post-assistant/v1/r1-todo` answers `{"items": [{"id", "title", "due", "created"}, ...]}`, the `Work`
   list's open items sorted by due (none last) then created, `due` and `created` ISO 8601 in UTC or `null`;
   `POST /p/post-assistant/v1/r1-todo/complete` with `{"id": "..."}` answers `{"completed": "<id>"}`, and
   `404` for an id that is unknown or outside `Work`.
2. From the R1's console, through the Hermes tunnel: the list read, an item completed, a `[R1 To Do]` turn
   answered `ADDED`. Built as `todo`, `todo add WORDS` and `todo done ID`; not yet run on the R1.
3. The part and the app: adding is a Hermes turn in a session of its own (not the conversation's), the
   list and the ticking are the plugin's routes; every decision in `funcore`.
Check: a to-do said on the R1 appears in Reminders on the owner's phone, one added on the phone shows on
the R1, one ticked on the R1 is done on the phone, and an unclear one is answered with a question.

**11. Agenda (owner, 2026-11-29)**
Each morning a job in Hermes writes the day's agenda; the R1 fetches the newest and shows it on a swipe to
the left from the main screen, not as an app. The job is set up in Hermes by the owner's other agent; the
R1 changes nothing in Hermes. Do it in this order, and stop at the first step that fails:
1. Find out where a Hermes scheduled job's output can be read through the API server the R1 already uses
   (the `post-assistant` profile's sessions hold its cron runs), and agree with the owner the job's prompt,
   its time and how the R1 tells its newest agenda.
2. The fetch, through the Hermes tunnel, at waking and when the swipe opens it, kept on the data partition
   so the last one shows offline.
3. The swipe from the main screen in every theme, and the page, as the reader draws Markdown.
Check: the morning's agenda shows on a swipe left, also offline once fetched, and a newer one replaces it.

**12. Stopwatch (owner, 2026-11-29)**
A stopwatch on the R1, beside the bell's timers: start, stop, lap and reset, its time kept running while
the screen is dark or the R1 sleeps. A `STOPWATCH` line at the top of the bell's list opens its screen
(owner, 2026-11-29): large digits, the laps under them. A click starts and stops it; holding the button
while it runs marks a lap, while it is stopped resets it; the wheel scrolls the laps (owner, 2026-11-29).
A start, a stop and a lap take the moment the button is let go or held, not the moment the click acts
after its wait for a second press, and the stopwatch is kept by the wall clock in a file, so a sleep or
a restart loses none of its time. Check: a stopwatch started, left through a sleep, reads
the right time against a phone's.

**13. Strip**
Once phases 1 to 12 have passed their checks (phases 8 and 9 are deferred); nothing is hidden or deleted
before. Only Location comes after it (owner, 2026-11-29). First hide: take the removed features out of `TREE` (`ui/screen/tree.rs`), the way the
`extras` feature hides the Pokédex, and stop starting their parts. Then delete module by module, gates
green after each: the apps on the Remove list, upstream's OpenAI turn with its instructions, memory and
tools, and the OpenAI scribe (the translator was its last user); `net::wireguard` and the router stay.
Check: the loop passes after each deletion, and what is kept (the Hermes conversation, sessions, photos,
notes to Speakr, To Do, the bell, the stopwatch, Signal and its calls, the cameras and rolls with the pixel cam, lending the SIM, SMS, the
agenda, settings, WiFi, mobile data, the themes) still works on the R1.

**14. Location (owner, 2026-11-28; after Strip, owner, 2026-11-29)**
The R1's position goes to Hermes, so that Hermes can give directions or send a map. Do it in this order,
and stop at the first step that fails:
1. Spike, no firmware design yet: in a throwaway build, turn Rabbit's GPS options back on
   (`CONFIG_MTK_COMBO_GPS`, `CONFIG_MTK_GPS_SUPPORT`, which `kernel/config.changes` turns off), start the
   chip's GPS function through WMT, and see what it sends. Find out whether a position needs MediaTek's
   closed position engine (`mnld` in Rabbit's vendor partition, an Android program r1metal cannot run: it
   has no libc), or whether the chip's output can be read into a fix by funcore. This proves or kills it.
2. The part that owns the GPS: powered only while a fix is wanted, as the radio is only while the network
   is held; every decision (when to look, how long, when a fix is good enough) in `funcore`.
3. A message's head carries the city from the place service today (`[Friday 16 October 2026, 14:02,
   Vienna, spoken]`). With a fix, and a setting the owner turns on, it carries the position too. It goes
   to Hermes alone, never to OpenAI, and is never logged, as the place service's location is not.
4. A map from Hermes shows on the R1: find out first how Hermes's API returns an image in a reply (inline,
   or a link the R1 fetches through the tunnel); JPEG and PNG decoding exist.

The GPS is written to be offered back to r1metal (owner, 2026-11-28):
- Steps 1 and 2 are built in the fork, in commits of their own with nothing of Hermes in them.
- Once phase 14 has passed its check, a fresh clone of upstream at its latest release takes those commits,
  ported to upstream's tree as it stands (the features this fork strips are still there), with upstream's
  gates green and a device check on upstream's firmware, and goes to upstream as a pull request. Upstream
  has had none so far and lands each release as one commit; the owner approves the pull request before it
  is opened.
- Upstream writes what it needs itself and runs nothing closed. A GPS that needs `mnld` stays in the fork,
  or is not done; only one whose fix funcore makes is offered.
- It follows upstream's own homes and voice: the kernel options as a group of `kernel/config.changes` with
  their reason, patches in `kernel/module-patches/` in its series, a docs page under `docs/hardware/` and
  the part in `docs/firmware/`, credits for every source. Its first user upstream is the place service and
  the clock's time zone, which a fix serves without the network.
- Steps 3 and 4 are the fork's own.

Check: a fix outdoors on LTE, with the time to first fix recorded; Hermes answers "how do I get to X" from
the R1's position; a map Hermes sends shows on the screen.
Fallback if the spike fails: the modem's cell ID against an offline cell database (OpenCelliD), or the
place service's city, as today.

## Test first: things that could change the plan

1. **Session ownership.** Answered 2026-11-29: Hermes refuses a turn in a session another surface owns
   (the desktop app, the command line) not with a 409 at bind but with `permission_denied` in the turn's
   stream, before any reply. The owner's decision is that the R1 forks the session (`POST
   /p/PROFILE/api/sessions/{id}/fork`), keeps the fork as the current session and sends the same message
   into it, so the list keeps every session and no second API is spoken.
2. **Build and flash time.** Release builds use full LTO in one codegen unit. If a loop is too slow, add a
   faster dev profile for iteration and keep release for what stays on the device. Measured on the Mac
   (24 cores, VM with all of them and 32 GiB), 2026-11-28: first setup and build 9 min 23 s from a fresh
   clone; `r1 build` with nothing changed 12 s, after a change to impshell 75 s, after a change to funcore
   127 s; `scripts/gates.sh` 5 min 12 s. On the R1, `scripts/loop.sh --no-gates` after
   changes to funcore and impshell: build 124 s, flash 13 s (vbmeta, dtbo and boot to the other slot),
   20 s from the flash's end until the new firmware answers `ping`, the safe open 0.3 s after the console's
   `passphrase`, the smoke run, screenshot and logs 3 s: 160 s in all, about 7 min with the gates.
3. **Two tunnels to UniFi routers.** Phase 1's spike answered the Hermes site's part on the device
   (2026-11-28); the Speakr site's, a carrier's network and an IPv6-only APN are still open.
   - Each router must be reachable from outside. A router behind its ISP's carrier NAT is not: its WAN
     address in UniFi is in `100.64.0.0/10`, or differs from what an IP-lookup site shows. A WAN address
     that changes needs UniFi's dynamic DNS, which upstream's WireGuard follows by looking the name up again.
   - The two sites' LANs, and the two tunnels' own subnets, must not overlap (UniFi often defaults to
     `192.168.1.0/24`); if they do, one site is renumbered.
   - UniFi's exported config holds an IPv4 and an IPv6 `Address`, an IPv4 and an IPv6 `DNS`,
     `AllowedIPs = 0.0.0.0/0,::/0`, no `MTU`, and an `Endpoint` by name. `Config::parse` takes it unchanged,
     so the tunnel's part needs no second parser; what it must not take over from the router is the use of
     `AllowedIPs` and `DNS`, since it routes one address and asks no resolver through the tunnel.
   - On the Hermes site's own WiFi, the R1 reaches its router's WAN address from inside the LAN: the spike's
     tunnel came up there and carried the fetch, so no rule to go direct is needed on that site.
   - IPv6-only APNs: upstream reaches IPv4 through the network's NAT64 itself, and its router's tunnel
     already crosses it. Check that the device's own tunnels do too.
   - The new TUN devices must not take `tun0`, which the router uses.
   - Connect time after each wake: one handshake, expected well under a second on LTE.
   - `crates/impshell/tests/boundaries.rs`: the new part must pass the layer rules, with every decision
     about a tunnel (when to bring it up, take it down, retry) in `funcore`.
   - Kernel routing through a TUN device works: a host route over the tunnel's interface beside the
     network's default route, with policy routing off. No TCP/IP stack in userspace is needed.
     Fallback if a router cannot be reached from outside: NetBird as this plan first had it, or a gateway.
4. **Reply latency.** A Hermes turn with tools can run long. Upstream fails a turn after 120 s without
   data; Hermes sends keepalive comments every 10 s, which should count as data.
5. **Upstream churn.** One developer. The source repo has no tags: each release lands as one commit whose
   `Cargo.toml` names the version (`2fea7d6` is 0.2.0), and the release tags (`v0.2.0`) are in the
   images repo. Rebase on such a release commit, matched to its tag in the images repo.
