//! The `tm ls` TUI's new-session flow (#7395).
//!
//! Why: the session TUI (#7224) could select, rename and delete a session but
//! never create one, so an operator who wanted a session in a project that had
//! none had to leave the surface and type `tm session new`. This adds the
//! missing verb without adding a second way to do it.
//!
//! What this REUSES. The registered projects come from
//! [`trusty_mpm::client::DaemonClient::registry_list_projects`] — the same
//! `GET /api/v1/projects` read `tm project list` performs
//! ([`crate::commands::project::list_rows`]). An unregistered path is
//! registered through [`crate::commands::projects::registry::register`], the
//! upsert `tm projects register` and the post-clone account step both call. The
//! session itself is created and attached by
//! [`crate::commands::guided_launch::launch_new_session_and_attach`], the same
//! function the numbered picker's launch-new arm reaches — so the TUI cannot
//! disagree with the CLI about what "a new session" is. Nothing here issues a
//! spawn POST or a register PUT of its own.
//!
//! What is NEW is only the choosing: [`NewSessionFlow`] is a pure state machine
//! over the target list and the typed-path buffer, and [`perform_with`] is the
//! driver that orders register-then-create.
//!
//! #7406 polished that choosing without touching either leg: the overlay opens
//! on the cursor session's project ([`preselect_index`]), each row reads
//! `owner/repo` rather than the stored URL or path ([`row_labels`]), and a
//! registration nobody can work in is dropped by
//! [`is_offerable_project`](crate::commands::projects::offerable::is_offerable_project).
//!
//! #7421 made the choosing usable past eight registrations: the rows come in a
//! deterministic order ([`super::new_session_order::ordered_targets`]), the
//! overlay says where in the list the window sits
//! ([`NewSessionFlow::position`]), and typing narrows it
//! ([`NewSessionFlow::filter`]).
//!
//! #7488 made the choosing structural and open-ended: the rows are grouped by
//! owner-or-domain ([`super::new_session_order::group_of`]), and the filter box
//! doubles as free-text entry — a clone URL, `owner/repo` or
//! `domain/owner/repo` the registry does not hold is cloned and registered
//! through the SAME [`perform`] driver a typed checkout path uses
//! ([`super::new_session_entry`]).
//!
//! #11822: the overlay opens on the cwd repo ([`super::new_session_cwd`]),
//! each row says why it is offered, and an arrow in the path entry returns to
//! the list.
//!
//! Test: `new_session_*` in `super::tests`, `new_session_cwd_*` in
//! `super::new_session_cwd_tests`.

use std::future::Future;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use trusty_common::github_path::parse_remote_url;
use trusty_mpm::client::{DaemonClient, ManagedSessionSummary};
use trusty_mpm::core::remote_url_redact::redact_stored_url;
use trusty_mpm::project::record::repo_url_matches;
use trusty_mpm::project::{Project, local_checkout_for};

use crate::commands::picker_launch_new::LaunchIsolation;
use crate::commands::projects::registry::RegisterInput;
use crate::commands::tmux_attach::AttachOutcome;

pub(crate) use super::new_session_label::row_labels;
use super::new_session_name::NameStep;
use super::state::Input;

/// The most target rows the overlay shows at once; a short terminal shows fewer.
const PICK_ROWS: usize = 8;

/// One thing the operator can start a session in.
///
/// Why: the registry answers "which projects does tm already know", and the
/// operator's own checkout answers the rest. Both are rows in one list rather
/// than two separate prompts, so a single Enter confirms either.
/// What: [`Self::Registered`] carries the registry's `repo_url` — the row's
/// identity — beside the directory a session in it actually runs in (#7887),
/// and [`Self::Other`] is the escape hatch that opens the free-text path entry.
/// Test: `new_session_targets_from_puts_the_path_escape_last`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// A project already in the daemon's registry.
    Registered {
        /// The registry key, shown in the row and used as the status label.
        name: String,
        /// The registry's `repo_url` — what the row is LABELLED and matched by.
        ///
        /// #7887: never the create call's argument. It is typically a GitHub
        /// URL, and since ADR-0055 the daemon takes an existing directory.
        repo: String,
        /// The directory a session in this project runs in (#7887).
        ///
        /// [`local_checkout_for`]'s answer for the registry row, resolved when
        /// the list is built; `None` when `repo_url` names no project at all.
        checkout: Option<PathBuf>,
        /// #12216: the row is `registered_via: auto`, so the picker offers it
        /// only when it is the cwd repo ([`super::new_session_cwd::with_cwd`]).
        auto: bool,
    },
    /// #11822: the cwd repo, when no registry row names it.
    Cwd(ProjectIdentity),
    /// Type a path to a checkout the registry does not have yet.
    Other,
}

/// How a registry row becomes the directory a session in it runs in (#7887).
///
/// Why: the production answer ([`local_checkout_for`]) depends on this host's
/// projects root and on what is on its disk, neither of which a unit test
/// should need. A function pointer keeps the whole registered-row branch
/// decidable with a stub — the same seam [`Resolver`] is for typed paths.
/// Test: `new_session_confirming_a_registered_project_sends_its_local_checkout`.
pub(crate) type CheckoutOf = fn(&Project) -> Option<PathBuf>;

/// A project identity resolved from a typed checkout path.
///
/// Why: registering a project needs a name and a repo URL, and creating a
/// session in it needs the local working-tree root. All three come from one
/// look at the checkout, so they travel together.
/// What: `name` is the repo leaf (the registry's naming convention), `repo_url`
/// the canonical GitHub URL, `root` the git working-tree root.
/// Test: `new_session_unregistered_path_registers_before_creating`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectIdentity {
    /// Registry key for the project.
    pub(crate) name: String,
    /// Canonical repository URL.
    pub(crate) repo_url: String,
    /// Local git working-tree root.
    pub(crate) root: String,
}

/// How a typed path becomes a [`ProjectIdentity`].
///
/// Why: the resolution reads a real git checkout, which no unit test should
/// need. A function pointer keeps the whole unregistered-path branch decidable
/// with a stub — production passes [`derive_identity`], tests pass their own.
/// Test: `new_session_unregistered_path_registers_before_creating`,
/// `new_session_rejects_a_path_that_is_not_a_checkout`.
pub(crate) type Resolver = fn(&str) -> Option<ProjectIdentity>;

/// A project the flow must register before a session can be created in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewProject {
    /// Registry key.
    pub(crate) name: String,
    /// Repository URL.
    pub(crate) repo_url: String,
}

/// One confirmed new-session flow, as the driver must perform it.
///
/// Why: the state machine decides, the driver acts — the same split every other
/// action in this surface makes, which is what lets "register runs before
/// create" be asserted without a daemon.
/// What: `register` is `Some` only for a path the registry does not already
/// hold; `repo` is what the create call receives; `label` names the project in
/// the status line.
/// Test: `new_session_confirming_a_registered_project_creates_without_registering`,
/// `new_session_unregistered_path_registers_before_creating`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewSessionRequest {
    /// Register this first, when the target was not already registered.
    pub(crate) register: Option<NewProject>,
    /// The `repo_url` argument for the create call.
    pub(crate) repo: String,
    /// The project's display name.
    pub(crate) label: String,
    /// #8587: the slugged session name from the Ctrl-N name step; `None`
    /// takes the daemon's default `tm-<project>[-NN]`.
    pub(crate) name_hint: Option<String>,
}

/// What one keystroke did to the flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// The overlay changed; draw it again.
    Redraw,
    /// Nothing changed.
    Ignore,
    /// Leave the flow and return to the list unchanged.
    Cancel,
    /// The typed text is unusable; keep the entry open and say why.
    Reject(String),
    /// Confirmed — perform this.
    Create(NewSessionRequest),
}

/// The new-session overlay's own state.
///
/// Why: a buffer and a selection that only this flow owns, so opening and
/// closing it cannot disturb the session list, the pinned selection, or the
/// scroll offset behind it (#7395 requirement 4).
/// What: `typed` is `Some` exactly while the free-text path entry is open;
/// until then the operator is moving over `targets`.
/// Test: `new_session_*` in `super::tests`.
#[derive(Debug, Clone)]
pub(crate) struct NewSessionFlow {
    targets: Vec<Target>,
    selected: usize,
    typed: Option<String>,
    /// #7421: the substring the operator has typed to narrow the rows.
    filter: String,
    /// #8587: `Some` while the Ctrl-N name step is open.
    naming: Option<NameStep>,
    /// #11822: which target is the cwd repo, for its row reason.
    cwd: Option<usize>,
    /// #11947: list rows the overlay can draw, set by [`Self::fit_window`].
    window: usize,
    /// #11947: first drawn row, kept so moving inside the window holds still.
    offset: usize,
    resolve: Resolver,
}

/// Equality is over what the operator can SEE, never the resolver.
///
/// Why: `Mode` is compared in tests, so this type owes a `PartialEq` — but a
/// derived one compares the function pointer too, and Rust does not guarantee
/// two references to the same function share an address. Comparing the targets,
/// the highlight and the buffer is both meaningful and stable.
impl PartialEq for NewSessionFlow {
    fn eq(&self, other: &Self) -> bool {
        self.targets == other.targets
            && self.selected == other.selected
            && self.typed == other.typed
            && self.filter == other.filter
            && self.naming == other.naming
            && self.cwd == other.cwd
    }
}

impl Eq for NewSessionFlow {}

impl NewSessionFlow {
    /// Open the flow over `targets`, resolving typed paths against real git.
    pub(crate) fn new(targets: Vec<Target>) -> Self {
        Self::with_resolver(targets, derive_identity)
    }

    /// Open the flow with an explicit [`Resolver`] (the test seam).
    pub(crate) fn with_resolver(targets: Vec<Target>, resolve: Resolver) -> Self {
        Self {
            targets,
            selected: 0,
            typed: None,
            filter: String::new(),
            naming: None,
            cwd: None,
            window: PICK_ROWS,
            offset: 0,
            resolve,
        }
    }

    /// Open on the cwd repo, else on the cursor session's project (#11822).
    ///
    /// Why: the repo the operator ran `tm` in is the one they want a session
    /// in. The #7406 cursor rule — the project of the row the overlay was
    /// opened from — stays as the fallback for a cwd that is no repo.
    /// What: [`super::new_session_cwd::with_cwd`] adds or finds the cwd row;
    /// with none, [`preselect_index`] answers for `session`, falling back to
    /// the first row when nothing matches.
    /// Test: `new_session_cwd_preselects_an_unregistered_cwd_repo`,
    /// `new_session_cwd_falls_back_to_the_cursor_without_a_cwd_repo`,
    /// `new_session_preselects_the_cursor_sessions_project`.
    pub(crate) fn preselected(
        mut self,
        cwd: Option<ProjectIdentity>,
        session: Option<&ManagedSessionSummary>,
    ) -> Self {
        let (targets, at) =
            super::new_session_cwd::with_cwd(std::mem::take(&mut self.targets), cwd);
        self.targets = targets;
        self.cwd = at;
        self.selected = at.unwrap_or_else(|| preselect_index(&self.targets, session));
        self
    }

    /// The free-text buffer, while the path entry is open.
    pub(crate) fn typed(&self) -> Option<&str> {
        self.typed.as_deref()
    }

    /// The Ctrl-N name step, while it is open (#8587).
    pub(crate) fn naming(&self) -> Option<&NameStep> {
        self.naming.as_ref()
    }

    /// The substring the operator has typed to narrow the rows (#7421).
    pub(crate) fn filter(&self) -> &str {
        &self.filter
    }

    /// Which targets the current filter shows, as indices into `targets`.
    ///
    /// Why (#7421): the filter changes what the operator can move over, so the
    /// window, the highlight and the position indicator all have to read the
    /// same answer rather than each deriving one.
    /// What: every row whose [`row_labels`] label contains the filter, compared
    /// case-insensitively. [`Target::Other`] always survives — filtering the
    /// typed-path escape away would leave a non-matching filter with no way
    /// forward and no way to reach a checkout the registry lacks.
    /// Test: `new_session_typing_filters_the_rows`.
    fn visible(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        row_labels(&self.targets)
            .into_iter()
            .enumerate()
            .filter(|(i, label)| {
                needle.is_empty()
                    || matches!(self.targets.get(*i), Some(Target::Other))
                    || label.to_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Where the highlight sits within [`Self::visible`].
    fn cursor(&self, visible: &[usize]) -> usize {
        visible
            .iter()
            .position(|i| *i == self.selected)
            .unwrap_or(0)
    }

    /// First visible row the window draws, given where the highlight is.
    ///
    /// #11947: [`super::layout::visible_window`] from the kept offset, so the
    /// rows scroll only when the highlight crosses an edge, never pinning it
    /// to the bottom row.
    fn window_start(&self, visible: &[usize]) -> usize {
        let cursor = self.cursor(visible);
        super::layout::visible_window(visible.len(), cursor, self.window, self.offset).0
    }

    /// Size the window to the rows the overlay can draw (#11947).
    ///
    /// Why: the overlay is a share of the terminal height, so a fixed
    /// [`PICK_ROWS`] window was clipped on a short terminal and the highlight
    /// could sit on a row that was never drawn.
    /// What: sets the window to `rows`, clamped to `1..=PICK_ROWS`, and
    /// re-seats the offset so the highlight is inside it. The renderer calls
    /// this each frame with the height it is about to draw.
    /// Test: `new_session_window_draws_the_highlight_on_a_short_terminal`,
    /// `new_session_window_scrolls_across_both_edges_at_every_height`.
    pub(crate) fn fit_window(&mut self, rows: usize) {
        self.window = rows.clamp(1, PICK_ROWS);
        self.settle_window();
    }

    /// Store the window start the highlight now needs (#11947).
    fn settle_window(&mut self) {
        let visible = self.visible();
        self.offset = self.window_start(&visible);
    }

    /// The overlay's visible target rows, at most the fitted window of them.
    ///
    /// Why: a host with forty registered projects would otherwise draw an
    /// overlay taller than the terminal. The window scrolls only once the
    /// selection passes the bottom, so a short registry never moves.
    /// What: the marked rows, in [`super::new_session_order::ordered_targets`]'
    /// order and narrowed by the filter (#7421), starting at whichever offset
    /// keeps the selection on screen. Each row is [`row_labels`]' short
    /// `owner/repo` form (#7406), never the stored URL or path.
    /// Test: `new_session_rows_window_keeps_the_selection_visible`,
    /// `new_session_rows_show_owner_repo_only`, `new_session_typing_filters_the_rows`.
    pub(crate) fn rows(&self) -> Vec<String> {
        let labels = row_labels(&self.targets);
        let visible = self.visible();
        visible
            .iter()
            .skip(self.window_start(&visible))
            .take(self.window)
            .map(|i| {
                let marker = if *i == self.selected { "▸" } else { " " };
                let label = labels.get(*i).map_or("", String::as_str);
                // #11822: every row says why it is offered.
                let reason = self.targets.get(*i).map_or("", |t| {
                    super::new_session_label::row_reason(t, self.cwd == Some(*i))
                });
                format!("{marker} {label}{reason}")
            })
            .collect()
    }

    /// Where the window sits in the list, when the list is longer than it
    /// (#7421).
    ///
    /// Why: the owner could not tell that rows existed past the eighth, so a
    /// project that scrolled out of the window simply looked absent.
    /// What: `Some("3–10 of 27")` — the one-based span the window draws and the
    /// filtered row count. `None` when everything fits, because a count that
    /// never changes is noise.
    /// Test: `new_session_position_indicator_reports_the_window`.
    pub(crate) fn position(&self) -> Option<String> {
        let visible = self.visible();
        // #11947: the fitted window, the same one `rows` draws.
        if visible.len() <= self.window {
            return None;
        }
        let start = self.window_start(&visible);
        let end = (start + self.window).min(visible.len());
        Some(format!("{}–{} of {}", start + 1, end, visible.len()))
    }

    /// Route one keystroke through whichever step is open.
    ///
    /// Why: Esc must cancel from EVERY step (#7395 requirement 4), so it is
    /// matched once, ahead of the per-step handlers, rather than repeated in
    /// each of them where one could be forgotten.
    /// What: the path entry takes over as soon as it is open; before that the
    /// keys move over the target list. #7421 gives Esc one job first — a
    /// non-empty filter is cleared, and only an Esc with nothing left to clear
    /// cancels the flow.
    /// #8587: an open name step takes every key first, Esc included, so Esc
    /// there returns to the list without clearing the filter.
    /// Test: `new_session_escape_cancels_from_both_steps`,
    /// `new_session_typing_filters_the_rows`,
    /// `new_session_name_escape_returns_to_the_list_intact`.
    pub(crate) fn apply(&mut self, input: Input) -> Step {
        if let Some(step) = super::new_session_name::route(&mut self.naming, input) {
            return step;
        }
        match input {
            // #7421: clear the filter before cancelling, so a mistyped filter
            // costs one key rather than the whole flow.
            Input::Escape if self.typed.is_none() && !self.filter.is_empty() => {
                self.filter.clear();
                Step::Redraw
            }
            Input::Escape => Step::Cancel,
            _ if self.typed.is_some() => self.apply_path(input),
            _ => self.apply_pick(input),
        }
    }

    /// Target-list keys: move or filter, then Enter to confirm or type a path.
    fn apply_pick(&mut self, input: Input) -> Step {
        let visible = self.visible();
        let cursor = self.cursor(&visible);
        let last = visible.len().saturating_sub(1);
        match input {
            Input::Up => self.move_within(&visible, cursor.saturating_sub(1)),
            Input::Down => self.move_within(&visible, (cursor + 1).min(last)),
            // #11947: a page is the window the overlay draws.
            Input::PageUp => self.move_within(&visible, cursor.saturating_sub(self.window)),
            Input::PageDown => self.move_within(&visible, (cursor + self.window).min(last)),
            Input::Home => self.move_within(&visible, 0),
            Input::End => self.move_within(&visible, last),
            // #7421: a printable key narrows the list rather than moving over
            // it, so `j`/`k` are no longer movement here — the arrows are.
            Input::Char(c) => {
                self.filter.push(c);
                self.keep_selection_visible();
                Step::Redraw
            }
            Input::Backspace => {
                if self.filter.pop().is_none() {
                    return Step::Ignore;
                }
                self.keep_selection_visible();
                Step::Redraw
            }
            Input::Enter => match self.targets.get(self.selected) {
                // #7887: the create call takes the project's DIRECTORY; the
                // stored `repo_url` is the row's identity, not its workspace.
                Some(Target::Registered {
                    name,
                    repo,
                    checkout,
                    ..
                }) => match request_for_registered(name, repo, checkout.as_deref()) {
                    Ok(request) => Step::Create(request),
                    Err(message) => Step::Reject(message),
                },
                Some(Target::Cwd(id)) => Step::Create(super::new_session_cwd::request_for_cwd(id)),
                Some(Target::Other) => self.confirm_escape_row(),
                None => Step::Ignore,
            },
            // #8587: Ctrl-N opens the name step, or refuses the row at keypress.
            Input::NameNew => {
                super::new_session_name::open(&mut self.naming, self.targets.get(self.selected))
            }
            _ => Step::Ignore,
        }
    }

    /// Enter on the escape row: free-text entry, or the typed-path step (#7488).
    ///
    /// Why: the filter box is already where the operator types a project's
    /// name, so a name the registry does NOT hold is the one keystroke sequence
    /// that used to lead nowhere — it emptied the list and left Enter meaning
    /// "open an empty path prompt and type it all again".
    /// What: a filter that still matches a registered row (or no filter at all)
    /// keeps the pre-#7488 behaviour and opens the typed-path entry. A filter
    /// matching nothing is handed to
    /// [`request_for_entry`](super::new_session_entry::request_for_entry): a
    /// clone URL, `owner/repo` or `domain/owner/repo` becomes a create request,
    /// and anything else is a [`Step::Reject`] the overlay shows inline, with
    /// the filter left intact so it can be corrected.
    /// Test: `new_session_entry_from_the_filter_creates_a_clone_request`,
    /// `new_session_entry_from_the_filter_rejects_malformed_text`.
    fn confirm_escape_row(&mut self) -> Step {
        let typed = self.filter.trim().to_string();
        if typed.is_empty() || self.filter_matches_a_registered_row() {
            self.typed = Some(String::new());
            return Step::Redraw;
        }
        match super::new_session_entry::request_for_entry(&typed, &self.targets) {
            Ok(request) => Step::Create(request),
            Err(message) => Step::Reject(message),
        }
    }

    /// True while the filter still leaves a registered project on screen.
    fn filter_matches_a_registered_row(&self) -> bool {
        self.visible().iter().any(|i| {
            matches!(
                self.targets.get(*i),
                Some(Target::Registered { .. } | Target::Cwd(_))
            )
        })
    }

    /// Move the highlight to a position within the filtered rows.
    fn move_within(&mut self, visible: &[usize], position: usize) -> Step {
        let step = match visible.get(position) {
            Some(index) => self.move_to(*index),
            None => Step::Ignore,
        };
        // #11947: keep the offset, so the next move scrolls from here.
        self.settle_window();
        step
    }

    /// Move the highlight, reporting whether anything changed.
    fn move_to(&mut self, index: usize) -> Step {
        if self.targets.is_empty() || index == self.selected {
            return Step::Ignore;
        }
        self.selected = index;
        Step::Redraw
    }

    /// Re-seat the highlight when the filter just hid the row it was on (#7421).
    fn keep_selection_visible(&mut self) {
        let visible = self.visible();
        if !visible.contains(&self.selected) {
            self.selected = visible.first().copied().unwrap_or(0);
        }
        // #11947: the filter changed the list the offset indexes into.
        self.settle_window();
    }

    /// Path-entry keys: edit the buffer, then Enter to resolve and confirm.
    ///
    /// #11822: a movement key closes the entry and moves over the list.
    /// Test: `new_session_cwd_arrow_keys_leave_the_path_entry_for_the_list`.
    fn apply_path(&mut self, input: Input) -> Step {
        let Some(typed) = self.typed.as_mut() else {
            return Step::Ignore;
        };
        match input {
            Input::Char(c) => {
                typed.push(c);
                Step::Redraw
            }
            Input::Backspace => {
                typed.pop();
                Step::Redraw
            }
            Input::Enter => match request_for_path(typed, &self.targets, self.resolve) {
                Ok(request) => Step::Create(request),
                Err(msg) => Step::Reject(msg),
            },
            // #11822: the entry has no list, so an arrow used to do nothing.
            // It closes the entry and moves over the list instead.
            Input::Up
            | Input::Down
            | Input::PageUp
            | Input::PageDown
            | Input::Home
            | Input::End => {
                self.typed = None;
                self.apply_pick(input);
                Step::Redraw
            }
            _ => Step::Ignore,
        }
    }
}

/// The create request for a registered row, or why it cannot be one (#7887).
///
/// Why: the picker used to hand the create call the row's stored `repo_url`,
/// which for a cloned project is a GitHub URL. Since ADR-0055 the daemon
/// clones nothing, so that URL was refused by the background provisioning job
/// one hop later, in a message naming neither this project nor where its
/// checkout belongs. Both confirm sites — Enter on the row here, and the typed
/// `owner/repo` reuse in [`super::new_session_entry::request_for_entry`] — ask
/// this ONE function, so they cannot disagree about what a registered row
/// creates.
/// What: `Ok` carrying the row's resolved local checkout as the create
/// argument, and no `register` leg — the project is already in the registry.
/// `Err` when `repo_url` names no project directory, and when the directory it
/// names is not on this host: that message names the expected path and the
/// `git clone` that would produce it, the stored URL masked by
/// `redact_stored_url` (#9285). There is deliberately no fall back to the
/// URL — the daemon would only refuse it again, later and less clearly.
/// Test: `new_session_confirming_a_registered_project_sends_its_local_checkout`,
/// `new_session_registered_project_without_a_checkout_names_the_clone_step`,
/// `new_session_entry_reuses_a_registered_project`,
/// `new_session_registered_row_without_a_directory_masks_the_stored_password_9285`,
/// `new_session_registered_row_without_a_checkout_masks_the_stored_password_9285`.
pub(crate) fn request_for_registered(
    name: &str,
    repo: &str,
    checkout: Option<&Path>,
) -> Result<NewSessionRequest, String> {
    let shown = redact_stored_url(repo);
    let Some(checkout) = checkout else {
        return Err(format!(
            "{name} is registered as {shown}, which names no project directory — \
             re-register it with the path of its checkout"
        ));
    };
    let path = checkout.display();
    if !checkout.is_dir() {
        // #9285: a masked URL is no runnable command, so only a clean one keeps it.
        if shown == repo {
            return Err(format!(
                "{name} has no checkout at {path} — clone it first: git clone {repo} {path}"
            ));
        }
        return Err(format!(
            "{name} has no checkout at {path} — clone it first from {shown} into {path}"
        ));
    }
    Ok(NewSessionRequest {
        register: None,
        repo: path.to_string(),
        label: name.to_string(),
        name_hint: None,
    })
}

/// Turn the operator's typed path into a create request.
///
/// Why (#7395 requirement 2): a path the registry already holds must NOT be
/// registered a second time — `register` is an unqualified upsert, so a
/// redundant call would replace the stored record's optional fields with the
/// two this flow can supply. Comparing against the targets already in hand
/// answers that without another round trip.
/// What: an empty buffer or a path that is not a GitHub-backed git checkout is
/// rejected with the reason. Otherwise the request carries the checkout's git
/// ROOT as `repo` (what the daemon needs to resolve `source_id` for a local
/// tree) and a `register` step only when neither the name nor the URL is
/// already a registered target.
/// Test: `new_session_unregistered_path_registers_before_creating`,
/// `new_session_known_path_skips_registration`,
/// `new_session_rejects_a_path_that_is_not_a_checkout`,
/// `new_session_rejects_an_empty_path`.
pub(crate) fn request_for_path(
    typed: &str,
    targets: &[Target],
    resolve: Resolver,
) -> Result<NewSessionRequest, String> {
    let trimmed = typed.trim();
    if trimmed.is_empty() {
        return Err("type the path, clone URL or owner/repo, then Enter".to_string());
    }
    let Some(id) = resolve(trimmed) else {
        // #7488: text that is not a checkout on this host may still name a
        // project to clone, so the same recogniser the filter entry uses gets
        // the second look — one implementation, two ways in.
        return super::new_session_entry::request_for_entry(trimmed, targets).map_err(|e| {
            // #7898: only text the recogniser REFUSED gets the generic wording.
            // A recognised project that is simply not cloned yet answers with
            // the `git clone` instruction, and overwriting that with "is not a
            // clone URL" would send the operator looking for a typo.
            if super::new_session_entry::parse_project_entry(trimmed).is_some() {
                return e;
            }
            format!(
                "{trimmed} is not a git checkout, a clone URL, or an \
                 owner/repo project"
            )
        });
    };
    let known = targets.iter().any(|t| match t {
        Target::Registered { name, repo, .. } => *name == id.name || *repo == id.repo_url,
        Target::Cwd(_) | Target::Other => false,
    });
    Ok(NewSessionRequest {
        register: (!known).then(|| NewProject {
            name: id.name.clone(),
            repo_url: id.repo_url,
        }),
        repo: id.root,
        label: id.name,
        name_hint: None,
    })
}

/// Resolve a typed path against the real checkout on disk.
///
/// Why: [`crate::commands::guided::derive_project`] is the SAME detector bare
/// `tm` and `tm session start` use to decide what counts as a GitHub-backed
/// project, so this flow cannot recognise a different set of checkouts than
/// they do.
/// What: `None` for a path that is not inside a git working tree, or whose
/// origin remote is not a parseable GitHub one. Otherwise the repo leaf as the
/// registry name, the canonical `https://github.com/<owner>/<repo>` URL, and
/// the working-tree root.
/// Test: exercised through the CLI; the branch it feeds is covered by
/// `new_session_unregistered_path_registers_before_creating` with a stub.
pub(crate) fn derive_identity(typed: &str) -> Option<ProjectIdentity> {
    let (source_id, _workspace, git_root) =
        crate::commands::guided::derive_project(Path::new(typed))?;
    let name = source_id.rsplit('/').next()?.to_string();
    Some(ProjectIdentity {
        name,
        repo_url: format!("https://github.com/{source_id}"),
        root: git_root.to_string_lossy().to_string(),
    })
}

/// Read the registered projects and build the flow's target list.
///
/// Why: `GET /api/v1/projects` is the authoritative registry — the same read
/// `tm project list` makes (#5994) and the same store the `project_register`
/// MCP tool writes. Asking it here is what keeps the TUI's project list from
/// being a third opinion.
/// What: every registry row becomes a [`Target::Registered`], with
/// [`Target::Other`] appended so an unregistered checkout is always reachable
/// even when the registry is empty. `sessions` is the list the `tm ls` TUI has
/// already fetched — it decides the order (#7421), so no second read is made
/// for it.
/// Test: the pure half is `new_session_targets_from_puts_the_path_escape_last`;
/// the read itself is the one `list_rows` already covers.
pub(crate) async fn fetch_targets(
    client: &reqwest::Client,
    url: &str,
    sessions: &[ManagedSessionSummary],
) -> anyhow::Result<Vec<Target>> {
    let projects = DaemonClient::with_client(client.clone(), url.to_string())
        .registry_list_projects(None)
        .await?;
    Ok(targets_from(&projects, sessions))
}

/// Pure half of [`fetch_targets`]: registry rows → targets, escape hatch last.
///
/// #7406: a row the operator must never be offered — a temp-directory or
/// scratchpad registration, a path that is gone, a directory that is not a
/// checkout — is dropped, through the shared
/// [`is_offerable_project`](crate::commands::projects::offerable::is_offerable_project)
/// predicate.
/// #7421: the surviving rows are ordered by
/// [`super::new_session_order::ordered_targets`] rather than left in the
/// registry's `HashMap` iteration order.
/// #7887: each row also carries the directory a session in it runs in, from
/// [`local_checkout_for`] — the registry has no such field, so this is where
/// that one answer is asked for.
/// Test: `new_session_targets_from_drops_a_scratchpad_registration`,
/// `new_session_registered_target_carries_its_local_checkout`,
/// `new_session_order_is_independent_of_registry_iteration_order`.
pub(crate) fn targets_from(
    projects: &[Project],
    sessions: &[ManagedSessionSummary],
) -> Vec<Target> {
    targets_from_with(projects, sessions, local_checkout_for)
}

/// [`targets_from`] with an explicit [`CheckoutOf`] (the test seam, #7887).
pub(crate) fn targets_from_with(
    projects: &[Project],
    sessions: &[ManagedSessionSummary],
    checkout_of: CheckoutOf,
) -> Vec<Target> {
    super::new_session_order::ordered_targets(projects, sessions, checkout_of)
}

/// Which target row the overlay should open on, given the list cursor (#7406).
///
/// Why: "start where I already am" is the whole of the owner's first
/// requirement, and the session under the cursor is the only thing that says
/// where that is.
/// What: the first target whose repo is the cursor session's — matched through
/// [`repo_url_matches`], so an `https` row and an `ssh` session agree, and
/// failing that against the session's `owner/repo` `source_id`. Falls back to
/// row 0 when there is no cursor session, or its project is not in the list.
/// Test: `new_session_preselects_the_cursor_sessions_project`,
/// `new_session_preselect_falls_back_to_the_first_row`.
pub(crate) fn preselect_index(
    targets: &[Target],
    session: Option<&ManagedSessionSummary>,
) -> usize {
    let Some(session) = session else { return 0 };
    targets
        .iter()
        .position(|t| is_session_project(t, session))
        .unwrap_or(0)
}

/// True when `target` is the project `session` runs in.
fn is_session_project(target: &Target, session: &ManagedSessionSummary) -> bool {
    let Target::Registered { repo, .. } = target else {
        return false;
    };
    repo_is_session_project(repo, session)
}

/// True when `session` runs in the project a registry row's `repo_url` names.
///
/// Why: #7421's ordering asks the same question [`preselect_index`] does — "is
/// this session's project THIS row" — so both route through one predicate
/// rather than each spelling the URL comparison out.
/// What: matches the session's `repo_url` through
/// [`repo_url_matches`] (so an `https` row and an `ssh`
/// session agree), and failing that the session's `owner/repo` `source_id`
/// against the row's parsed remote.
/// Test: `new_session_preselects_the_cursor_sessions_project`,
/// `new_session_order_puts_a_live_session_project_first`.
pub(crate) fn repo_is_session_project(repo: &str, session: &ManagedSessionSummary) -> bool {
    if let Some(url) = session.repo_url.as_deref()
        && !url.trim().is_empty()
        && repo_url_matches(url, repo)
    {
        return true;
    }
    let Some(source) = session.source_id.as_deref() else {
        return false;
    };
    parse_remote_url(repo).is_ok_and(|r| r.owner_repo().eq_ignore_ascii_case(source.trim()))
}

/// Perform a confirmed request against the real daemon.
///
/// Why: this is the only place the flow touches HTTP, and it routes both legs
/// through the entry points the CLI already has — no second registration and no
/// second spawn (#7395 requirement 2 and 3).
/// What: [`perform_with`] supplied with
/// [`crate::commands::projects::registry::register`] and
/// [`crate::commands::guided_launch::launch_new_session_and_attach`]. The
/// create call is the picker's launch-new call, unnamed and with the default
/// isolation, so the session lands exactly where `tm`'s own launch-new puts it.
/// #8587: the request's `name_hint` passes through, so a Ctrl-N name travels
/// the same wire key as the numbered picker's `n <name>`.
/// Test: the ordering and the arguments are
/// `new_session_unregistered_path_registers_before_creating` and
/// `new_session_confirming_a_registered_project_creates_without_registering`,
/// both against [`perform_with`].
pub(crate) async fn perform(
    client: &reqwest::Client,
    url: &str,
    request: NewSessionRequest,
) -> anyhow::Result<AttachOutcome> {
    perform_with(
        request,
        |project: NewProject| async move {
            crate::commands::projects::registry::register(
                &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
                // #8587: every optional field unset, as before.
                RegisterInput::new(project.name, project.repo_url),
            )
            .await
        },
        |repo: String, name_hint: Option<String>| async move {
            crate::commands::guided_launch::launch_new_session_and_attach(
                &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
                &repo,
                name_hint.as_deref(),
                LaunchIsolation::default(),
            )
            .await
        },
    )
    .await
}

/// Order the two legs of a confirmed request: register first, then create.
///
/// Why (#7395 requirement 2): a session cannot be created in a project the
/// daemon has never heard of, so the registration is not optional cleanup that
/// can follow — it must land first, and a failure there must stop the create
/// rather than leaving a session pointing at an unregistered project. Taking
/// both legs as arguments is what makes that ordering assertable with fakes.
/// What: runs `register` only when the request carries one, then `create` with
/// the request's `repo` and `name_hint` (#8587). Returns whatever the create call resolved, which the
/// caller reads for the #2678 terminal hand-off.
/// Test: `new_session_unregistered_path_registers_before_creating`,
/// `new_session_confirming_a_registered_project_creates_without_registering`,
/// `new_session_a_failed_registration_never_creates`,
/// `new_session_name_reaches_the_create_leg`.
pub(crate) async fn perform_with<R, RFut, C, CFut>(
    request: NewSessionRequest,
    register: R,
    create: C,
) -> anyhow::Result<AttachOutcome>
where
    R: FnOnce(NewProject) -> RFut,
    RFut: Future<Output = anyhow::Result<()>>,
    C: FnOnce(String, Option<String>) -> CFut,
    CFut: Future<Output = anyhow::Result<AttachOutcome>>,
{
    let NewSessionRequest {
        register: to_register,
        repo,
        label,
        name_hint,
    } = request;
    if let Some(project) = to_register {
        register(project)
            .await
            .with_context(|| format!("could not register project '{label}'"))?;
    }
    create(repo, name_hint).await
}
