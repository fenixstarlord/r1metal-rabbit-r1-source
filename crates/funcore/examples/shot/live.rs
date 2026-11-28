//! The interface run live on the host, as the device's main loop runs it with its parts faked, shown and steered from a browser on loopback.
use super::{Canvas, Cue, FRAME_NS, HEIGHT, USAGE, WIDTH, chosen_theme, cue, full_ui, serve_all};
use r1_funcore::hw::power::battery::Supply;
use r1_funcore::ui::Action;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PAGE: &str = include_str!("live.html");
const HOST: &str = "127.0.0.1";
pub(super) const PORT: u16 = 8480;
// A page's ask for a frame is answered with the one it has after this long, so that it learns the simulator still runs.
const FRAME_WAIT: Duration = Duration::from_secs(2);
const BODY_MOST: usize = 4096;
const BATTERY_LEVEL: u8 = 80;

#[derive(Default)]
struct Shared {
    cues: Vec<Cue>,
    number: u64,
    rgba: Vec<u8>,
}

#[derive(Default)]
struct Link {
    shared: Mutex<Shared>,
    fresh: Condvar,
}

pub(super) fn live(port: u16) {
    let listener = TcpListener::bind((HOST, port)).unwrap_or_else(|e| panic!("{HOST}:{port}: {e}\n{USAGE}"));
    println!("shot live: open http://{HOST}:{port}/ (Ctrl-C stops it)");
    let link = Arc::new(Link::default());
    let server = Arc::clone(&link);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let link = Arc::clone(&server);
            std::thread::spawn(move || answer(stream, &link));
        }
    });
    run(&link);
}

fn wall_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

fn run(link: &Link) {
    let mut ui = full_ui(chosen_theme());
    ui.set_battery(Some(BATTERY_LEVEL), Supply::Charging, 0);
    let start = Instant::now();
    let mut frame = Canvas::new(WIDTH, HEIGHT);
    let mut shown: Vec<u32> = Vec::new();
    let mut next = Duration::ZERO;
    loop {
        let now = start.elapsed().as_nanos() as u64;
        let cues = std::mem::take(&mut link.shared.lock().unwrap().cues);
        for step in cues {
            match step {
                // As the main loop wakes the device on the press that asks for it.
                Cue::Input(event) => {
                    if ui.handle(event, now) == Some(Action::Wake) {
                        ui.note_wake(now, false);
                    }
                }
                other => other.apply(&mut ui, now),
            }
        }
        ui.set_time(wall_seconds());
        serve_all(&mut ui, now);
        ui.fade(now);
        ui.tick(now);
        if ui.is_awake() {
            ui.render_over(&mut frame.surface(), now, None);
        } else {
            frame.pixels.fill(0);
        }
        if frame.pixels != shown {
            shown.clone_from(&frame.pixels);
            let rgba = shown.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, u8::MAX]).collect();
            let mut shared = link.shared.lock().unwrap();
            shared.number += 1;
            shared.rgba = rgba;
            link.fresh.notify_all();
        }
        next += Duration::from_nanos(FRAME_NS);
        std::thread::sleep(next.saturating_sub(start.elapsed()));
    }
}

fn answer(stream: TcpStream, link: &Link) {
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let target = line.split_whitespace().take(2).collect::<Vec<_>>();
    let reply = match target[..] {
        ["GET", "/"] => reply("200 OK", "text/html; charset=utf-8", &[], PAGE.as_bytes()),
        ["GET", path] if path.starts_with("/frame") => {
            let after = path.split_once("after=").and_then(|(_, number)| number.parse().ok()).unwrap_or(0);
            let shared = link.shared.lock().unwrap();
            let (shared, _) =
                link.fresh.wait_timeout_while(shared, FRAME_WAIT, |shared| shared.number == after).unwrap();
            let number = format!("X-Frame: {}", shared.number);
            reply("200 OK", "application/octet-stream", &[&number], &shared.rgba)
        }
        ["POST", "/cue"] if length <= BODY_MOST => {
            let mut body = vec![0; length];
            match reader.read_exact(&mut body) {
                Ok(()) => take_cues(&String::from_utf8_lossy(&body), link),
                Err(_) => return,
            }
        }
        _ => reply("404 Not Found", "text/plain", &[], b"not found"),
    };
    drop((&stream).write_all(&reply));
}

fn take_cues(body: &str, link: &Link) -> Vec<u8> {
    let Some(cues) = body.split_whitespace().map(cue).collect::<Option<Vec<Cue>>>() else {
        return reply("400 Bad Request", "text/plain", &[], b"unknown event");
    };
    link.shared.lock().unwrap().cues.extend(cues);
    reply("204 No Content", "text/plain", &[], b"")
}

fn reply(status: &str, kind: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    for header in headers {
        head.push_str(header);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    [head.as_bytes(), body].concat()
}
