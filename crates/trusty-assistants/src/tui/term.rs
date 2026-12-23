//! `ta tui`'s terminal layer: keys in, frames out, requests run (#12453 I6).
//!
//! Why: the only part of `ta tui` that needs a terminal; it holds no state of
//! its own, so everything it shows comes from [`App`] and the view model.
//! What: [`run`] enters the alternate screen (`ratatui::try_init`, restored
//! on every exit), reads keys on a thread, runs each [`Effect`] on a task
//! with the [`Client`], and draws after every key or answer. `Effect::Cancel`
//! aborts the running turn's stream task and calls the chat server's cancel
//! route (#12453 I7). A link row is
//! drawn as one OSC-8 hyperlink cell span (`CellDiffOption::ForcedWidth`);
//! an image opens through the system viewer (`open` on macOS, `xdg-open`
//! elsewhere) on its server URL, so nothing is written to disk.
//! Test: none here: it needs a terminal. The state it draws is tested in
//! `app::tests` and `tests/tui_contract.rs`.

use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::{AbortHandle, JoinHandle};

use super::TuiError;
use super::app::{App, Effect, Focus, Key, Msg, Screen};
use super::client::Client;
use super::model::StreamEvent;
use super::view::{ListRow, ListTab, Tone, row_sub};
use super::wrap::{Row, layout, truncate, width_of};

/// What the loop wakes on.
enum Input {
    Key(Key),
    Msg(Msg),
    Redraw,
}

/// Restores the terminal when dropped, on every exit path.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

/// Run the chat until the app quits.
pub async fn run(client: Client, mut app: App) -> Result<(), TuiError> {
    let (tx, mut rx) = unbounded_channel();
    // #12453 I7: armed before init, so a half-done init is undone too.
    let restore = Restore;
    let mut terminal = ratatui::try_init()?;
    let stop = Arc::new(AtomicBool::new(false));
    let keys = spawn_keys(tx.clone(), stop.clone());
    // #12453 I7: the running turn's stream task, closed by `Effect::Cancel`.
    let mut stream: Option<(String, AbortHandle)> = None;
    for effect in app.start() {
        spawn_effect(&client, effect, &tx);
    }
    let result = loop {
        if let Err(e) = terminal.draw(|f| draw(f, &app, &client)) {
            break Err(TuiError::Terminal(e));
        }
        let Some(input) = rx.recv().await else {
            break Ok(());
        };
        let effects = match input {
            Input::Key(k) => app.key(k),
            Input::Msg(m) => app.apply(m),
            Input::Redraw => Vec::new(),
        };
        for effect in effects {
            match effect {
                Effect::Cancel { ref turn_id, .. } => {
                    if let Some((_, h)) = stream.take_if(|(sid, _)| sid == turn_id) {
                        h.abort(); // dropping the response closes the stream
                    }
                    spawn_effect(&client, effect, &tx);
                }
                Effect::Stream { ref turn_id, .. } => {
                    let id = turn_id.clone();
                    stream = Some((id, spawn_effect(&client, effect, &tx).abort_handle()));
                }
                other => {
                    spawn_effect(&client, other, &tx);
                }
            }
        }
        if app.quit {
            break Ok(());
        }
    };
    stop.store(true, Ordering::Relaxed);
    drop(restore);
    let _ = keys.join();
    result
}

fn key_of(code: KeyCode, mods: KeyModifiers) -> Option<Key> {
    Some(match code {
        KeyCode::Char(c) if mods.contains(KeyModifiers::CONTROL) => {
            Key::Ctrl(c.to_ascii_lowercase())
        }
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Tab => Key::Tab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        _ => return None,
    })
}

fn spawn_keys(tx: UnboundedSender<Input>, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let ready = match event::poll(Duration::from_millis(100)) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Input::Msg(Msg::Failed(format!("terminal: {e}"))));
                    return;
                }
            };
            if !ready {
                continue;
            }
            let input = match event::read() {
                Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => {
                    key_of(k.code, k.modifiers).map(Input::Key)
                }
                Ok(Event::Resize(..)) => Some(Input::Redraw),
                Ok(_) => None,
                Err(e) => Some(Input::Msg(Msg::Failed(format!("terminal: {e}")))),
            };
            if let Some(input) = input
                && tx.send(input).is_err()
            {
                return;
            }
        }
    })
}

fn spawn_effect(client: &Client, effect: Effect, tx: &UnboundedSender<Input>) -> JoinHandle<()> {
    let (client, tx) = (client.clone(), tx.clone());
    tokio::spawn(async move {
        let send = |m: Msg| {
            let _ = tx.send(Input::Msg(m));
        };
        let failed = |e: TuiError| Msg::Failed(e.to_string());
        match effect {
            Effect::LoadAssistants => send(
                client
                    .assistants()
                    .await
                    .map_or_else(failed, Msg::Assistants),
            ),
            Effect::LoadThreads(f) => send(
                client
                    .threads(f.as_deref())
                    .await
                    .map_or_else(failed, Msg::Threads),
            ),
            Effect::Open { assistant, id } => {
                send(
                    client
                        .thread(&assistant, &id)
                        .await
                        .map_or_else(failed, Msg::Opened),
                );
            }
            Effect::NewThread(aid) => send(
                client
                    .new_thread(&aid)
                    .await
                    .map_or_else(failed, Msg::Created),
            ),
            Effect::Send {
                assistant,
                thread,
                text,
            } => {
                let r = client
                    .start_turn(&assistant, thread.as_deref(), &text)
                    .await;
                send(r.map_or_else(failed, |started| Msg::Started { started, text }));
            }
            Effect::Stream { assistant, turn_id } => {
                let wrap: fn(StreamEvent) -> Input = |e| Input::Msg(Msg::Stream(e));
                if let Err(e) = client.stream(&assistant, &turn_id, tx.clone(), wrap).await {
                    send(Msg::Stream(StreamEvent::Failure(e.to_string())));
                    send(Msg::Stream(StreamEvent::Done));
                }
            }
            Effect::LoadProjects(aid) => {
                send(
                    client
                        .projects(&aid)
                        .await
                        .map_or_else(failed, |p| Msg::Projects(p.projects)),
                );
            }
            Effect::SetProject {
                assistant,
                id,
                project,
            } => {
                let r = client.set_project(&assistant, &id, &project).await;
                send(r.map_or_else(failed, Msg::ProjectSet));
            }
            Effect::View(path) => send(view_file(&client, &path).await),
            Effect::Cancel { assistant, turn_id } => {
                // #12453: a `cancelling` answer is its own message, never dropped.
                send(match client.cancel_turn(&assistant, &turn_id).await {
                    Ok(state) if state == "cancelling" => Msg::Cancelling,
                    r => Msg::Cancelled(r.err().map(|e| e.to_string())),
                });
            }
        }
    })
}

/// Open a server path in the system viewer; the status line it leaves.
async fn view_file(client: &Client, path: &str) -> Msg {
    let Some(url) = client.absolute(path) else {
        return Msg::Failed(format!("cannot open {path}"));
    };
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let status = tokio::process::Command::new(opener)
        .arg(&url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
    match status {
        Ok(s) if s.success() => Msg::Note(format!("opened {url}")),
        Ok(s) => Msg::Failed(format!("{opener} {url} exited {s}")),
        Err(e) => Msg::Failed(format!("{opener}: {e}")),
    }
}

fn style_of(tone: Tone) -> Style {
    let s = Style::default();
    match tone {
        Tone::Owner => s.fg(Color::Cyan),
        Tone::Meta => s.fg(Color::DarkGray).add_modifier(Modifier::BOLD),
        Tone::Fold => s.fg(Color::Yellow),
        Tone::Step | Tone::Preview => s.fg(Color::DarkGray),
        Tone::File => s.fg(Color::Blue).add_modifier(Modifier::UNDERLINED),
        Tone::Image => s.fg(Color::Magenta),
        Tone::Result => s,
        Tone::Failure => s.fg(Color::Red),
    }
}

fn draw(f: &mut Frame, app: &App, client: &Client) {
    match app.screen {
        Screen::Threads => draw_threads(f, app),
        Screen::Thread | Screen::Picker => {
            draw_thread(f, app, client);
            if app.screen == Screen::Picker {
                draw_picker(f, app);
            }
        }
    }
}

/// The first row to show so `sel` stays in a window of `height` rows.
fn window(sel: usize, height: usize) -> usize {
    sel.saturating_sub(height.saturating_sub(1))
}

fn draw_threads(f: &mut Frame, app: &App) {
    let [top, body, help, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());
    let tab = |t: ListTab, name: &'static str| {
        let on = app.tab == t;
        Span::styled(
            name,
            if on {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            },
        )
    };
    let filter = app.filter.as_deref().unwrap_or("all assistants");
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Threads  ", Style::default().add_modifier(Modifier::BOLD)),
            tab(ListTab::Projects, " Projects "),
            Span::raw(" "),
            tab(ListTab::Threads, " Threads "),
            Span::raw(format!("   assistant: {filter}")),
        ])),
        top,
    );
    let rows = app.rows();
    let first = window(app.list_sel, body.height as usize);
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .skip(first)
        .take(body.height as usize)
        .map(|(i, row)| {
            let line = match row {
                ListRow::Header(p) => {
                    Line::styled(p.clone(), Style::default().add_modifier(Modifier::BOLD))
                }
                ListRow::Thread { depth, thread } => {
                    let when = chrono::DateTime::from_timestamp(thread.updated as i64, 0)
                        .map(|d| {
                            d.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M")
                                .to_string()
                        })
                        .unwrap_or_default();
                    Line::from(vec![
                        Span::raw(format!(
                            "  {}{}",
                            "  ".repeat(*depth),
                            super::view::clean(&thread.name)
                        )),
                        Span::styled(
                            format!("  {}", row_sub(thread, &when)),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ])
                }
            };
            if i == app.list_sel {
                line.patch_style(Style::default().add_modifier(Modifier::REVERSED))
            } else {
                line
            }
        })
        .collect();
    let empty = rows
        .is_empty()
        .then(|| Line::raw("  No threads yet. n starts one."));
    f.render_widget(Paragraph::new(empty.map_or(lines, |l| vec![l])), body);
    f.render_widget(
        Paragraph::new("Tab Projects/Threads · f assistant · n new thread · Enter open · Esc back · r reload · q quit")
            .style(Style::default().fg(Color::DarkGray)),
        help,
    );
    f.render_widget(Paragraph::new(app.status.as_str()), status);
}

fn draw_thread(f: &mut Frame, app: &App, client: &Client) {
    let [head, body, project, input, help] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(3),
        Constraint::Length(1),
    ])
    .areas(f.area());
    if let Some(t) = &app.thread {
        let sub = format!("{} · project: {}", t.assistant, t.project);
        f.render_widget(
            Paragraph::new(vec![
                Line::styled(
                    super::view::clean(&t.name),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Line::styled(
                    super::view::clean(&sub),
                    Style::default().fg(Color::DarkGray),
                ),
            ]),
            head,
        );
    }
    let width = body.width as usize;
    let rows = layout(&app.transcript(), width);
    let height = body.height as usize;
    let selected = (app.focus == Focus::Transcript).then_some(app.target_sel);
    let bottom = rows
        .len()
        .saturating_sub(height)
        .saturating_sub(app.scroll_up);
    let first = match selected.and_then(|s| rows.iter().position(|r| r.target == Some(s))) {
        Some(at) if at < bottom || at >= bottom + height => window(at, height),
        _ => bottom,
    };
    let shown: Vec<&Row> = rows.iter().skip(first).take(height).collect();
    let lines: Vec<Line> = shown
        .iter()
        .map(|r| {
            let pad = if r.right {
                width.saturating_sub(width_of(&r.text))
            } else {
                0
            };
            let mut style = style_of(r.tone);
            if r.target.is_some() && r.target == selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            Line::from(vec![
                Span::raw(" ".repeat(pad)),
                Span::styled(r.text.clone(), style),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(lines), body);
    for (y, r) in shown.iter().enumerate() {
        if let Some(url) = r.link.as_deref().and_then(|p| client.absolute(p)) {
            let pad = if r.right {
                width.saturating_sub(width_of(&r.text))
            } else {
                0
            };
            hyperlink(f, body.x + pad as u16, body.y + y as u16, &r.text, &url);
        }
    }
    f.render_widget(
        Paragraph::new(app.project_line()).style(Style::default().fg(Color::Green)),
        project,
    );
    let border = if app.focus == Focus::Input {
        Color::White
    } else {
        Color::DarkGray
    };
    let shown_input = truncate(&app.input, (input.width as usize).saturating_sub(2));
    f.render_widget(
        Paragraph::new(shown_input.clone()).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border))
                .title(" message "),
        ),
        input,
    );
    if app.focus == Focus::Input {
        f.set_cursor_position((input.x + 1 + width_of(&shown_input) as u16, input.y + 1));
    }
    let keys = match app.focus {
        Focus::Input if app.live.is_some() => {
            "Enter send · Tab transcript · Ctrl-P project · Ctrl-T threads · Ctrl-C cancel"
        }
        Focus::Input => {
            "Enter send · Tab transcript · Ctrl-P project · Ctrl-T threads · Ctrl-C quit"
        }
        Focus::Transcript => {
            "↑↓ select · Enter fold · o open image · p project · t threads · Tab type · q quit"
        }
    };
    let line = if app.status.is_empty() {
        keys.to_string()
    } else {
        format!("{} · {keys}", app.status)
    };
    f.render_widget(
        Paragraph::new(line).style(Style::default().fg(Color::DarkGray)),
        help,
    );
}

/// Draw `text` at `(x, y)` as one OSC-8 hyperlink to `url`.
///
/// The whole sequence sits in the first cell with a forced width, and the
/// cells it covers are skipped, so the diff writes it once and intact.
fn hyperlink(f: &mut Frame, x: u16, y: u16, text: &str, url: &str) {
    let w = width_of(text);
    let Some(forced) = u16::try_from(w).ok().and_then(NonZeroU16::new) else {
        return;
    };
    let buf = f.buffer_mut();
    let area = buf.area;
    if y >= area.bottom() || x + forced.get() > area.right() {
        return;
    }
    let style = buf[(x, y)].style();
    buf[(x, y)]
        .set_symbol(&format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\"))
        .set_style(style)
        .set_diff_option(CellDiffOption::ForcedWidth(forced));
    for dx in 1..forced.get() {
        buf[(x + dx, y)].set_diff_option(CellDiffOption::Skip);
    }
}

fn draw_picker(f: &mut Frame, app: &App) {
    let area = f.area();
    let w = area.width.min(50);
    let h = (app.projects.len() as u16 + 2).min(area.height);
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    let current = app.thread.as_ref().map(|t| t.project.as_str());
    let lines: Vec<Line> = app
        .projects
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mark = if Some(p.as_str()) == current {
                "• "
            } else {
                "  "
            };
            let line = Line::raw(format!("{mark}{}", super::view::clean(p)));
            if i == app.project_sel {
                line.patch_style(Style::default().add_modifier(Modifier::REVERSED))
            } else {
                line
            }
        })
        .collect();
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" project · Enter choose · Esc cancel "),
        ),
        rect,
    );
}
