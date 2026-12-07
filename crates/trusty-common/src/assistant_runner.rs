//! Shared envelope for clients that route an assistant ask through the host runner.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Absolute path to the host runner's private Unix socket.
pub const SOCKET_ENV: &str = "TA_RUNNER_SOCKET";

/// A present but unusable setting is an error, never permission to start a legacy worker.
pub fn configured_socket(data_dir: &std::path::Path) -> std::io::Result<Option<PathBuf>> {
    let Some(raw) = std::env::var_os(SOCKET_ENV) else {
        return match std::fs::symlink_metadata(data_dir.join("runner.enabled")) {
            Ok(marker) if marker.is_file() => Ok(Some(data_dir.join("runner.sock"))),
            Ok(_) => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "runner.enabled must be a regular file",
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        };
    };
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "TA_RUNNER_SOCKET must be an absolute socket path",
        ));
    }
    Ok(Some(path))
}

/// A request for one assistant. The inner request carries the originating channel's authority.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequest<T> {
    /// Assistant instance selected by the caller.
    pub assistant: String,
    /// The unmodified versioned ask protocol.
    pub request: T,
    /// Stable id for durable submissions. Omitted for cancel-on-disconnect chat turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Originating job for delegated work when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_job_id: Option<String>,
}
