use super::{Source, watch};
use crate::sys::{self, Epoll};
use crate::usb::Console;
use crate::{clock, log};
use r1_funcore::cell::sim::Pin;
#[cfg(feature = "debug-shell")]
use r1_funcore::domain::console::answer::to_tunnel_answer;
use r1_funcore::domain::console::answer::{
    key_answer, pong_answer, to_hermes_answer, to_record_answer, to_speakr_answer,
};
#[cfg(feature = "debug-shell")]
use r1_funcore::domain::console::command::DeviceTunnel;
use r1_funcore::domain::console::command::{Capabilities, Command, Hermes, Refusal, Speakr, Todo, read_line};
use r1_funcore::domain::console::queue::Queue;
use r1_funcore::domain::console::wire::{Line, Reply, TOO_LONG};
use r1_funcore::domain::hermes::Order as HermesOrder;
use r1_funcore::domain::service;
use r1_funcore::domain::settings::Settings;
use r1_funcore::domain::speakr::Order as SpeakrOrder;
use r1_funcore::domain::tunnel::{Order as TunnelOrder, Standing as TunnelStanding};
use r1_funcore::hw::power::Power;
use r1_funcore::input::Event;
use r1_funcore::input::pose::Pose;
use r1_funcore::net::wireguard::config::Config;
use r1_funcore::storage::safe::Refusal as SafeRefusal;
use r1_funcore::ui::Ui;

#[derive(Default)]
pub(super) struct Requests {
    pub(super) events: Vec<Event>,
    pub(super) pose: Option<Pose>,
    pub(super) redraw: bool,
    pub(super) time: bool,
    pub(super) edition: bool,
    pub(super) chat: Vec<String>,
    pub(super) record: Option<(bool, u64)>,
    pub(super) key: Option<String>,
    pub(super) tunnel: Option<Config>,
    pub(super) tunnel_order: Option<(r1_funcore::domain::tunnel::Name, TunnelOrder)>,
    pub(super) hermes: Option<HermesOrder>,
    pub(super) speakr: Option<SpeakrOrder>,
    pub(super) todo: Option<r1_funcore::domain::todo::Chore>,
    pub(super) pin: Option<Pin>,
    pub(super) attach: Option<bool>,
    pub(super) at: Vec<String>,
}

#[derive(Default)]
pub(super) struct Dispatch {
    #[cfg(feature = "debug-shell")]
    shell: Option<super::shell::Shell>,
    queue: Queue,
}

impl Dispatch {
    #[cfg(feature = "debug-shell")]
    pub(super) fn with_shell(shell: Option<super::shell::Shell>) -> Dispatch {
        Dispatch { shell, ..Dispatch::default() }
    }

    fn note_hang_up(&mut self) {
        self.queue.note_hang_up();
        #[cfg(feature = "debug-shell")]
        self.shell.iter().for_each(super::shell::Shell::lock);
    }
}

pub(super) struct Host {
    pub(super) console: Option<Console>,
    pub(super) requests: Requests,
    pub(super) dispatch: Dispatch,
    pub(super) is_recordable: bool,
}

fn execute(
    line: &str,
    reply: &mut Reply,
    ui: &mut Ui,
    (requests, dispatch): (&mut Requests, &mut Dispatch),
    (is_recordable, is_cell_usable): (bool, bool),
) {
    let capabilities = Capabilities {
        can_turn: ui.does_turn_show(),
        can_record: is_recordable,
        can_link: ui.can_link(is_cell_usable),
        can_cell: is_cell_usable,
    };
    let command = match read_line(line, capabilities) {
        Ok(command) => command,
        Err(reason) => {
            reply.err(reason);
            return;
        }
    };
    let (needs_thread, power) = (command.needs_thread(), command.to_power());
    // A tunnel's config is read where the shell's gate is, and kept by its tunnel's thread.
    #[cfg(feature = "debug-shell")]
    if let Command::Tunnel(_) | Command::DeviceTunnel(DeviceTunnel::Keep(..)) = &command {
        match dispatch.shell.as_ref().map(|shell| shell.read_tunnel(&command)) {
            Some(Ok(config)) => {
                if let Command::DeviceTunnel(DeviceTunnel::Keep(name, _)) = &command {
                    requests.tunnel_order = Some((*name, TunnelOrder::Keep(config)));
                } else {
                    requests.tunnel = Some(config);
                }
                dispatch.queue.end_command(needs_thread, power, reply);
            }
            Some(Err(reason)) => drop(reply.err(reason)),
            None => drop(reply.err(Refusal::NoShellThread.message())),
        }
        return;
    }
    #[cfg(feature = "debug-shell")]
    if let Command::DeviceTunnel(DeviceTunnel::Forget(name)) = &command {
        let checked = match dispatch.shell.as_ref() {
            Some(shell) => shell.check(&command),
            None => Err(Refusal::NoShellThread.message()),
        };
        if let Err(reason) = checked {
            let _ = reply.err(reason);
            return;
        }
        requests.tunnel_order = Some((*name, TunnelOrder::Forget));
        dispatch.queue.end_command(needs_thread, power, reply);
        return;
    }
    match command {
        Command::Ping(word) => reply.data(pong_answer(word.as_deref())),
        Command::Anim(is_on) => {
            ui.set_pacing(is_on);
            ui.pacing().to_answer().iter().for_each(|line| reply.data(line));
        }
        Command::Reboot | Command::Bootloader | Command::PowerOff => {}
        Command::Input(event) => requests.events.push(event),
        Command::Pose(pose) => requests.pose = Some(pose),
        Command::Clock { utc, offset } => {
            if let Err(e) = clock::set(utc) {
                reply.err(&e.to_string());
                return;
            }
            requests.redraw |= ui.set_offset(offset);
        }
        Command::Time => requests.time = true,
        Command::Radio(is_on) => ui.set_console_radio(is_on),
        Command::Link(link) => ui.set_console_link(link),
        Command::Camera(is_on) => requests.redraw |= ui.set_console_camera(is_on),
        Command::News => requests.edition = true,
        Command::Chat(text) => requests.chat.push(text),
        Command::Record(is_on) => {
            let at_ns = sys::monotonic_ns();
            to_record_answer(is_on, at_ns).iter().for_each(|line| reply.data(line));
            requests.record = Some((is_on, at_ns));
        }
        Command::Key(None) => reply.data(key_answer(ui.is_keyed())),
        Command::Log(logging) => requests.redraw |= ui.set_settings(Settings { logging, ..ui.settings() }),
        Command::Hermes(hermes) => match hermes {
            Hermes::Show => reply.data(&to_hermes_answer(
                ui.settings().hermes_profile,
                ui.settings().hermes_service,
                ui.has_hermes_key(),
            )),
            Hermes::Off => {
                requests.redraw |= ui.set_settings(Settings { hermes_service: None, ..ui.settings() });
            }
            Hermes::At(address) => {
                requests.redraw |= ui.set_settings(Settings { hermes_service: Some(address), ..ui.settings() });
            }
            Hermes::Profile(profile) => {
                requests.redraw |= ui.set_settings(Settings { hermes_profile: profile, ..ui.settings() });
            }
            Hermes::Key(key) => requests.hermes = Some(HermesOrder::Keep(key)),
            Hermes::ForgetKey => requests.hermes = Some(HermesOrder::Forget),
            Hermes::Check => {
                let settings = ui.settings();
                match settings.hermes_service {
                    None => {
                        reply.err(service::NO_ADDRESS);
                        return;
                    }
                    Some(address) => {
                        let carries = ui
                            .tunnel_standing(r1_funcore::domain::tunnel::Name::Hermes)
                            .is_some_and(TunnelStanding::carries);
                        let profile = settings.hermes_profile;
                        requests.hermes = Some(HermesOrder::Check { address, profile, carries });
                    }
                }
            }
        },
        Command::Todo(todo) => {
            let settings = ui.settings();
            let Some(address) = settings.hermes_service else {
                reply.err(service::NO_ADDRESS);
                return;
            };
            let standing = r1_funcore::domain::todo::Standing {
                address: Some(address),
                profile: settings.hermes_profile,
                offset: settings.offset,
            };
            requests.todo = Some(match todo {
                Todo::Show => r1_funcore::domain::todo::Chore::ConsoleRefresh(standing),
                Todo::Add(words) => r1_funcore::domain::todo::Chore::ConsoleAdd { words, standing },
                Todo::Done(id) => r1_funcore::domain::todo::Chore::ConsoleComplete { id, standing },
            });
        }
        Command::Speakr(speakr) => match speakr {
            Speakr::Show => {
                reply.data(&to_speakr_answer(ui.settings().speakr_service, ui.has_speakr_token()));
            }
            Speakr::Off => {
                requests.redraw |= ui.set_settings(Settings { speakr_service: None, ..ui.settings() });
            }
            Speakr::At(address) => {
                requests.redraw |= ui.set_settings(Settings { speakr_service: Some(address), ..ui.settings() });
            }
            Speakr::Key(token) => requests.speakr = Some(SpeakrOrder::Keep(token)),
            Speakr::ForgetKey => requests.speakr = Some(SpeakrOrder::Forget),
            Speakr::Check => {
                let settings = ui.settings();
                match settings.speakr_service {
                    None => {
                        reply.err(service::NO_ADDRESS);
                        return;
                    }
                    Some(address) => {
                        let carries = ui
                            .tunnel_standing(r1_funcore::domain::tunnel::Name::Speakr)
                            .is_some_and(TunnelStanding::carries);
                        requests.speakr = Some(SpeakrOrder::Check { address, carries });
                    }
                }
            }
            Speakr::Status(stem) => match ui.settings().speakr_service {
                None => {
                    reply.err(service::NO_ADDRESS);
                    return;
                }
                Some(address) => requests.speakr = Some(SpeakrOrder::Status { address, stem, is_console: true }),
            },
            Speakr::Summary(stem) => match ui.settings().speakr_service {
                None => {
                    reply.err(service::NO_ADDRESS);
                    return;
                }
                Some(address) => requests.speakr = Some(SpeakrOrder::Summary { address, stem, is_console: true }),
            },
        },
        #[cfg(feature = "debug-shell")]
        Command::DeviceTunnel(DeviceTunnel::Show(name)) => {
            reply.data(&to_tunnel_answer(name, ui.tunnel_standing(name), ui.has_tunnel_config(name)));
        }
        // Read and checked before the match, where the shell's gate is.
        #[cfg(feature = "debug-shell")]
        Command::DeviceTunnel(DeviceTunnel::Forget(_) | DeviceTunnel::Keep(..)) => {}
        Command::Key(Some(key)) => requests.key = Some(key),
        Command::Pin(pin) => requests.pin = Some(pin),
        Command::Attach(is_on) => requests.attach = Some(is_on),
        Command::At(text) => requests.at.push(text),
        #[cfg(feature = "debug-shell")]
        Command::Passphrase(passphrase) => match ui.take_passphrase(passphrase) {
            Ok(()) => requests.redraw = true,
            Err(refusal) => {
                reply.err(refusal.to_answer_line());
                return;
            }
        },
        #[cfg(feature = "debug-shell")]
        shell_verb => {
            // The thread that draws runs none of the shell's verbs itself.
            let Some(shell) = &dispatch.shell else {
                reply.err(Refusal::NoShellThread.message());
                return;
            };
            shell.hand(shell_verb);
        }
        #[cfg(not(feature = "debug-shell"))]
        _ => {
            reply.err(Refusal::NoShell.message());
            return;
        }
    }
    dispatch.queue.end_command(needs_thread, power, reply);
}

fn run_lines(
    console: &mut Console,
    ui: &mut Ui,
    (requests, dispatch): (&mut Requests, &mut Dispatch),
    abilities: (bool, bool),
) -> Option<Power> {
    let mut reply = Reply::default();
    while let Some(line) = dispatch.queue.next_line() {
        match line {
            Line::Command(line) => execute(&line, &mut reply, ui, (requests, dispatch), abilities),
            Line::TooLong => drop(reply.err(TOO_LONG)),
        }
    }
    console.answer(&reply);
    dispatch.queue.take_power()
}

pub(super) fn open_console(epoll: &mut Epoll) -> Option<Console> {
    watch(epoll, Source::Console, "usb console", Console::open(), Console::fd)
}

impl Host {
    pub(super) fn serve(&mut self, epoll: &mut Epoll, ui: &mut Ui, is_cell_usable: bool) -> Option<Power> {
        let Host { console, requests, dispatch, is_recordable } = self;
        let port = console.as_mut()?;
        match port.read_lines() {
            Ok(lines) => {
                dispatch.queue.add(lines);
                run_lines(port, ui, (requests, dispatch), (*is_recordable, is_cell_usable))
            }
            Err(_) => {
                if let Err(e) = epoll.remove(port.fd()) {
                    log!("usb console: ending its watch: {e}");
                }
                *console = None;
                *console = open_console(epoll);
                dispatch.note_hang_up();
                None
            }
        }
    }

    // Answers the host what keeping a key or a tunnel's config it handed over came to, and runs the lines that waited behind it.
    pub(super) fn answer_keep(
        &mut self,
        result: Result<(), String>,
        ui: &mut Ui,
        is_cell_usable: bool,
    ) -> Option<Power> {
        let Host { console, requests, dispatch, is_recordable } = self;
        let answer = dispatch.queue.take_keep_answer(&result);
        let port = console.as_mut()?;
        answer.iter().for_each(|reply| port.answer(reply));
        run_lines(port, ui, (requests, dispatch), (*is_recordable, is_cell_usable))
    }

    // Answers the host what the To Do's verb came to, a line per item, and runs the lines that waited behind it.
    pub(super) fn answer_lines(
        &mut self,
        outcome: &Result<Vec<String>, String>,
        ui: &mut Ui,
        is_cell_usable: bool,
    ) -> Option<Power> {
        let Host { console, requests, dispatch, is_recordable } = self;
        let answer = dispatch.queue.take_lines_answer(outcome);
        let port = console.as_mut()?;
        answer.iter().for_each(|reply| port.answer(reply));
        run_lines(port, ui, (requests, dispatch), (*is_recordable, is_cell_usable))
    }

    // Answers the host what a check or a status came to, and runs the lines that waited behind it.
    pub(super) fn answer_result(
        &mut self,
        outcome: &Result<String, String>,
        ui: &mut Ui,
        is_cell_usable: bool,
    ) -> Option<Power> {
        let Host { console, requests, dispatch, is_recordable } = self;
        let answer = dispatch.queue.take_check_answer(outcome);
        let port = console.as_mut()?;
        answer.iter().for_each(|reply| port.answer(reply));
        run_lines(port, ui, (requests, dispatch), (*is_recordable, is_cell_usable))
    }

    // Answers the host what the passphrase handed to the safe's window came to, and runs the lines that waited behind it.
    pub(super) fn answer_passphrase(
        &mut self,
        outcome: Result<(), SafeRefusal>,
        ui: &mut Ui,
        is_cell_usable: bool,
    ) -> Option<Power> {
        let Host { console, requests, dispatch, is_recordable } = self;
        let answer = dispatch.queue.take_passphrase_answer(&outcome);
        let port = console.as_mut()?;
        answer.iter().for_each(|reply| port.answer(reply));
        run_lines(port, ui, (requests, dispatch), (*is_recordable, is_cell_usable))
    }

    #[cfg(feature = "debug-shell")]
    pub(super) fn answer_shell(&mut self, ui: &mut Ui, is_cell_usable: bool) -> Option<Power> {
        let Host { console, requests, dispatch, is_recordable } = self;
        let replies = dispatch.shell.as_ref().map(super::shell::Shell::latest).unwrap_or_default();
        if replies.is_empty() {
            return None;
        }
        let needs_answer = dispatch.queue.take_answer();
        let port = console.as_mut()?;
        if needs_answer {
            replies.iter().for_each(|reply| port.answer(reply));
        }
        run_lines(port, ui, (requests, dispatch), (*is_recordable, is_cell_usable))
    }
}
