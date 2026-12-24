//! The Savings view of `tm tui` (#11038): stubs for the red tests.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::{Frame, layout::Rect, text::Line};
use tokio::sync::mpsc;

use crate::core::savings_trend::SavingsTrend;
use crate::tui::architect::Fetch;

/// One fetch's result, sent from its task to the UI loop.
pub type SavingsUpdate = Result<SavingsTrend, String>;

/// What the Savings view shows.
#[derive(Debug, Clone)]
pub struct SavingsView {
    /// The last answer, or why there is none.
    pub trend: Fetch<SavingsTrend>,
}

impl Default for SavingsView {
    fn default() -> Self {
        Self {
            trend: Fetch::Waiting,
        }
    }
}

impl SavingsView {
    /// Stub: starts nothing.
    pub fn refresh(
        &mut self,
        _now: Instant,
        _socket: Option<PathBuf>,
        _tx: &mpsc::Sender<SavingsUpdate>,
        _deadline: Duration,
    ) {
    }

    /// Record one result.
    pub fn apply(&mut self, update: SavingsUpdate) {
        self.trend = update.map_or_else(Fetch::Failed, Fetch::Ready);
    }
}

/// Stub: never an answer.
pub async fn fetch_trend(_socket: Option<&Path>, _deadline: Duration) -> SavingsUpdate {
    Err("not built".to_string())
}

/// Stub: draws nothing.
pub fn render(_frame: &mut Frame, _area: Rect, _view: &SavingsView) {}

/// Stub: no text.
pub fn savings_lines(
    _trend: &Fetch<SavingsTrend>,
    _width: usize,
    _height: usize,
) -> Vec<Line<'static>> {
    Vec::new()
}
