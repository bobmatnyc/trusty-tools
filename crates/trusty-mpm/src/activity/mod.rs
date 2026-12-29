//! Activity monitoring subsystem.
//!
//! Why: the operator dashboard and circuit-breaker logic need a real-time view
//! of what each managed session is doing (working, idle, blocked, errored) at
//! a price that scales with session count. This module provides that view with
//! content-hash caching to minimise LLM token spend.
//! What: re-exports the public types from `cache`, `monitor`, and `classifier`
//! so callers import from one stable path. #4427 split the production
//! inference-adapter-backed classifier out of `monitor` into its own module;
//! [`OpenRouterClassifier`] is re-exported here so that move is invisible to
//! callers importing from `crate::activity`.
//! #14600: `rules`, `prompt` and `screen` hold the supervisor sweep's fixed
//! rules, which call no model and share nothing with `monitor`.
//! Test: each sub-module carries its own unit tests; the integration path is
//! exercised by the monitor tests against a `MockClassifier`.
//!
//! [`OpenRouterClassifier`]: crate::control::OpenRouterClassifier

pub mod cache;
pub mod classifier;
mod dialog;
pub mod monitor;
// #14600: the supervisor sweep's fixed rules; no model.
mod prompt;
pub mod rules;
mod screen;

pub use cache::{ActivityCache, ActivityState, ActivityVerdict, CheckMetrics, CostTally};
pub use classifier::OpenRouterClassifier;
pub use monitor::{ActivityCheckResult, ActivityError, ActivityMonitor, LlmClassifier};
pub use prompt::QUESTION_MAX_CHARS;
pub use rules::{ScreenVerdict, classify_screen};
