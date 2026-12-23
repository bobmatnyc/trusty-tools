//! `ta tui`'s state and keys, with no terminal and no network (#12453 I6).
//!
//! Why: the screens, keys and stream handling must be testable without a
//! terminal or a server; the terminal layer only draws [`App`] and runs the
//! [`Effect`]s it asks for.
//! What: [`App::key`] and [`App::apply`] take a key or a server answer and
//! return the requests to make. Screens: the threads view (Projects or
//! Threads, Tab toggles; `f` filters by assistant; `n` makes a new thread
//! with no project question; Enter opens), the open thread (Enter sends;
//! Tab moves to the transcript, where Enter opens a fold and `o` opens an
//! image; Ctrl-P or `p` re-selects the project; Ctrl-T or Esc returns to the
//! threads view), and the project picker. Ctrl-C cancels a running turn and
//! quits when none runs, so a second Ctrl-C after a cancel quits (#12453 I7). A streamed turn is built as the
//! page builds it (text before a tool step moves into the fold), and on
//! `done` the thread is read again, so what stays on screen is the saved turn.
//! Test: `app::tests` (`app_tests.rs`).

use std::collections::HashSet;

use super::model::{
    AssistantList, ProducedFile, StreamEvent, Thread, ThreadList, ThreadSummary, Turn, TurnStarted,
    WorkStep,
};
use super::view::{ListRow, ListTab, Target, ViewLine, list_rows, turn_lines};

/// A key, as the app reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Ctrl(char),
    Enter,
    Esc,
    Tab,
    Backspace,
    Up,
    Down,
    PageUp,
    PageDown,
}

/// A server answer or stream event for the app.
#[derive(Debug, Clone)]
pub enum Msg {
    Assistants(AssistantList),
    Threads(ThreadList),
    Opened(Thread),
    Created(ThreadSummary),
    Started {
        started: TurnStarted,
        text: String,
    },
    Stream(StreamEvent),
    Projects(Vec<String>),
    ProjectSet(ThreadSummary),
    Failed(String),
    /// A line for the status bar only.
    Note(String),
    /// #12453 I7: the server answered a cancel; `Some` holds why it failed.
    Cancelled(Option<String>),
    /// #12453: the server answered a cancel with `cancelling`: the turn still runs.
    Cancelling,
}

/// A request the terminal layer makes for the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    LoadAssistants,
    LoadThreads(Option<String>),
    Open {
        assistant: String,
        id: String,
    },
    NewThread(String),
    Send {
        assistant: String,
        thread: Option<String>,
        text: String,
    },
    Stream {
        assistant: String,
        turn_id: String,
    },
    LoadProjects(String),
    SetProject {
        assistant: String,
        id: String,
        project: String,
    },
    /// Open a server path in the system viewer.
    View(String),
    /// #12453 I7: stop this turn: close its stream and ask the chat server
    /// to stop it (`POST <prefix>/chat/cancel/<turn id>`).
    Cancel {
        assistant: String,
        turn_id: String,
    },
}

/// Which screen is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Threads,
    Thread,
    Picker,
}

/// Where keys go on the thread screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Input,
    Transcript,
}

/// A turn while its stream runs, built as the page's `send` builds it.
#[derive(Debug, Clone, Default)]
pub struct LiveTurn {
    pub turn_id: String,
    pub text: String,
    pub work: Vec<WorkStep>,
    pub segment: String,
    pub files: Vec<ProducedFile>,
    pub failure: Option<String>,
}

impl LiveTurn {
    /// The turn as the view model reads it; `state` `open` until it is saved.
    pub fn as_turn(&self) -> Turn {
        Turn {
            turn_id: self.turn_id.clone(),
            text: self.text.clone(),
            work: self.work.clone(),
            result: Some(self.segment.clone()),
            files: self.files.clone(),
            state: if self.failure.is_some() {
                "failed"
            } else {
                "open"
            }
            .into(),
            error: self.failure.clone(),
            ..Turn::default()
        }
    }
}

/// The whole app state.
#[derive(Debug)]
pub struct App {
    pub screen: Screen,
    pub tab: ListTab,
    pub assistants: AssistantList,
    /// The assistant filter; `None` is every assistant.
    pub filter: Option<String>,
    pub items: Vec<ThreadSummary>,
    pub list_sel: usize,
    pub thread: Option<Thread>,
    pub live: Option<LiveTurn>,
    pub open_folds: HashSet<String>,
    pub focus: Focus,
    pub input: String,
    /// The selected transcript target (fold row or image).
    pub target_sel: usize,
    /// Rows scrolled up from the end of the transcript.
    pub scroll_up: usize,
    pub projects: Vec<String>,
    pub project_sel: usize,
    pub status: String,
    /// #12453: the status of a cancel the server has not confirmed; it outlives
    /// a thread re-read, and Ctrl-C warns once before it quits.
    pub unstopped: Option<String>,
    pub quit: bool,
}

impl Default for App {
    fn default() -> Self {
        Self {
            screen: Screen::Threads,
            tab: ListTab::Projects,
            assistants: AssistantList::default(),
            filter: None,
            items: Vec::new(),
            list_sel: 0,
            thread: None,
            live: None,
            open_folds: HashSet::new(),
            focus: Focus::Input,
            input: String::new(),
            target_sel: 0,
            scroll_up: 0,
            projects: Vec::new(),
            project_sel: 0,
            status: String::from("loading threads…"),
            unstopped: None,
            quit: false,
        }
    }
}

impl App {
    /// The requests the app makes when it starts.
    pub fn start(&self) -> Vec<Effect> {
        vec![Effect::LoadAssistants, Effect::LoadThreads(None)]
    }

    /// The threads view's rows.
    pub fn rows(&self) -> Vec<ListRow> {
        list_rows(&self.items, self.tab)
    }

    /// The assistant a new thread or message goes to.
    fn assistant(&self) -> Option<String> {
        self.thread
            .as_ref()
            .map(|t| t.assistant.clone())
            .or_else(|| self.filter.clone())
            .or_else(|| {
                (!self.assistants.default.is_empty()).then(|| self.assistants.default.clone())
            })
    }

    fn assistant_name(&self, id: &str) -> String {
        self.assistants
            .assistants
            .iter()
            .find(|a| a.id == id && !a.name.is_empty())
            .map_or_else(|| id.to_string(), |a| a.name.clone())
    }

    /// The open thread's transcript, the streaming turn last.
    pub fn transcript(&self) -> Vec<ViewLine> {
        let Some(t) = &self.thread else {
            return Vec::new();
        };
        let name = self.assistant_name(&t.assistant);
        let mut out: Vec<ViewLine> = t
            .turns
            .iter()
            .flat_map(|turn| turn_lines(turn, &name, self.open_folds.contains(&turn.turn_id)))
            .collect();
        if let Some(live) = &self.live {
            let open = self.open_folds.contains(&live.turn_id);
            out.extend(turn_lines(&live.as_turn(), &name, open));
        }
        out
    }

    /// The selectable targets of the transcript, in order.
    pub fn targets(&self) -> Vec<Target> {
        self.transcript()
            .into_iter()
            .filter_map(|l| l.target)
            .collect()
    }

    /// The line above the input: the thread's project and how it was chosen.
    pub fn project_line(&self) -> String {
        match &self.thread {
            Some(t) => format!(
                "project: {} ({}) · Ctrl-P to change",
                super::view::clean(&t.project),
                super::view::how(&t.project_source)
            ),
            None => "project: chosen when the thread starts".into(),
        }
    }

    /// One key; the requests it makes.
    pub fn key(&mut self, key: Key) -> Vec<Effect> {
        if key == Key::Ctrl('c') {
            return self.ctrl_c(); // #12453 I7: cancel a running turn, else quit
        }
        match self.screen {
            Screen::Threads => self.threads_key(key),
            Screen::Thread => self.thread_key(key),
            Screen::Picker => self.picker_key(key),
        }
    }

    fn threads_key(&mut self, key: Key) -> Vec<Effect> {
        let rows = self.rows();
        match key {
            Key::Char('q') => self.quit = true,
            Key::Tab => {
                self.tab = match self.tab {
                    ListTab::Projects => ListTab::Threads,
                    ListTab::Threads => ListTab::Projects,
                };
                self.list_sel = 0;
            }
            Key::Up | Key::Char('k') => self.list_sel = self.list_sel.saturating_sub(1),
            Key::Down | Key::Char('j') => {
                self.list_sel = (self.list_sel + 1).min(rows.len().saturating_sub(1));
            }
            Key::Char('f') => {
                let ids: Vec<String> = self
                    .assistants
                    .assistants
                    .iter()
                    .map(|a| a.id.clone())
                    .collect();
                self.filter = match &self.filter {
                    None => ids.first().cloned(),
                    Some(cur) => ids.iter().skip_while(|i| *i != cur).nth(1).cloned(),
                };
                self.list_sel = 0;
                return vec![Effect::LoadThreads(self.filter.clone())];
            }
            Key::Char('r') => return vec![Effect::LoadThreads(self.filter.clone())],
            Key::Char('n') => {
                let aid = self.filter.clone().or_else(|| self.assistant());
                return aid.map(Effect::NewThread).into_iter().collect();
            }
            Key::Esc if self.thread.is_some() => self.screen = Screen::Thread,
            Key::Enter => {
                if let Some(ListRow::Thread { thread, .. }) = rows.get(self.list_sel) {
                    return vec![Effect::Open {
                        assistant: thread.assistant.clone(),
                        id: thread.id.clone(),
                    }];
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn show_threads(&mut self) -> Vec<Effect> {
        self.screen = Screen::Threads;
        vec![Effect::LoadThreads(self.filter.clone())]
    }

    fn pick_project(&mut self) -> Vec<Effect> {
        match &self.thread {
            Some(t) => vec![Effect::LoadProjects(t.assistant.clone())],
            None => {
                self.status = "send a message first; the thread gets its project then".into();
                Vec::new()
            }
        }
    }

    fn thread_key(&mut self, key: Key) -> Vec<Effect> {
        match (self.focus, key) {
            (_, Key::Ctrl('t')) | (_, Key::Esc) => return self.show_threads(),
            (_, Key::Ctrl('p')) => return self.pick_project(),
            (_, Key::PageUp) => self.scroll_up += 10,
            (_, Key::PageDown) => self.scroll_up = self.scroll_up.saturating_sub(10),
            (Focus::Input, Key::Tab) => self.focus = Focus::Transcript,
            (Focus::Input, Key::Enter) => return self.send(),
            (Focus::Input, Key::Backspace) => {
                self.input.pop();
            }
            (Focus::Input, Key::Char(c)) => self.input.push(c),
            (Focus::Transcript, Key::Tab | Key::Char('i')) => self.focus = Focus::Input,
            (Focus::Transcript, Key::Char('q')) => self.quit = true,
            (Focus::Transcript, Key::Char('p')) => return self.pick_project(),
            (Focus::Transcript, Key::Char('t')) => return self.show_threads(),
            (Focus::Transcript, Key::Up | Key::Char('k')) => {
                self.target_sel = self.target_sel.saturating_sub(1);
            }
            (Focus::Transcript, Key::Down | Key::Char('j')) => {
                self.target_sel = (self.target_sel + 1).min(self.targets().len().saturating_sub(1));
            }
            (Focus::Transcript, Key::Enter) => {
                if let Some(Target::Fold(id)) = self.targets().get(self.target_sel).cloned()
                    && !self.open_folds.remove(&id)
                {
                    self.open_folds.insert(id);
                }
            }
            (Focus::Transcript, Key::Char('o')) => {
                if let Some(Target::Image(path)) = self.targets().get(self.target_sel) {
                    return vec![Effect::View(path.clone())];
                }
                self.status = "select an [image] row to open it".into();
            }
            _ => {}
        }
        Vec::new()
    }

    fn picker_key(&mut self, key: Key) -> Vec<Effect> {
        match key {
            Key::Esc => self.screen = Screen::Thread,
            Key::Up | Key::Char('k') => self.project_sel = self.project_sel.saturating_sub(1),
            Key::Down | Key::Char('j') => {
                self.project_sel =
                    (self.project_sel + 1).min(self.projects.len().saturating_sub(1));
            }
            Key::Enter => {
                self.screen = Screen::Thread;
                if let (Some(t), Some(p)) = (&self.thread, self.projects.get(self.project_sel)) {
                    return vec![Effect::SetProject {
                        assistant: t.assistant.clone(),
                        id: t.id.clone(),
                        project: p.clone(),
                    }];
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn send(&mut self) -> Vec<Effect> {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return Vec::new();
        }
        if self.live.is_some() {
            self.status = "a reply is still streaming".into();
            return Vec::new();
        }
        let Some(assistant) = self.assistant() else {
            self.status = "no assistant to send to".into();
            return Vec::new();
        };
        self.input.clear();
        self.scroll_up = 0;
        self.unstopped = None; // #12453: a new turn replaces the old cancel's status
        self.live = Some(LiveTurn {
            text: text.clone(),
            ..LiveTurn::default()
        });
        self.status = "sending…".into();
        vec![Effect::Send {
            assistant,
            thread: self.thread.as_ref().map(|t| t.id.clone()),
            text,
        }]
    }

    /// One server answer or stream event; the requests it makes.
    pub fn apply(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Assistants(list) => self.assistants = list,
            Msg::Threads(list) => {
                self.items = list.threads;
                self.list_sel = self.list_sel.min(self.rows().len().saturating_sub(1));
                self.status = format!("{} threads", self.items.len());
            }
            Msg::Opened(thread) => {
                if self.thread.as_ref().is_none_or(|t| t.id != thread.id) {
                    self.open_folds.clear();
                    self.target_sel = 0;
                    self.scroll_up = 0;
                }
                self.thread = Some(thread);
                self.screen = Screen::Thread;
                self.focus = Focus::Input;
                // #12453: a cancel the server has not confirmed stays on the status line.
                self.status = self.unstopped.clone().unwrap_or("opened thread".into());
            }
            Msg::Created(summary) => {
                return vec![Effect::Open {
                    assistant: summary.assistant,
                    id: summary.id,
                }];
            }
            Msg::Started { started, text } => return self.started(started, text),
            Msg::Cancelled(failed) => return self.cancelled(failed),
            Msg::Cancelling => return self.cancelling(),
            Msg::Stream(ev) => return self.stream(ev),
            Msg::Projects(list) => {
                let current = self.thread.as_ref().map(|t| t.project.clone());
                self.project_sel = list
                    .iter()
                    .position(|p| Some(p) == current.as_ref())
                    .unwrap_or(0);
                self.projects = list;
                self.screen = Screen::Picker;
            }
            Msg::ProjectSet(s) => {
                self.rename(&s.id, &s.name, &s.project, &s.project_source);
                self.status = format!("thread moved to {}", s.project);
            }
            Msg::Note(text) => self.status = text,
            Msg::Failed(why) => {
                if self.live.as_ref().is_some_and(|l| l.turn_id.is_empty()) {
                    self.live = None; // the turn never started
                }
                self.status = why;
            }
        }
        Vec::new()
    }

    pub(super) fn rename(&mut self, id: &str, name: &str, project: &str, source: &str) {
        if let Some(t) = self.thread.as_mut().filter(|t| t.id == id) {
            t.rename(name, project, source);
        }
        for item in self.items.iter_mut().filter(|t| t.id == id) {
            item.name = name.to_string();
            item.project = project.to_string();
            item.project_source = source.to_string();
        }
    }

    fn stream(&mut self, ev: StreamEvent) -> Vec<Effect> {
        if let StreamEvent::Thread(t) = &ev {
            self.rename(&t.id, &t.name, &t.project, &t.project_source);
            return Vec::new();
        }
        // #12453 I7: a cancelled stream's late events reach no turn.
        let Some(live) = self.live.as_mut().filter(|l| !l.turn_id.is_empty()) else {
            return Vec::new();
        };
        match ev {
            StreamEvent::Chunk(text) => live.segment.push_str(&text),
            StreamEvent::Tool { running: true } => {
                if !live.segment.trim().is_empty() {
                    let said = std::mem::take(&mut live.segment);
                    live.work.push(WorkStep {
                        kind: "text".into(),
                        text: Some(said),
                        ms: None,
                    });
                }
                live.segment.clear();
                live.work.push(WorkStep {
                    kind: "running".into(),
                    ..WorkStep::default()
                });
            }
            StreamEvent::Tool { running: false } => {
                if let Some(step) = live.work.iter_mut().rev().find(|s| s.kind == "running") {
                    step.kind = "tool".into();
                }
            }
            StreamEvent::File(f) => live.files.push(f),
            StreamEvent::Failure(why) => live.failure = Some(why),
            StreamEvent::Viz(_) | StreamEvent::Thread(_) => {}
            StreamEvent::Done => {
                let failed = live.failure.clone();
                self.status =
                    failed.map_or_else(|| "reply saved".into(), |w| format!("failed: {w}"));
                self.live = None;
                if let Some(t) = &self.thread {
                    return vec![Effect::Open {
                        assistant: t.assistant.clone(),
                        id: t.id.clone(),
                    }];
                }
            }
        }
        Vec::new()
    }
}

// #12453 I7: a turn's start and its Ctrl-C cancel.
#[path = "app_turn.rs"]
mod turn;

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
