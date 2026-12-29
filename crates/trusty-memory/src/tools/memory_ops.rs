//! Memory-tool handlers for the trusty-memory MCP surface.
//!
//! Why: the `memory_*` write/list/forget handlers (remember/note/list/forget/
//! send_message) form one cohesive group split out of the former monolithic
//! `tools.rs` (issue #607). The recall family left for
//! [`super::recall_ops`] when this file crossed the 500-SLOC production cap
//! (owner ruling 2026-09-14).
//! What: per-tool `pub(crate) async fn handle_*` functions moved verbatim;
//! visibility widened to `pub(crate)` so the dispatcher (in `tools::mod`) and
//! the test module can reach them.
//! Test: `dispatch_remember_then_recall`, `dispatch_note_*`,
//! `dispatch_memory_list_*` in `tools::tests`.

use crate::attribution::{CreatorInfo, CreatorSource, MCP_CLIENT_NAME};
use crate::engine::excluded_rooms::room_ids_named;
use crate::engine::maintenance_log::DeletionCaller;
use crate::engine::palace::RoomType;
use crate::engine::retrieval::{RecallScope, RememberOptions, list_drawers_in_wing};
use crate::{ActivitySource, AppState, DaemonEvent, DaemonReadiness};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use uuid::Uuid;

use super::bm25::bm25_delete_document;
use super::helpers::{
    WriteDrawerParams, apply_tier_c, attach_mcp_attribution, begin_budgeted_write, blocklist_gate,
    content_gate, dedup_gate, dedup_gate_applies, mcp_remember_opts, open_palace_handle,
    open_palace_handle_within, parse_tags, resolve_aliased_str_arg, resolve_palace, resolve_tier_c,
    resolve_type_arg, resolve_verify_arg, room_label, skipped_envelope, write_drawer,
};
// #6318: the read tools below fall back to a palace index; the write tools in
// this file keep `resolve_palace`'s error.
use super::palace_index::{PalaceScope, resolve_palace_or_index};
// `memory_list` takes the same `room`/`wing` scope the recall tools do
// (ADR-0027 D4.1), so it borrows the resolver rather than re-spelling it.
use super::recall_ops::recall_scope;
use super::recall_projection::drawer_row;
use super::wing_ops::resolve_wing_arg;

pub(crate) async fn handle_memory_remember(state: &AppState, args: Value) -> Result<Value> {
    // Issue #1970: writes no longer hard-block on embedder readiness. The
    // text/KG/BM25 path below never touches the embedder; when the daemon
    // is still `Warming`, `defer_embedding` tells `write_drawer` to
    // background the embed + vector-store upsert instead of blocking this
    // call behind a 30-120s ONNX/CoreML cold compile (mirrors trusty-search's
    // lexical-first, vector-later staged pipeline).
    let defer_embedding = state.readiness() == DaemonReadiness::Warming;
    let palace = resolve_palace(state, &args, "memory_remember")?;
    let palace = palace.as_str();
    // #9746: `content` is an alias of `text`.
    let raw_text =
        resolve_aliased_str_arg(&args, "memory_remember", "text", "content")?.to_string();
    // #9144: parse the optional drawer `type` before every content gate, so a
    // gate's "skipped" success envelope can never mask a bad type.
    let classify_as = resolve_type_arg(&args, "memory_remember")?;
    // #9390: same rule for `verify` — a refusal must not hide behind a gate.
    let verify = resolve_verify_arg(&args, "memory_remember")?;
    // #10643: resolve the slot before any gate — a bad `expires_at` must not
    // hide behind a "skipped" envelope, and the dedup gate keys on the result.
    let admission = resolve_tier_c(&args, "memory_remember")?;

    // Issue #2442: `force` must be parsed BEFORE any content-quality gate
    // runs so it can bypass every one of them uniformly — it is an explicit
    // operator override ("app-managed writers need deterministic storage"),
    // not just a dedup-window bypass. Previously `force` was parsed after
    // `blocklist_gate`/`content_gate` had already run unconditionally, so
    // `force = true` writes of blocklisted or short standalone content were
    // still silently dropped, contradicting the tool schema's documented
    // "bypass all content-quality gates" contract.
    // Issue #2520 (two-tier force): `force` now bypasses QUALITY gates only
    // (this gate, the blocklist gate below, dedup, and the short-content
    // check). The SECRET gate inside the deep `FilterConfig`/`check_secret`
    // pass always runs — even under `force` — unless the caller ALSO sets
    // the separate `allow_secret_like` opt-in, a deliberate override for
    // callers that genuinely need to persist secret-shaped content.
    let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
    let allow_secret_like = args
        .get("allow_secret_like")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Issue #220: blocklist gate — silently drop content matching
    // known low-value auto-capture patterns (e.g. `Tool use: Bash`,
    // `Claude Code session ended: …`). Logged at debug so operators
    // can audit when investigating missing writes. Issue #2442: `force`
    // bypasses this gate, matching the other content-quality gates below.
    if !force && let Some(pattern) = blocklist_gate(&raw_text) {
        // Issue #1481: name the matched pattern so callers can see exactly
        // what tripped the gate instead of an opaque "blocked pattern".
        let reason = format!("content gate: skipped (blocked pattern: {pattern:?})");
        tracing::debug!(palace = %palace, pattern = %pattern, "{reason}");
        return Ok(skipped_envelope(palace, &reason));
    }
    // Issue #215: content gate — drop very short standalone content
    // unless the caller supplied a `context` wrapper or `force = true`
    // (issue #2442). When skipped, return a success envelope with an
    // explanatory status so the caller can see the write was a no-op
    // without having to parse a custom error shape.
    let ctx = args.get("context").and_then(|v| v.as_str());
    let text = match content_gate(&raw_text, ctx, force) {
        Some(t) => t,
        None => {
            return Ok(skipped_envelope(
                palace,
                "content gate: skipped (short prompt, no context)",
            ));
        }
    };
    // ADR-0027 T3: one room parser for every transport (`RoomType::parse`).
    let room = args
        .get("room")
        .and_then(|v| v.as_str())
        .map(RoomType::parse)
        .unwrap_or(RoomType::General);
    let mut tags = parse_tags(&args);
    // Submission-logging Part B: attach `creator:*` attribution so every
    // MCP-origin drawer carries the writer identity (client =
    // `trusty-memory-mcp`, source = `mcp`, version, and caller-supplied
    // cwd/workstream when the request carried them — DOC-53 §4.3 critical
    // fix: NEVER this shared daemon's own env/cwd, see
    // `helpers::attach_mcp_attribution`'s doc comment). Issue #202: also
    // project a bare-UUID session tag (when present in the caller's tags)
    // into the reserved `creator:session=<first-8>` slot so the activity
    // panel can surface it without inspecting every tag.
    attach_mcp_attribution(&mut tags, &args);

    // Issue #230: serialise the dedup-check + write sequence per-palace
    // so two concurrent identical writes can't both pass the gate. The
    // lock is scoped to the palace id — writes to different palaces
    // still run in parallel. The guard is held across the gate check
    // and the `write_drawer` call so the redb write inside
    // `remember_with_options` happens with the gate snapshot still
    // visible to subsequent waiters.
    // Issue #906: bound the acquisition so a stuck embedder on a prior writer
    // does not cascade an indefinite queue of callers waiting for this lock.
    // Issue #4002: that bound and the open-queue bound below used to be
    // independent windows, so a caller that exhausted both waited their SUM.
    // `begin_budgeted_write` stamps one budget here and every later leg spends
    // its remainder.
    let write_lock = state.palace_write_lock(palace);
    let (_write_guard, budget) =
        begin_budgeted_write(state, &write_lock, palace, "memory_remember").await?;

    // Issue #220: rolling dedup window — skip when a near-duplicate
    // landed in the same palace within the last 5 minutes. The
    // `force=true` operator override bypasses the gate so
    // intentional re-writes are not silently dropped.
    // #10643: an admitted Tier C slot rewrite replaces its occupant instead.
    if dedup_gate_applies(&admission, force) {
        let handle = open_palace_handle_within(state, palace, budget)?;
        if dedup_gate(&handle, &text) {
            tracing::debug!(
                palace = %palace,
                "content gate: skipped (duplicate within window)",
            );
            return Ok(skipped_envelope(
                palace,
                "content gate: skipped (duplicate within window)",
            ));
        }
    }
    let room_label_for_kg = room_label(&room);
    // ADR-0027 T9: optional wing scope. Absent (the overwhelmingly common
    // case) means the palace's default wing, which is byte-identical to the
    // pre-wing write path. Present means this room belongs to that wing, so
    // `engineer`/`Planning` and `pm`/`Planning` are two different rooms.
    // Without this the write path could never reach a non-default wing and
    // wing-scoped recall would be permanently empty outside the default.
    let wing_handle = open_palace_handle_within(state, palace, budget)?;
    let wing_id = resolve_wing_arg(&wing_handle, &args, "memory_remember")?;
    // #4886: ADR-0028 D3/D4. `fact_key` is what makes this a Tier C write; a
    // slot that fails admission degrades to an ordinary drawer, and the
    // envelope below reports which tier the write actually landed in.
    // `admission` was resolved before the gates (#10643).
    let mut opts = RememberOptions {
        wing_id,
        // #9144: an explicit type beats the heuristic classifier; `None` keeps it.
        classify_as,
        ..mcp_remember_opts(force, defer_embedding, allow_secret_like)
    };
    let (tier, refusal) = apply_tier_c(&admission, verify, &mut opts);
    let drawer_id = write_drawer(
        state,
        WriteDrawerParams {
            palace_id: palace,
            content: text,
            tags,
            room,
            importance: 0.5,
            opts,
            room_label_for_kg,
            budget,
        },
    )
    .await?;
    let mut out = json!({
        "drawer_id": drawer_id.to_string(),
        "palace": palace,
        "status": "stored",
        "tier": tier,
    });
    if let Some(reason) = refusal {
        out["tier_c_refused"] = json!(reason);
    }
    Ok(out)
}

pub(crate) async fn handle_memory_note(state: &AppState, args: Value) -> Result<Value> {
    // Issue #1970: same non-blocking write posture as memory_remember — see
    // that handler's comment for the rationale.
    let defer_embedding = state.readiness() == DaemonReadiness::Warming;
    // Issue #61: curated short-fact shortcut. Bypasses the token
    // threshold (so "User prefers snake_case" is accepted) but still
    // applies noise-pattern rejects so the tool can't be used to
    // smuggle in auto-capture garbage. Pinned `DrawerType::UserFact`
    // and `importance = 1.0` so the entry surfaces in L1 essentials.
    let palace = resolve_palace(state, &args, "memory_note")?;
    let palace = palace.as_str();
    // #9746: `text` is an alias of `content`.
    let raw_content = resolve_aliased_str_arg(&args, "memory_note", "content", "text")?.to_string();
    // #9390: refuse a bad `verify` before any content gate can skip the write.
    let verify = resolve_verify_arg(&args, "memory_note")?;
    // #10643: same ordering as `memory_remember` — slot resolution precedes
    // every gate.
    let admission = resolve_tier_c(&args, "memory_note")?;
    // Issue #220: blocklist gate — silently drop content matching
    // known low-value auto-capture patterns. Same filter as
    // `memory_remember` so the gate is uniform across the write
    // surface.
    if let Some(pattern) = blocklist_gate(&raw_content) {
        // Issue #1481: name the matched pattern (see memory_remember).
        let reason = format!("content gate: skipped (blocked pattern: {pattern:?})");
        tracing::debug!(palace = %palace, pattern = %pattern, "{reason}");
        return Ok(skipped_envelope(palace, &reason));
    }
    // Issue #215: same content gate as `memory_remember`. A `context`
    // arg can be passed to wrap a one-word answer; otherwise short
    // standalone content is silently dropped with an explanatory
    // status envelope.
    let ctx = args.get("context").and_then(|v| v.as_str());
    // memory_note has no `force` arg (see the dedup-gate comment above), so
    // the content gate always runs with `force = false`.
    let content = match content_gate(&raw_content, ctx, false) {
        Some(c) => c,
        None => {
            return Ok(skipped_envelope(
                palace,
                "content gate: skipped (short prompt, no context)",
            ));
        }
    };
    let mut tags = parse_tags(&args);
    // Submission-logging Part B: same attribution as memory_remember
    // (caller-supplied cwd/workstream, never the daemon's own — DOC-53
    // §4.3). Issue #202: project a bare-UUID session tag (when present)
    // into the reserved `creator:session=<first-8>` slot.
    attach_mcp_attribution(&mut tags, &args);
    // Issue #230: serialise the dedup-check + write sequence per-palace
    // so two concurrent identical writes can't both pass the gate. The
    // lock is scoped to the palace id — writes to different palaces
    // still run in parallel. Held across the gate check and the
    // `write_drawer` call so the redb write inside
    // `remember_with_options` is visible to subsequent waiters before
    // they snapshot.
    // Issue #906: bound the acquisition to prevent cascading hangs.
    // Issue #4002: one budget spans this leg and the open-queue leg below.
    let write_lock = state.palace_write_lock(palace);
    let (_write_guard, budget) =
        begin_budgeted_write(state, &write_lock, palace, "memory_note").await?;
    // Issue #220: rolling dedup window — same gate as
    // `memory_remember`. `memory_note` has no `force` arg, so the
    // gate is unconditional: curated short-fact writes that happen
    // to duplicate an existing recent note are still skipped.
    // #10643: except an admitted Tier C slot rewrite, which replaces its
    // occupant.
    if dedup_gate_applies(&admission, false) {
        let handle = open_palace_handle_within(state, palace, budget)?;
        if dedup_gate(&handle, &content) {
            tracing::debug!(
                palace = %palace,
                "content gate: skipped (duplicate within window)",
            );
            return Ok(skipped_envelope(
                palace,
                "content gate: skipped (duplicate within window)",
            ));
        }
    }
    // ADR-0027 T5 (#4804): the pin to `General` is lifted. `memory_note` takes
    // the same optional `room` as `memory_remember`, through the same single
    // parser (`RoomType::parse`, ADR-0027 D4.1), and still defaults to
    // `General` — so a caller that passes nothing is unaffected.
    let room = args
        .get("room")
        .and_then(|v| v.as_str())
        .map(RoomType::parse)
        .unwrap_or(RoomType::General);
    // Mirror the resolved room for the KG extractor so the auto-extracted
    // triples carry the same room label as the drawer.
    let room_label_for_kg = room_label(&room);
    // note() preset skips the token threshold; we keep the default
    // filter for noise patterns. No MCP-stricter min_tokens override
    // is needed because `enforce_min_tokens = false`.
    // #4886: same Tier C surface as `memory_remember`. `memory_note` is the
    // more likely home for a current fact — it is the short, curated, pinned
    // `importance = 1.0` path, which is exactly the privilege ADR-0028 §C5
    // measured at 8.25x median injection lift and D4 requires be paired with a
    // retirement condition. `admission` was resolved before the gates (#10643).
    let mut opts = RememberOptions {
        defer_embedding,
        ..RememberOptions::note()
    };
    let (tier, refusal) = apply_tier_c(&admission, verify, &mut opts);
    let drawer_id = write_drawer(
        state,
        WriteDrawerParams {
            palace_id: palace,
            content,
            tags,
            room,
            importance: 1.0,
            opts,
            room_label_for_kg,
            budget,
        },
    )
    .await
    .context("PalaceHandle::remember_with_options (note)")?;
    let mut out = json!({
        "drawer_id": drawer_id.to_string(),
        "palace": palace,
        "status": "stored",
        "drawer_type": "UserFact",
        "tier": tier,
    });
    if let Some(reason) = refusal {
        out["tier_c_refused"] = json!(reason);
    }
    Ok(out)
}

/// The room name `memory_list` must leave out, exactly as the caller sent it.
///
/// Why (#14324): the caller relies on the room being gone, so a value that
/// names no room is an error, as a mistyped `full` or `max_bytes` is.
/// What: `None` when absent or `null`; an error for a non-string or a blank.
/// Test: `a_malformed_exclude_room_is_an_error`.
fn exclude_room_arg(args: &Value) -> Result<Option<&str>> {
    match args.get("exclude_room") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) if !name.trim().is_empty() => Ok(Some(name)),
        Some(other) => Err(anyhow!(
            "memory_list: 'exclude_room' must be a non-blank room name, got {other}"
        )),
    }
}

/// List the drawers of one palace, optionally narrowed by wing, room or tag.
///
/// Why (#9340): `tm memory forget --fact-key` resolves a Tier C slot to its
/// drawer id from this listing, so each drawer reports the slot it holds.
/// What: one JSON object per drawer. `fact_key` is always present: the slot
/// key, or `null` for an unslotted drawer and for one a later write to its
/// slot displaced (retirement clears the displaced drawer's own key).
/// `verify` is always present too (#9390): the drawer's re-verify command from
/// one batched KG read, or `null`. A drawer with no `fact_key` always reports
/// `null`, whatever triples the KG holds. #13432: `hide_retired: true` leaves
/// out every drawer whose `superseded-by:` marker says it was retired, before
/// `limit` cuts the page, and the reply then carries `hide_retired: true`: an
/// older daemon ignores the argument, so only the echo tells a caller it ran.
/// Absent or false, the list and the reply are unchanged.
/// #14324: `exclude_room: "<name>"` leaves out the drawers of every room of
/// that name, in any wing, also before `limit`, and echoes the name as sent.
/// Which rooms the name means: `room_ids_named`.
/// Test: `memory_list_reports_a_slotted_drawers_fact_key`,
/// `the_default_list_is_unchanged_and_carries_no_echo`,
/// `hide_retired_leaves_out_only_marked_drawers_and_echoes`,
/// `hide_retired_filters_before_the_limit`,
/// `hide_retired_holds_for_tag_and_room_scopes_after_a_reopen`,
/// `a_verify_command_round_trips_through_memory_list`,
/// `a_displaced_drawer_never_lists_a_verify_command`,
/// `memory_list_reports_null_fact_key_for_an_unslotted_drawer`,
/// `memory_list_reports_the_key_only_on_the_slots_current_occupant`,
/// `exclude_room_returns_the_other_rooms_of_a_twenty_thousand_prompt_palace`.
pub(crate) async fn handle_memory_list(state: &AppState, args: Value) -> Result<Value> {
    let exclude_room = exclude_room_arg(&args)?;
    // #6318: no palace and no default is answered with an index, not an error.
    let palace = match resolve_palace_or_index(state, &args, "memory_list").await? {
        PalaceScope::Palace(p) => p,
        PalaceScope::Index(index) => return Ok(index),
    };
    let handle = open_palace_handle(state, &palace)?;
    let tag = args
        .get("tag")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50) as usize;
    // #13432: opt-in only; a non-boolean reads as absent, as `tag` and `limit` do.
    let hide_retired = args
        .get("hide_retired")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // #13432, #14324: filter before the limit, so a row left out never takes a
    // page slot.
    let filtered = hide_retired || exclude_room.is_some();
    let fetch = if filtered { usize::MAX } else { limit };
    // ADR-0027 T9: `wing` narrows to one scope's rooms; absent, this is the
    // unchanged pre-wing listing. Same shared resolver the recall paths use, so
    // all three agree on what `wing` and `room` mean together.
    let mut drawers = match recall_scope(&handle, &args, "memory_list")? {
        RecallScope::Wing(wing_id) => list_drawers_in_wing(&handle, wing_id, tag, fetch),
        RecallScope::Room(room) => handle.list_drawers(Some(room), tag, fetch),
        RecallScope::All => handle.list_drawers(None, tag, fetch),
    };
    if hide_retired {
        // #13432: the marker tag alone decides; the drawer stays in the store.
        drawers.retain(|d| d.retired_by().is_none());
    }
    if let Some(name) = exclude_room {
        // #14324: read after the drawers, so a room created meanwhile is known.
        let excluded = room_ids_named(&handle.kg, name).context("memory_list: exclude_room")?;
        drawers.retain(|d| !excluded.contains(&d.room_id));
    }
    if filtered {
        drawers.truncate(limit);
    }
    // #9390: one batched KG read for the page, keyed by drawer id.
    let ids = drawers.iter().map(|d| d.id).collect();
    let verify = handle
        .kg
        .verify_with_many(ids)
        .await
        .context("memory_list: read verify commands")?;
    let payload: Vec<Value> = drawers
        .iter()
        .map(|d| {
            // #13438: the row `memory.drawer_get` shows too.
            let mut row = drawer_row(d);
            // #9390: only a slot holder reports a command, so a displaced
            // drawer shows `null` even when closing its triple failed.
            row["verify"] = json!(verify.get(&d.id).filter(|_| d.fact_key.is_some()));
            row
        })
        .collect();
    let mut out = json!({ "palace": palace, "drawers": payload });
    if hide_retired {
        // #13432: an older daemon ignores the argument; the echo says it applied.
        out["hide_retired"] = json!(true);
    }
    if let Some(name) = exclude_room {
        // #14324: echoed for the same reason.
        out["exclude_room"] = json!(name);
    }
    Ok(out)
}

/// Delete one drawer from every lane that can surface it.
///
/// Why (#5053): "forget" used to mean redb plus the vector store, and the
/// lexical lane kept the text — so a drawer a user explicitly deleted went on
/// matching BM25 queries and went on contributing to RRF fusion. A deletion
/// that covers some of the places the content lives is not a deletion, so the
/// BM25 document is removed here rather than left to a repair pass that only
/// ever adds.
/// What: parses the id, forgets through the palace handle (redb + vector +
/// in-memory tables), then deletes the BM25 document via
/// [`bm25_delete_document`] and propagates its failure — the caller must not
/// read "deleted" off a call that could not finish. The BM25 delete runs
/// whatever `forget` reported: an id already absent from redb is exactly the
/// shape a retry after a half-completed forget takes, and skipping it there
/// would strand the stale document forever. `handle.id`, not the requested
/// slug, keys the lane — `open_palace` follows aliases and the writer indexed
/// under the resolved id (#5036). A real removal is logged through
/// [`log_user_forget`] before the BM25 delete runs, so a failing lexical lane
/// cannot suppress the line (#8729). #14232: a journal that refuses the record
/// is an error with nothing removed, so none of those steps runs.
/// Test: `tests/bm25_forget_delete.rs::a_forgotten_drawer_leaves_the_lexical_corpus`,
/// `forget_audit_tests::a_forget_with_a_blocked_journal_removes_nothing`,
/// `service::core_tests::a_user_forget_logs_palace_drawer_and_source_once_deleted`,
/// `service::core_tests::a_user_forget_is_logged_even_when_the_lexical_delete_fails`,
/// `forget_fails_loudly_when_the_lexical_lane_cannot_confirm_the_delete`,
/// `forget_succeeds_when_the_lexical_lane_is_disabled`.
pub(crate) async fn handle_memory_forget(state: &AppState, args: Value) -> Result<Value> {
    let palace = resolve_palace(state, &args, "memory_forget")?;
    let drawer_id_str = args
        .get("drawer_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("memory_forget: missing 'drawer_id'"))?;
    let drawer_id = Uuid::parse_str(drawer_id_str)
        .map_err(|e| anyhow!("memory_forget: invalid drawer_id UUID: {e}"))?;
    let handle = open_palace_handle(state, &palace)?;
    // #13235: the removal record names the MCP tool as its caller.
    let outcome = handle
        .forget_by(drawer_id, DeletionCaller::Mcp)
        .await
        .map_err(|e| anyhow::Error::new(e).context("forget"))?;
    // #8729: log the removal before the lexical delete can fail — the drawer
    // is already gone from the primary store at this point.
    if outcome.is_deleted() {
        log_user_forget(handle.id.as_str(), &palace, drawer_id, ActivitySource::Mcp);
    }
    // #5053: the lexical lane is the other place this drawer's text lives.
    bm25_delete_document(state, handle.id.as_str(), drawer_id).await?;
    // #5231: only a real deletion emits DrawerDeleted and reports "deleted".
    // A no-op used to do both, so an audit loop saw N delete events for zero
    // deletions.
    if outcome.is_deleted() {
        // Issue #96: emit so MCP-driven deletes are visible in the feed.
        let drawer_count = handle.drawers.read().len();
        state.emit(DaemonEvent::DrawerDeleted {
            palace_id: palace.clone(),
            drawer_count,
            source: ActivitySource::Mcp,
        });
    }
    // Issue #228: skip the per-write `StatusChanged` emit — the ticker
    // handles aggregate roll-ups.
    Ok(json!({ "status": outcome.as_str(), "drawer_id": drawer_id_str, "palace": palace }))
}

/// Log one user-initiated drawer removal at `info` (#8729).
///
/// Why: owner ruling "Add the guard" — every removal reaches the daemon log, a
/// user forget included, so a drawer missing from a palace can be traced.
/// What: `palace` is the resolved id (`handle.id`), the key the BM25 lane and
/// the maintenance journal use (#5036); `requested` is the caller's spelling,
/// which differs for an aliased palace. Callers log right after `forget`
/// reports a deletion, before any later step can return an error.
/// Test: `service::core_tests::a_user_forget_logs_palace_drawer_and_source_once_deleted`,
/// `service::core_tests::a_user_forget_is_logged_even_when_the_lexical_delete_fails`.
pub(crate) fn log_user_forget(
    palace: &str,
    requested: &str,
    drawer_id: Uuid,
    source: ActivitySource,
) {
    let source = source.as_str();
    tracing::info!(
        palace = %palace, requested = %requested, drawer_id = %drawer_id, source = %source,
        "#8729: user forget removed drawer {drawer_id} from palace {palace} ({source})"
    );
}

pub(crate) async fn handle_memory_send_message(state: &AppState, args: Value) -> Result<Value> {
    // Issue #99: inter-project messaging via palace memories.
    let to_palace = args
        .get("to_palace")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("memory_send_message: missing 'to_palace'"))?
        .to_string();
    let purpose = args
        .get("purpose")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("memory_send_message: missing 'purpose'"))?
        .to_string();
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("memory_send_message: missing 'content'"))?
        .to_string();
    // from_palace defaults to the explicit `from_palace` arg, then
    // the server's --palace default, then the cwd-derived slug.
    let from_palace = if let Some(s) = args.get("from_palace").and_then(|v| v.as_str()) {
        s.to_string()
    } else if let Some(d) = state.default_palace.clone() {
        d
    } else {
        crate::messaging::cwd_palace_slug()
            .context("memory_send_message: derive from_palace from cwd")?
    };
    // DOC-53 §4.3 critical fix: this handler runs inside the shared daemon
    // (same hazard as `attach_mcp_attribution` — see its doc comment), so
    // attribution must come from caller-supplied `args`, never
    // `CreatorInfo::new_self`'s daemon-own env/cwd.
    let caller_cwd = args
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let caller_workstream = args
        .get("workstream")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let drawer_id = crate::messaging::send_message_to_palace(
        &state.registry,
        &state.data_root,
        &from_palace,
        &to_palace,
        &purpose,
        content,
        CreatorInfo::new_for_caller(
            MCP_CLIENT_NAME,
            CreatorSource::Mcp,
            caller_cwd,
            caller_workstream,
        ),
    )
    .await
    .context("memory_send_message")?;
    Ok(json!({
        "drawer_id": drawer_id.to_string(),
        "from_palace": from_palace,
        "to_palace": to_palace,
        "purpose": purpose,
        "status": "sent",
    }))
}
