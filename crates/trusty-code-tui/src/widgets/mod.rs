//! ratatui widgets that render [`crate::app::ReplApp`] state.
//!
//! Why: DOC-50 §3.1 groups the actual `Frame`-drawing functions under
//! `widgets/` (as distinct from [`crate::render`], whose functions take
//! plain strings and never see `ReplApp`) so "reads app state and draws a
//! `Rect`" has one obvious home. Each submodule here is a
//! behavior-preserving, generalized port of one tagent `repl/tui/*.rs` file
//! (see each submodule's doc comment for its specific source).
//!
//! What: [`scrollback`] (chat pane, from tagent's `chat.rs`),
//! [`input_composer`] (the prompt row, also from `chat.rs`), [`banner`]
//! (startup splash, from `banner.rs`), and [`status_line`] (the engine-
//! supplied statusline, new in this slice — tagent's `status.rs` equivalent
//! is NOT ported, since it hardcodes an OpenRouter cost formula the shared
//! crate must never contain; see DOC-50 §3.2 and Q9). [`tool_card`] renders
//! one tool call and its result as a scrollback card (#4596), and
//! [`permission_prompt`] renders the modal prompt a suspended tool call
//! raises (#3422). [`turn_rows`] draws the folded tool groups, the live row
//! and the message queue from the turn view-model (#12453 I2).
//!
//! # Spec References
//! - [`SPEC-TTUI-03~draft`](docs/specs/DOC-50-tcode-tui-claude-code-clone.md#SPEC-TTUI-03~draft) — §3.1 module layout (`widgets/`).
//! - [`SPEC-TTUI-05~draft`](docs/specs/DOC-50-tcode-tui-claude-code-clone.md#SPEC-TTUI-05~draft) — Slice 4 deliverable (§5, Slice 4).

pub mod banner;
pub mod input_composer;
pub mod permission_prompt;
pub mod scrollback;
pub mod status_line;
pub mod tool_card;
// #12453 (I2): folded tool groups, the live row and the message queue.
pub mod turn_rows;
