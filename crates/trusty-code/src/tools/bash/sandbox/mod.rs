//! Write-confined variant of the `bash` tool (#13775).
//!
//! What: a stub. It runs the plain, unconfined tool so that the tests in
//! `bash::sandbox::tests` compile and fail; the sandbox comes next.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use super::BashTool;
use crate::tools::traits::{ServiceTier, ToolExecutor, ToolResult};

/// Why a sandboxed command could not be confined.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// The platform has no sandbox, or it refused this policy.
    #[error("{0}")]
    Unavailable(String),
}

/// Stub: runs commands unconfined.
pub struct SandboxedBashTool {
    tool: BashTool,
    temp: PathBuf,
}

impl SandboxedBashTool {
    /// Stub: checks nothing.
    pub fn new(work_root: &Path, default_timeout: Duration) -> Result<Self, SandboxError> {
        Ok(Self {
            tool: BashTool::new(Some(work_root.to_path_buf()), default_timeout),
            temp: std::env::temp_dir(),
        })
    }

    /// Stub: the shared system temp directory.
    pub fn temp_dir(&self) -> &Path {
        &self.temp
    }
}

#[async_trait]
impl ToolExecutor for SandboxedBashTool {
    fn name(&self) -> &str {
        self.tool.name()
    }

    fn schema(&self) -> Value {
        self.tool.schema()
    }

    fn restricted_tiers(&self) -> &[ServiceTier] {
        self.tool.restricted_tiers()
    }

    async fn execute(&self, args: Value) -> ToolResult {
        self.tool.execute(args).await
    }
}
