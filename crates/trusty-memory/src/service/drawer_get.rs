//! `MemoryService::get_drawer` — read one drawer by id (#13438).
//!
//! Why: the only per-id read was `memory_list`, which pages the in-memory
//! table and stops at its `limit`, so a forget could not be checked by reading
//! the drawer back. Folded as the socket method `memory.drawer_get`; it is not
//! an MCP tool, so no model sees a new tool.
//! What: [`MemoryService::get_drawer`] answers a [`DrawerLookup`]. An id absent
//! from a palace that opened is `found: false`, a successful answer. Every
//! other failure — an unparsable id, a palace that is absent or cannot open, a
//! row that cannot be read — is an error, never `found: false`.
//! Test: `service/drawer_get_tests.rs`; the socket route in
//! `transport::uds_tests` (`rpc_drawer_get_*`).

use serde::Serialize;
use serde_json::Value;

use super::core::MemoryService;
use super::types::{ServiceError, ServiceResult};

/// What `memory.drawer_get` answers (#13438).
///
/// `found` is always present. `drawer` is the drawer's fields when `found` is
/// `true`, and `null` when it is `false`.
#[derive(Debug, Clone, Serialize)]
pub struct DrawerLookup {
    /// The palace id the caller sent.
    pub palace_id: String,
    /// The drawer id, as parsed.
    pub drawer_id: String,
    /// Whether the opened palace holds this drawer.
    pub found: bool,
    /// The drawer's fields, `null` when not found.
    pub drawer: Option<Value>,
}

impl MemoryService {
    /// Read drawer `drawer_id` from palace `palace_id`.
    ///
    /// Why: see the module doc.
    /// What: stub until the implementation commit.
    /// Test: `a_stored_drawer_is_found_with_its_fields`,
    /// `a_forgotten_drawer_is_not_found_and_its_deletion_is_recorded`,
    /// `an_unparsable_drawer_id_is_an_error_not_a_miss`,
    /// `an_absent_palace_is_an_error_not_a_miss`.
    pub async fn get_drawer(
        &self,
        palace_id: &str,
        drawer_id: &str,
    ) -> ServiceResult<DrawerLookup> {
        // #13438: red-first stub; the implementation commit replaces it.
        let _ = (&self.state, palace_id, drawer_id);
        Err(ServiceError::internal("memory.drawer_get: not implemented"))
    }
}
