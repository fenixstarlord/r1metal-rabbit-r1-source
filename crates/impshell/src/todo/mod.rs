//! The To Do app's thread: Hermes's open reminders fetched, added to by a turn and ticked done, and the list kept.

use crate::clock;
use crate::log;
use crate::openai::Account;
use crate::service::Handle;
use crate::storage::Data;
use crate::timekeeper;
use crate::voiced::{ChoreRunner, Part, Shared, Worker};
use crate::wifi::radio::{Hold, NetworkDown, Online};
use r1_funcore::codec::http::READ_BYTES;
use r1_funcore::domain::chat::InputKind;
use r1_funcore::domain::hermes::{self as hermes_domain, Kept, Stream, StreamEvent, TurnResult, TurnStep};
use r1_funcore::domain::todo::{self, Answer, Chore, Completed, Input, Item, Standing};
use r1_funcore::domain::voice::{Phase, Query};
use r1_funcore::openai::chat::answer::Event;
use r1_funcore::openai::fault::Fault;
use r1_funcore::openai::models::TIMEOUT;
use r1_funcore::openai::transcript::Subject;
use std::ffi::CStr;
use std::io::{self, Read};
use std::time::Instant;

/// The To Do's worker, with the partition of its kept list and the Hermes service its turns go to.
pub struct Taker {
    store: Data,
    hermes: Handle,
    online: Online,
}

/// The main loop's handle of the To Do's job.
pub type Todo = Part<Taker>;

impl Todo {
    /// Starts the threads, idle until the list shows or the console asks; the partition keeps the last list.
    pub fn start(store: Data, hermes: Handle, online: Online, account: Account) -> io::Result<Todo> {
        Part::spawn(Taker { store, hermes, online }, false, account)
    }
}

impl Taker {
    fn kept_session(&self, profile: hermes_domain::Profile) -> Option<Kept> {
        let text = self.hermes.text(todo::SESSION_FILE).ok().flatten()?;
        hermes_domain::parse_session(&text, profile)
    }

    fn keep_session(&self, profile: hermes_domain::Profile, session: &Kept) {
        let text = hermes_domain::to_session_text(profile, session);
        if let Err(e) = self.hermes.put(todo::SESSION_FILE, text.as_bytes()) {
            log!("todo: keeping the session: {e}");
        }
    }

    // The list kept as it was last fetched, where it is there.
    fn read_kept(&self) -> Option<Vec<Item>> {
        let text = self.store.text(todo::DIRECTORY, todo::ITEMS_FILE).ok().flatten()?;
        Some(todo::parse_items(&text))
    }

    fn keep(&self, items: &[Item]) {
        if let Err(e) = self.store.put(todo::DIRECTORY, todo::ITEMS_FILE, todo::to_items_text(items).as_bytes()) {
            log!("todo: keeping the list: {e}");
        }
    }

    fn key(&self) -> Result<String, String> {
        self.hermes.secret().map_err(|e| e.to_string())?.ok_or_else(|| {
            r1_funcore::domain::service::no_secret_line(r1_funcore::domain::tunnel::Name::Hermes).to_string()
        })
    }

    // Fetches the list, showing what was kept before it even where it does not come.
    fn refresh(&self, shared: &Shared<Self>, standing: Standing, is_console: bool, down: &NetworkDown) {
        if shared.board.lock().job.items().is_empty()
            && let Some(items) = self.read_kept().filter(|items| !items.is_empty())
        {
            shared.tell(|voice| voice.job.set_items(items));
        }
        shared.tell(|voice| voice.job.set_loading(true));
        let result = self.fetch(standing, down);
        match result {
            Ok(items) => {
                let offset = standing.offset;
                self.keep(&items);
                shared.tell(|voice| {
                    let has_new = voice.job.set_items(items);
                    let has_new = voice.job.set_loading(false) || has_new;
                    voice.job.clear_failure() || has_new
                });
                if is_console {
                    let items = shared.board.lock().job.items().to_vec();
                    let lines = items.iter().map(|item| todo::to_console_line(item, offset)).collect();
                    shared.tell(|voice| voice.job.set_console(Ok(lines)));
                }
            }
            Err(words) => {
                shared.tell(|voice| {
                    let has_new = voice.job.set_failure(words.clone());
                    voice.job.set_loading(false) || has_new
                });
                if is_console {
                    shared.tell(|voice| voice.job.set_console(Err(words)));
                }
            }
        }
    }

    fn fetch(&self, standing: Standing, down: &NetworkDown) -> Result<Vec<Item>, String> {
        let address = standing.address.ok_or_else(|| r1_funcore::domain::service::NO_ADDRESS.to_string())?;
        let key = self.key()?;
        let request = todo::to_list_request(address, standing.profile, &key)
            .ok_or_else(|| r1_funcore::domain::service::NO_ANSWER.to_string())?;
        let mut answer = self.hermes.ask(address, &request, down).map_err(|e| e.to_string())?;
        let status = answer.status();
        let body = answer.read_body().map_err(|e| e.to_string())?;
        todo::read_list(status, &body)
    }

    fn complete(&self, shared: &Shared<Self>, standing: Standing, id: &str, is_console: bool, down: &NetworkDown) {
        let result = self.complete_request(standing, id, down);
        match result {
            Ok(Completed::Done) => {
                shared.tell(|voice| {
                    let items: Vec<Item> = voice.job.items().iter().filter(|item| item.id != id).cloned().collect();
                    voice.job.set_items(items)
                });
                if is_console {
                    shared.tell(|voice| voice.job.set_console(Ok(vec![String::from("ok")])));
                }
                self.refresh(shared, standing, false, down);
            }
            Ok(Completed::Gone) => {
                if is_console {
                    shared.tell(|voice| voice.job.set_console(Err(String::from("NO SUCH ITEM"))));
                }
                self.refresh(shared, standing, false, down);
            }
            Err(words) => {
                shared.tell(|voice| voice.job.set_failure(words.clone()));
                if is_console {
                    shared.tell(|voice| voice.job.set_console(Err(words)));
                }
            }
        }
    }

    fn complete_request(&self, standing: Standing, id: &str, down: &NetworkDown) -> Result<Completed, String> {
        let address = standing.address.ok_or_else(|| r1_funcore::domain::service::NO_ADDRESS.to_string())?;
        let key = self.key()?;
        let request = todo::to_complete_request(address, standing.profile, &key, id)
            .ok_or_else(|| r1_funcore::domain::service::NO_ANSWER.to_string())?;
        let mut answer = self.hermes.ask(address, &request, down).map_err(|e| e.to_string())?;
        let status = answer.status();
        let body = answer.read_body().map_err(|e| e.to_string())?;
        todo::read_complete(status, &body)
    }

    // Sends `words` as the To Do's turn, in its own session, and reads what Hermes answered.
    fn add(
        &self,
        shared: &Shared<Self>,
        standing: Standing,
        words: &str,
        kind: InputKind,
        is_console: bool,
        down: &NetworkDown,
    ) {
        let result = self.turn(standing, words, kind, down);
        match result {
            Ok(Answer::Added { title, .. }) => {
                shared.tell(|voice| voice.job.set_added(title.clone()));
                shared.set_phase(Phase::Idle);
                if is_console {
                    shared.tell(|voice| voice.job.set_console(Ok(vec![todo::to_added_line(&title)])));
                }
                self.refresh(shared, standing, false, down);
            }
            Ok(Answer::Asked(words)) => {
                shared.tell(|voice| voice.job.set_ask(words.clone()));
                shared.set_phase(Phase::Idle);
                if is_console {
                    shared.tell(|voice| voice.job.set_console(Ok(vec![words])));
                }
                self.refresh(shared, standing, false, down);
            }
            Err(words) => {
                shared.tell(|voice| voice.job.set_failure(words.clone()));
                shared.set_phase(Phase::Idle);
                if is_console {
                    shared.tell(|voice| voice.job.set_console(Err(words)));
                }
            }
        }
    }

    fn turn(&self, standing: Standing, words: &str, kind: InputKind, down: &NetworkDown) -> Result<Answer, String> {
        let address = standing.address.ok_or_else(|| r1_funcore::domain::service::NO_ADDRESS.to_string())?;
        let key = self.key()?;
        let session = self.kept_session(standing.profile);
        let place = timekeeper::read_location(&self.store);
        let city = place.as_ref().map(|place| place.city.as_str());
        let mut turn = todo::to_turn(standing, key, session, clock::local(), city, kind, words)
            .ok_or_else(|| r1_funcore::domain::service::NO_ANSWER.to_string())?;
        let mut stream = Stream::default();
        let mut text = String::new();
        let mut connection = None;
        let result = loop {
            if let Some(line) = turn.take_fork_line() {
                log!("{line}");
            }
            match turn.next_step() {
                TurnStep::CreateSession(request) | TurnStep::ForkSession(request) => {
                    match self.hermes.ask(address, &request, down) {
                        Ok(mut answer) => {
                            let status = answer.status();
                            match answer.read_body() {
                                Ok(body) => turn.take_status(status, &body),
                                Err(e) => turn.take_error(e.to_string()),
                            }
                        }
                        Err(e) => turn.take_error(e.to_string()),
                    }
                }
                TurnStep::KeepSession(session) => self.keep_session(standing.profile, &session),
                TurnStep::SendTurn(request) => {
                    let started = Instant::now();
                    match self.hermes.ask(address, &request, down) {
                        Ok(answer) => {
                            let status = answer.status();
                            turn.take_status(status, b"");
                            connection = Some((answer, started));
                        }
                        Err(e) => turn.take_error(e.to_string()),
                    }
                }
                TurnStep::Listen => match connection.take() {
                    Some((mut answer, started)) => {
                        text = take_stream(&mut answer, started, &mut turn, &mut stream);
                    }
                    None => turn.take_error(r1_funcore::domain::service::NO_ANSWER.to_string()),
                },
                TurnStep::Done(result) => break result,
            }
        };
        log!("{}", stream.to_log_line(&result));
        match result {
            TurnResult::Completed => Ok(todo::parse_answer(&text)),
            TurnResult::KeyRefused => Err(String::from("the key is refused")),
            TurnResult::NotFound => Err(String::from("the session is gone")),
            TurnResult::NotYours => Err(String::from("the session is another surface's")),
            result => Err(result.to_log_line()),
        }
    }
}

fn take_stream(
    answer: &mut crate::service::Connection,
    started: Instant,
    turn: &mut hermes_domain::Turn,
    stream: &mut Stream,
) -> String {
    answer.set_timeout(TIMEOUT);
    let mut text = String::new();
    let mut chunk = [0u8; READ_BYTES];
    let mut is_ended = false;
    loop {
        match answer.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                stream.take(&chunk[..count], started.elapsed(), |event| {
                    if is_ended {
                        return;
                    }
                    match event {
                        StreamEvent::Reply(Event::Text(delta)) => {
                            turn.note_reply();
                            text.push_str(&delta);
                        }
                        StreamEvent::Reply(_) => {}
                        StreamEvent::End(ending) => {
                            turn.take_end(ending);
                            is_ended = true;
                        }
                    }
                });
                if is_ended {
                    break;
                }
            }
            Err(e) => {
                turn.take_error(e.to_string());
                return text;
            }
        }
    }
    if !is_ended {
        turn.take_error(r1_funcore::domain::service::NO_ANSWER.to_string());
    }
    text
}

fn take_chore(shared: &Shared<Taker>, chore: Chore) {
    let mut voice = shared.board.lock();
    if let Some(input) = voice.job.take_chore(chore) {
        voice.take_input(input);
    }
    drop(voice);
    shared.wake_all();
}

impl Worker for Taker {
    type State = todo::State;
    type Stay = Hold;
    const NAME: &str = "todo";
    const THREADS: [&str; 2] = ["todo", "todo turns"];
    const FILE: &CStr = c"todo";
    const CHORE: Option<ChoreRunner<Self>> = Some(take_chore);
    const DOWN: fn(&Hold) -> &NetworkDown = Hold::down;

    fn stay(&self, shared: &Shared<Self>, needs_key: bool) -> Result<Hold, Fault> {
        if needs_key { shared.account.hold() } else { self.online.hold() }
    }

    fn turn(&self, shared: &Shared<Self>, hold: &mut Hold, inputs: Vec<Input>) {
        let down = hold.down();
        for input in inputs {
            let standing = shared.board.lock().job.standing();
            match input {
                Input::Said(query) => {
                    let kind = match query {
                        Query::Voice { .. } => InputKind::Voice,
                        Query::Text(_) => InputKind::Text,
                    };
                    match shared.write_down(
                        query,
                        down,
                        (Subject::Todo, ""),
                        "todo: the to-do said is not written down",
                        None,
                    ) {
                        Ok(words) => {
                            shared.set_phase(Phase::Thinking);
                            self.add(shared, standing, &words, kind, false, down);
                        }
                        Err(fault) => shared.fail(&fault),
                    }
                }
                Input::Add { words, is_console } => {
                    shared.set_phase(Phase::Thinking);
                    self.add(shared, standing, &words, InputKind::Text, is_console, down);
                }
                Input::Refresh { is_console } => self.refresh(shared, standing, is_console, down),
                Input::Complete { id, is_console } => self.complete(shared, standing, &id, is_console, down),
            }
        }
        shared.set_phase(Phase::Idle);
    }
}
