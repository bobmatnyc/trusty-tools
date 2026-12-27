//! A micro coder delegated by a normal-mode PM (#14138).
//!
//! Why: the PM keeps its normal prompt and tools, while the coder it delegates
//! to runs as a solo micro run does: micro's prompt and one sandboxed `bash`.
//! Both run in one session and one process, so events, the cancel flag and
//! accounting are the ones every delegation already shares.
//! What: [`parse_request`] turns `task.run`'s `coder_mode` into
//! `TaskRunParams::micro_coder`, refusing what cannot work before a session
//! starts. [`harness`] gives the engineer runner a [`MicroCoder`], which
//! prepares each delegation with `micro::prepare`, the same code a solo micro
//! run uses. Where that refuses (no Landlock ABI 3, no sandbox backend, an
//! agent without `bash`), the delegation fails and the PM gets the reason.
//! Test: `task::micro_delegate_tests`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

use super::micro::{self, MicroError};
use super::micro_root;
use crate::agents::AgentConfig;
use crate::binding::ProjectBinding;
use crate::mode::HarnessMode;
use crate::runner::{CoderHarness, CoderRun};
use crate::task::TaskRunParams;

/// Read `task.run`'s `coder_mode`: `true` asks for a micro coder.
///
/// Why: a run that asks for a micro coder must never get another kind, so
/// every value but `micro`, and every run that cannot delegate, is refused.
/// What: `None` is `false`. `micro` needs a delegating run (`solo` is
/// `false`) and a project that micro mode accepts.
/// Test: `task::micro_delegate_tests::task_run_refuses_a_coder_mode_it_cannot_honour`.
pub(super) fn parse_request(
    coder_mode: Option<&str>,
    solo: bool,
    binding: &ProjectBinding,
) -> Result<bool, String> {
    let Some(raw) = coder_mode else {
        return Ok(false);
    };
    if HarnessMode::parse_lenient(raw) != Some(HarnessMode::Micro) {
        return Err(format!("coder_mode `{raw}` is not supported; use `micro`"));
    }
    if solo {
        return Err("coder_mode `micro` needs a run that delegates".to_string());
    }
    let root = binding
        .root()
        .ok_or_else(|| MicroError::NoProject.to_string())?;
    micro_root::check(root).map_err(|e| e.to_string())?;
    Ok(true)
}

/// The coder harness of this run, `None` unless it asked for a micro coder.
///
/// Test: `task::micro_delegate_tests::a_pm_delegates_to_a_micro_coder_with_bash_only`.
pub(super) fn harness(params: &TaskRunParams, work_root: &Path) -> Option<Arc<dyn CoderHarness>> {
    params.micro_coder.then(|| {
        Arc::new(MicroCoder {
            work_root: work_root.to_path_buf(),
            deadline_secs: params.deadline_secs,
        }) as Arc<dyn CoderHarness>
    })
}

/// Prepares one micro coder per delegation in the run's project.
struct MicroCoder {
    work_root: PathBuf,
    deadline_secs: Option<u64>,
}

#[async_trait]
impl CoderHarness for MicroCoder {
    fn mode(&self) -> HarnessMode {
        HarnessMode::Micro
    }

    /// A fresh sandbox, temp directory and drop file for this delegation.
    async fn prepare(&self, agent: &AgentConfig) -> Result<CoderRun, String> {
        let run = micro::prepare(&self.work_root, agent, self.deadline_secs)
            .await
            .map_err(|e| e.to_string())?;
        Ok(CoderRun {
            prompt: run.prompt,
            tools: run.tools,
            drop_file: Some(run.drop_file),
        })
    }
}
