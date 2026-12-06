//! Write-only rooms: rooms no read path surfaces or derives knowledge from.
//!
//! Why (#9389): the `prompts` room holds raw user prompts kept for audit with an
//! `expires_at`. Serving them back through recall, folding them into a dream
//! consolidation, or extracting KG triples from them would feed an agent its
//! own past prompts as if they were curated memory. Architect ruling: a
//! hard-coded constant, not a palace setting.
//! What: [`EXCLUDED_ROOMS`], the label predicate [`is_excluded_room_label`], and
//! [`ExcludedRoomIds`], which projects the labels onto the room ids a drawer
//! carries. Writes are untouched; `memory_list` and `memory_forget` stay able
//! to see these drawers, because they are the audit and removal verbs.
//! Test: `excluded_ids_cover_the_registry_and_the_deterministic_ids`,
//! `an_unreadable_room_registry_excludes_every_room`; the per-path tests in
//! `tools::tests::prompts_room_tests` and `engine::dream::prompts_room_tests`.

use crate::engine::palace::RoomType;
use crate::engine::room_identity::{
    DEFAULT_WING_ID, canonical_room_key, mint_room_id, room_to_uuid,
};
use crate::engine::store::kg::{KgError, KnowledgeGraph};
use crate::engine::store::rooms::RoomRecord;
use std::collections::HashSet;
use uuid::Uuid;

/// Rooms that accept writes but are never read back into an agent's context.
///
/// Why: #9389 — `prompts` stores raw prompts for audit only.
/// What: lowercase room labels, compared case-insensitively.
/// Test: `is_excluded_room_label_ignores_case_and_padding`.
pub const EXCLUDED_ROOMS: &[&str] = &["prompts"];

/// Whether `label` names a room in [`EXCLUDED_ROOMS`].
///
/// Test: `is_excluded_room_label_ignores_case_and_padding`.
pub(crate) fn is_excluded_room_label(label: &str) -> bool {
    let normalized = label.trim().to_lowercase();
    EXCLUDED_ROOMS.contains(&normalized.as_str())
}

/// The room ids of every excluded room in one palace.
///
/// Why: a drawer stores only `room_id`, and the same label mints a different id
/// in each wing (ADR-0027), so the labels must be resolved through the palace's
/// room registry before they can filter anything.
/// What: `Ids` holds the registry rows whose label is excluded, plus the legacy
/// fold and the default-wing minted id of each label, which a write produces
/// when the registry is unwritable. `Unresolved` means the registry could not
/// be read; it excludes every room, so a failure never serves an excluded
/// drawer (fail closed, as `RecallScope::Wing` does).
/// Test: `excluded_ids_cover_the_registry_and_the_deterministic_ids`,
/// `an_unreadable_room_registry_excludes_every_room`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExcludedRoomIds {
    Ids(HashSet<Uuid>),
    Unresolved,
}

impl ExcludedRoomIds {
    /// Resolve the excluded rooms of the palace that owns `kg`.
    ///
    /// A redb read; call it before taking a drawer or closet guard.
    pub(crate) fn resolve(kg: &KnowledgeGraph) -> Self {
        Self::from_listing(kg.store().list_rooms())
    }

    /// Build the set from a room-registry listing.
    ///
    /// Why: separating the read from the projection lets the error arm be
    /// tested without corrupting a redb file.
    pub(crate) fn from_listing(listing: Result<Vec<(Uuid, RoomRecord)>, KgError>) -> Self {
        let rooms = match listing {
            Ok(rooms) => rooms,
            Err(e) => {
                tracing::warn!("room registry unreadable, excluding every room (#9389): {e:#}");
                return Self::Unresolved;
            }
        };
        let mut ids: HashSet<Uuid> = EXCLUDED_ROOMS
            .iter()
            .flat_map(|label| {
                [
                    room_to_uuid(&RoomType::parse(label)),
                    mint_room_id(&canonical_room_key(DEFAULT_WING_ID, label)),
                ]
            })
            .collect();
        ids.extend(
            rooms
                .into_iter()
                .filter(|(_, record)| is_excluded_room_label(&record.label))
                .map(|(id, _)| id),
        );
        Self::Ids(ids)
    }

    /// Whether a drawer in `room_id` must be left out of a read.
    pub(crate) fn contains(&self, room_id: Uuid) -> bool {
        match self {
            Self::Ids(ids) => ids.contains(&room_id),
            Self::Unresolved => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(label: &str, wing: Uuid) -> RoomRecord {
        let mut r = RoomRecord::new(&RoomType::parse(label), 0, true);
        r.label = label.to_string();
        r.wing_id = *wing.as_bytes();
        r
    }

    #[test]
    fn is_excluded_room_label_ignores_case_and_padding() {
        assert!(is_excluded_room_label("prompts"));
        assert!(is_excluded_room_label(" Prompts "));
        assert!(!is_excluded_room_label("prompt"));
        assert!(!is_excluded_room_label("Backend"));
    }

    #[test]
    fn excluded_ids_cover_the_registry_and_the_deterministic_ids() {
        let other_wing = Uuid::from_u128(7);
        let wing_prompts = Uuid::from_u128(1);
        let backend = Uuid::from_u128(2);
        let excluded = ExcludedRoomIds::from_listing(Ok(vec![
            (wing_prompts, record("Prompts", other_wing)),
            (backend, record("Backend", DEFAULT_WING_ID)),
        ]));
        assert!(excluded.contains(wing_prompts), "a registered prompts room");
        assert!(
            !excluded.contains(backend),
            "an ordinary room stays readable"
        );
        let fold = room_to_uuid(&RoomType::parse("prompts"));
        let minted = mint_room_id(&canonical_room_key(DEFAULT_WING_ID, "prompts"));
        assert!(excluded.contains(fold), "the legacy fold id");
        assert!(excluded.contains(minted), "the default-wing minted id");
    }

    /// #9389 error arm: an unreadable registry must not fail open.
    #[test]
    fn an_unreadable_room_registry_excludes_every_room() {
        let err = KgError::from_internal(anyhow::anyhow!("redb read failed"));
        let excluded = ExcludedRoomIds::from_listing(Err(err));
        assert_eq!(excluded, ExcludedRoomIds::Unresolved);
        assert!(excluded.contains(Uuid::new_v4()));
    }
}
