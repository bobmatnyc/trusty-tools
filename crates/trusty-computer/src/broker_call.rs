//! The `call` pipeline: every gate between an agent request and the daemon.
//!
//! Why: each gate is a refusal the agent cannot route around, and each one
//! fails closed (plan section 4, "Call pipeline"; spike `broker.py:79-167`).
//! What, in order: `request_id` and grant id required; the grant bound to
//! this session, live, and its lease held by this session; only then a repeat
//! answers from the grant's journal (`replayed`); policy verdict and argument
//! filter on the grant's pid and bundle; grant scope (tool granted, window);
//! the pid still the granted process (bundle and start time; else
//! `app_changed` and the grant is revoked, #11460); daemon scoped to the grant; journal room; token gate against the last
//! redacted snapshot of that window; audit `forward` (a failure refuses); the
//! driver call; menu-bar strip of a snapshot (one with no structured part is
//! refused) and of a `driver_refused` result; read-back confirmation of a
//! mutating call; journal; audit `done`. An `invoke_menu` call records its
//! path in the audit, and a `get_window_state` under a grant naming
//! `invoke_menu` carries [`menu::menu_paths`] as `menu`; an `invoke_menu`
//! path must be one of the last snapshot's [`menu::allowed_paths`] (#11695). `screenshot_window` is driven as a
//! `get_window_state` capture and reduced to one image by
//! [`screenshot::bound`]; the read tools are asked for no screenshot, and
//! every other reply loses any image part the driver sends (#11694).
//! A coordinate call (#11696) passes [`Inner::pointer_bounds`] last, against
//! the window's frame read on that call (a drag also against the window order,
//! #11756), and is confirmed by read-back.
//! A window call (#11696 Phase B) passes [`Inner::window_owner`] last, which
//! proves the window is the granted pid's and builds its one daemon call.
//! A clipboard call (#11696 Phase C) needs its own grant flag and is run by
//! [`clipboard::run`] on the broker's pasteboard (size cap, redaction), not
//! by the daemon.
//! `paste_text` (#13165) is run by `Inner::paste` (`paste.rs`): the clipboard
//! is written, `cmd+v` sent with `press_key`, and the prior clipboard restored.
//! `list_displays` (#13161) is answered by the broker from [`host::HostProbe`].
//! `zoom_window` (#13164) is run by `Inner::zoom_window` (`broker_zoom.rs`)
//! and kept out of the journal as a screenshot is.
//! `check_permissions` (#13162) is sent [`permissions::driver_args`] only, and
//! its reply is replaced by [`permissions::report`]. `verify_state` (#13167)
//! is answered by [`verify::report`]; a reply it cannot read is refused, and
//! a menu-role selector needs a grant naming `invoke_menu` ([`verify::menu_roles`]).
//! A counted call (#12941, [`action_cap::is_counted`]) past the grant's cap is
//! refused `action_cap_reached` after the scope gates; one that passes every
//! gate writes its count to `grants.json` just before `forward`, and a failed
//! write refuses it. A replay answers before this point, so it never counts.
//! A manifest idle-timeout lockout restarts the daemon; a read-only call is
//! then retried once and a mutating one is answered `driver_restarted`, not run.
//! Test: `tests/broker_spike.rs`, `tests/broker_fail_closed.rs`.

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::action_cap;
use crate::app_identity::check_same;
use crate::app_quit;
use crate::audit::summarize_args;
use crate::broker::{Ctx, Inner, refusal};
use crate::clipboard;
use crate::driver::{DriverError, is_manifest_idle};
use crate::host;
use crate::journal::{self, Outcome};
use crate::launcher::Launcher;
use crate::menu;
use crate::paste;
use crate::permissions;
use crate::pointer;
use crate::policy::{self, Verdict};
use crate::redact::{redact_reply, strip_markdown};
use crate::screenshot::{self, SCREENSHOT_TOOL};
use crate::supervisor::READ_ONLY_TOOLS;
use crate::verify;
use crate::window_mgmt;
use crate::zoom;

/// Tools that must name a token from the last redacted snapshot.
pub const TOKEN_TOOLS: [&str; 6] = [
    "click",
    "double_click",
    "right_click",
    "scroll",
    "set_value",
    "type_text",
];
/// Mutating tools confirmed by read-back.
pub const CONFIRM_TOOLS: [&str; 10] = [
    "click",
    "double_click",
    "right_click",
    "scroll",
    "set_value",
    "type_text",
    "press_key",
    "hotkey",
    "launch_app",
    "invoke_menu",
];
/// Delays of the re-reads after a mutating call; the driver already waits ~1 s in a click.
pub const CONFIRM_POLLS: [Duration; 2] = [Duration::ZERO, Duration::from_millis(250)];
/// Told to the agent when a mutating call is not confirmed.
pub const UNCONFIRMED_HINT: &str = "not confirmed: check with get_window_state, do not retry";

/// Read tools the driver answers with a screenshot unless told otherwise.
const IMAGE_READ_TOOLS: [&str; 2] = ["get_window_state", "verify_state"];

/// Drop every non-text content part of any tool's reply, so an image the
/// driver sends anyway never reaches the agent.
/// Test: `read_drops_image_the_driver_sends_anyway`, `refused_read_drops_image`,
/// `click_drops_image_the_driver_sends`.
fn strip_images(result: &mut Value) {
    if let Some(parts) = result.get_mut("content").and_then(Value::as_array_mut) {
        parts.retain(|p| p.get("type") == Some(&json!("text")));
    }
}

/// The daemon tool and arguments for agent `tool` (#11694).
///
/// `screenshot_window` becomes [`screenshot::driver_args`]; a read tool in
/// [`IMAGE_READ_TOOLS`] is asked for no screenshot, whose pixels the redactor
/// cannot clean.
/// Test: `read_asks_driver_for_no_image`.
fn driver_request(tool: &str, args: &Map<String, Value>) -> (&'static str, Value) {
    if tool == SCREENSHOT_TOOL {
        return (screenshot::DRIVER_TOOL, screenshot::driver_args(args));
    }
    if pointer::is_pointer_tool(tool) {
        return pointer::driver_args(tool, args);
    }
    if tool == permissions::DRIVER_TOOL {
        // #13162: never the agent's arguments; a status read cannot prompt.
        return (permissions::DRIVER_TOOL, permissions::driver_args());
    }
    let mut args = args.clone();
    if IMAGE_READ_TOOLS.contains(&tool) {
        args.insert("include_screenshot".into(), json!(false));
    }
    let name = policy::rule(tool).map_or("", |r| r.tool);
    (name, Value::Object(args))
}

/// The `path` of an `invoke_menu` call as the audit records it (#11695).
///
/// A path the policy would refuse for its shape is recorded as its length only.
fn audit_path(args: &Map<String, Value>) -> Value {
    let path = args.get("path").and_then(Value::as_array);
    let sane = path.is_some_and(|p| {
        p.len() <= menu::MAX_PATH_SEGMENTS
            && p.iter().all(|s| {
                s.as_str()
                    .is_some_and(|s| s.chars().count() <= menu::MAX_LABEL_CHARS)
            })
    });
    match path {
        Some(p) if sane => Value::Array(p.clone()),
        Some(p) => json!({"unrecorded_segments": p.len()}),
        None => Value::Null,
    }
}

fn window_key(args: &Map<String, Value>) -> Option<(u32, u64)> {
    let pid = u32::try_from(args.get("pid")?.as_u64()?).ok()?;
    Some((pid, args.get("window_id")?.as_u64()?))
}

/// The token a call names: `element_token`, else `snapshot_id:element_index`.
///
/// `None` when it names both (#11460: policy refuses that as `dual_address` first).
fn named_token(args: &Map<String, Value>) -> Option<String> {
    let dual = args.contains_key("snapshot_id") || args.contains_key("element_index");
    if let Some(t) = args.get("element_token") {
        return t.as_str().filter(|_| !dual).map(str::to_owned);
    }
    let snap = args.get("snapshot_id")?;
    let index = args.get("element_index")?;
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    Some(format!("{}:{}", text(snap), text(index)))
}

impl<L: Launcher> Inner<L> {
    /// Refuse `app_changed` and revoke `grant_id`: its pid is now another process.
    ///
    /// Test: `app_changed_between_confirm_and_call_revokes`.
    fn app_changed(
        &mut self,
        grant_id: &str,
        detail: &str,
        mut rec: Map<String, Value>,
        ctx: &Ctx,
        now: f64,
    ) -> Value {
        let revoked = self.grants.revoke(grant_id);
        self.journals.remove(grant_id);
        self.consent.drop_codes(grant_id);
        let moved = self.lease.drop_grant(grant_id, now);
        rec.insert("revoked".into(), json!(true));
        rec.insert("grants_persisted".into(), json!(revoked.is_ok()));
        let reply = self.refuse(rec, "app_changed", detail);
        self.moved(moved, ctx);
        reply
    }

    /// Run one `call` request for `ctx`.
    ///
    /// Postcondition: the driver saw the call only if every gate passed and
    /// the `forward` line was written; a reply with `ok: true` and a
    /// `confirmation` says `confirmed: true` only on a changed read-back
    /// fingerprint or a driver `effect: confirmed`.
    /// Test: `broker_click_and_type_drive_fixture`, `every_gate_refusal_never_reaches_driver`.
    pub(crate) fn call(
        &mut self,
        req: &Map<String, Value>,
        mut rec: Map<String, Value>,
        ctx: &Ctx,
        now: f64,
        started: Instant,
    ) -> Value {
        let tool = req.get("tool").cloned().unwrap_or(Value::Null);
        rec.insert("tool".into(), tool.clone());
        let rid = match journal::request_id(&Value::Object(req.clone())) {
            Ok(id) => id.to_owned(),
            Err(e) => return self.refuse(rec, e.code(), "every call needs a request_id"),
        };
        let Some(grant_id) = req.get("grant_id").and_then(Value::as_str) else {
            return self.refuse(rec, "grant_required", "a call needs a grant_id");
        };
        rec.insert("grant".into(), json!(grant_id));
        // #11460: replay only to the session that holds this grant, so a
        // request_id read from the audit log returns nothing to another one.
        if !self.consent.bound(&ctx.session, grant_id) {
            return self.refuse(rec, "grant_not_bound", "redeem the operator's code first");
        }
        let grant = match self.grants.live(grant_id, now) {
            Ok(g) => g.clone(),
            Err(e) => return self.refuse(rec, e.code(), &e.to_string()),
        };
        // #13166: handed over to a person; no call, read or replay until the operator resumes.
        if grant.paused {
            return self.refuse(
                rec,
                "grant_paused",
                "handed over to a person; wait for resume",
            );
        }
        if let Err(e) = self.lease.check(&ctx.session, grant_id, now) {
            return self.refuse(rec, e.code(), &e.to_string());
        }
        if let Some(entry) = self.journals.get(grant_id).and_then(|j| j.replay(&rid)) {
            // A retry after a lost ack is answered from the journal, never re-run.
            let reply = entry.reply.clone();
            rec.insert("replayed".into(), json!(true));
            return self.audited(rec, reply);
        }
        let Some(tool) = tool.as_str().map(str::to_owned) else {
            return self.refuse(rec, "bad_request", "tool must be a string");
        };
        let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
        let Some(args_map) = args.as_object().cloned() else {
            return self.refuse(rec, "bad_args", "args must be an object");
        };
        rec.insert("args".into(), summarize_args(&args_map));
        // #11696: while `DRAG_ENABLED` is false drag_at runs no gate and no driver call.
        if let Some((code, detail)) = pointer::disabled(&tool) {
            return self.refuse(rec, code, detail);
        }
        if tool == "invoke_menu" {
            // #11695: every menu invocation, refused or run, names its path in the audit.
            rec.insert("menu_path".into(), audit_path(&args_map));
            // #11695: the driver brings the target app to the front to press a menu item.
            rec.insert("activates_app".into(), json!(true));
        }
        if pointer::activates_app(&tool) || window_mgmt::activates_app(&tool) {
            // #11696: the driver fronts the app for a drag or a focus.
            rec.insert("activates_app".into(), json!(true));
        }
        // 1. Policy verdict and argument filter, on the grant's app.
        let rule = match policy::check_call(&tool, &args, &grant.policy_scope()) {
            Ok(rule) => rule,
            Err(e) => return self.refuse(rec, e.code, &e.detail),
        };
        let verdict = match rule.verdict {
            Verdict::Allow => "ALLOW",
            Verdict::Filter => "FILTER",
            Verdict::Deny => return self.refuse(rec, "denied_tool", &tool),
        };
        rec.insert("verdict".into(), json!(verdict));
        // 2. Grant scope, per app (live was checked above).
        // #11696: the coordinate, window and clipboard tools each need their grant flag.
        let needed = if window_mgmt::is_window_tool(&tool) {
            window_mgmt::GRANT_FLAG
        } else if let Some(flag) = clipboard::grant_flag(&tool) {
            flag
        } else if tool == app_quit::QUIT_TOOL {
            app_quit::GRANT_FLAG
        } else if tool == paste::PASTE_TOOL {
            // #13165: the paste writes the clipboard, so it has its own flag.
            paste::GRANT_FLAG
        } else {
            pointer::grant_name(&tool)
        };
        if !grant.tools.contains(needed) {
            return self.refuse(rec, "tool_not_granted", &tool);
        }
        if args_map
            .get("window_id")
            .is_some_and(|w| w.as_u64() != Some(grant.scope.window_id))
        {
            return self.refuse(
                rec,
                "window_out_of_scope",
                "window_id is not the granted window",
            );
        }
        // #13167: a menu-role selector reads the menu bar computer_read strips.
        if tool == verify::DRIVER_TOOL
            && !grant.tools.contains(verify::MENU_GRANT)
            && let Err(e) = verify::menu_roles(&args_map)
        {
            return self.refuse(rec, e.code, &e.detail);
        }
        // #12941: a counted call past the cap is refused before the daemon is scoped or called.
        let counted = action_cap::is_counted(&tool);
        if counted && grant.actions_remaining() == 0 {
            let detail = format!(
                "{} of {} counted actions used",
                grant.actions_used, grant.max_actions
            );
            return self.refuse(rec, "action_cap_reached", &detail);
        }
        // #11460: the pid must still be the granted process, or the grant dies.
        if let Err(e) = check_same(
            &*self.resolver,
            grant.scope.pid,
            &grant.bundle_id,
            grant.started_us,
        ) {
            return self.app_changed(grant_id, &e, rec, ctx, now);
        }
        // 3. The daemon's scope (the lease was checked above).
        if let Err(e) = self.ensure_scope(grant.scope) {
            return self.refuse(rec, "rescope_failed", &e);
        }
        let journal = self.journals.entry(grant_id.to_owned()).or_default();
        if let Err(e) = journal.reserve(&rid) {
            return self.refuse(rec, e.code(), &e.to_string());
        }
        // 4. Token gate against the last redacted snapshot of this window.
        let key = window_key(&args_map);
        if TOKEN_TOOLS.contains(&tool.as_str()) {
            let snap = key.and_then(|k| self.snaps.get(&k));
            let detail = match (snap, named_token(&args_map)) {
                (None, _) => Some("take get_window_state of this pid and window_id first"),
                (Some((tokens, _, _)), Some(t)) if tokens.contains(&t) => None,
                (Some(_), _) => Some("token is not in the last redacted snapshot of this window"),
            };
            if let Some(detail) = detail {
                return self.refuse(rec, "token_not_exposed", detail);
            }
        }
        // #11695: menu gate; a path must be listed in the last snapshot of this window.
        if tool == "invoke_menu" {
            let snap = key.and_then(|k| self.snaps.get(&k));
            let detail = match (snap, menu::call_path(&args_map)) {
                (None, _) => Some("take get_window_state of this pid and window_id first"),
                (Some((_, _, paths)), Some(p)) if paths.contains(&p) => None,
                (Some(_), _) => Some("path is not an allowed menu path of the last snapshot"),
            };
            if let Some(detail) = detail {
                return self.refuse(rec, "menu_path_not_exposed", detail);
            }
        }
        // #13163 (T14): an element scroll is a wheel event at a screen point; nothing may cover the window.
        if tool == "scroll" {
            match self.scroll_clear(grant.scope) {
                Ok(order) => rec.insert("on_top".into(), order),
                Err((code, detail)) => return self.refuse(rec, code, &detail),
            };
        }
        // #11696: the last gate before the event; the window's frame as it is now.
        if pointer::is_pointer_tool(&tool) {
            match self.pointer_bounds(&tool, &args_map, grant.scope) {
                Ok(frame) => rec.insert("frame".into(), frame),
                Err((code, detail)) => return self.refuse(rec, code, &detail),
            };
        }
        // #11696 Phase B: the window must be listed under the granted pid now.
        let mut window_call = None;
        if window_mgmt::is_window_tool(&tool) {
            match self.window_owner(&tool, &args_map, grant.scope) {
                Ok((bounds, call)) => {
                    rec.insert("window_bounds".into(), bounds);
                    window_call = Some(call);
                }
                Err((code, detail)) => return self.refuse(rec, code, &detail),
            }
        }
        // #12941: the count is written before the call runs; a failed write refuses it.
        if counted && let Err(e) = self.grants.count_action(grant_id) {
            return self.refuse(rec, e.code(), &e.to_string());
        }
        // 5. Audit `forward`; a failure refuses before the daemon is called.
        let mut forward = rec.clone();
        forward.insert("phase".into(), json!("forward"));
        if let Err(e) = self.audit.write(&forward) {
            return refusal("audit_failed", &e.to_string());
        }
        self.grants.touch(grant_id, now);
        // 6. The driver call, then strip, confirm, journal, audit `done`.
        // #13164: a zoom is an image reply too: no strip, no pixels in the journal.
        let shot = tool == SCREENSHOT_TOOL || tool == zoom::ZOOM_TOOL;
        let (driver_tool, driver_args) =
            window_call.unwrap_or_else(|| driver_request(&tool, &args_map));
        let (mut reply, outcome) = if clipboard::is_clipboard_tool(&tool) {
            // #11696 Phase C: the bounded daemon has no clipboard resource; the broker runs it.
            let (reply, fields) = clipboard::run(&*self.pasteboard, &tool, &args_map);
            rec.extend(fields);
            (reply, Outcome::Known)
        } else if tool == app_quit::QUIT_TOOL {
            // #11696 Phase D: a quit Apple event to the granted pid; the daemon is not asked.
            let (reply, fields) = app_quit::run(&*self.quitter, grant.scope.pid, &grant.bundle_id);
            rec.extend(fields);
            (reply, Outcome::Known)
        } else if tool == paste::PASTE_TOOL {
            // #13165: clipboard write, cmd+v, read-back, prior clipboard restored.
            let (reply, outcome, fields) = self.paste(&args_map, grant.scope);
            rec.extend(fields);
            (reply, outcome)
        } else if tool == zoom::ZOOM_TOOL {
            self.zoom_window(&args_map, grant.scope)
        } else if tool == host::DISPLAYS_TOOL {
            // #13161: the bounded daemon sees no display; the broker reads CoreGraphics.
            (host::displays_reply(self.host.displays()), Outcome::Known)
        } else {
            self.drive(driver_tool, &driver_args, grant.scope)
        };
        if tool == permissions::DRIVER_TOOL && reply["ok"] == json!(true) {
            // #13162: three statuses, the third from the broker's own preflight.
            reply["result"] = permissions::report(&reply["result"], self.host.post_event_access());
        }
        if tool == verify::DRIVER_TOOL && reply["ok"] == json!(true) {
            // #13167: only a well-formed outcome for these predicates passes; else an error.
            let (n, samples) = (
                verify::predicate_count(&args_map),
                verify::requested_samples(&args_map),
            );
            reply = match verify::report(&reply["result"], n, samples) {
                Ok(result) => json!({"ok": true, "result": result}),
                Err(detail) => refusal(verify::MALFORMED, &detail),
            };
        }
        if !shot {
            strip_images(&mut reply["result"]);
        }
        if shot && reply["ok"] != json!(true) {
            // #11694: a refused or failed capture may still carry pixels or a tree.
            if let Some(r) = reply.as_object_mut() {
                r.remove("result");
            }
        }
        if reply["code"] == json!("driver_refused") {
            // #11460: a refusal can carry the tree it refused; strip it too.
            if !shot {
                reply["result"] = redact_reply(&reply["result"]).result;
            }
            if let Some(error) = reply["error"].as_str().map(strip_markdown) {
                reply["error"] = json!(error);
            }
        }
        let unstructured = tool == "get_window_state"
            && reply["ok"] == json!(true)
            && !reply["result"]["structuredContent"].is_object();
        if unstructured {
            // #11460: without a structured part the menu bar cannot be found; fail closed.
            if let Some(k) = key {
                self.snaps.remove(&k);
            }
            reply = refusal(
                "redaction_failed",
                "the snapshot has no structured part to redact",
            );
        }
        if shot && reply["ok"] == json!(true) {
            // #13164: `zoom_window` answers an already bounded image.
            if tool == SCREENSHOT_TOOL {
                reply = match screenshot::bound(&reply["result"], grant.scope.window_id) {
                    Ok(image) => json!({"ok": true, "result": image}),
                    Err((code, detail)) => refusal(code, &detail),
                };
            }
        } else if reply["ok"] == json!(true) {
            screenshot::strip_images(&mut reply["result"]);
            if tool == "get_window_state" {
                // #11695: the menu tree is shown only to a grant that names invoke_menu.
                let (paths, truncated) = menu::allowed_paths(&reply["result"]);
                let menu = grant
                    .tools
                    .contains("invoke_menu")
                    .then(|| json!({"paths": paths, "truncated": truncated}));
                let red = redact_reply(&reply["result"]);
                rec.insert("redacted".into(), json!(red.removed));
                reply["result"] = red.result;
                if let (Some(menu), Some(sc)) =
                    (menu, reply["result"]["structuredContent"].as_object_mut())
                {
                    sc.insert("menu".into(), menu);
                }
                if let Some(k) = key {
                    self.snaps.insert(k, (red.tokens, red.fingerprint, paths));
                }
            } else if CONFIRM_TOOLS.contains(&tool.as_str()) || pointer::is_pointer_tool(&tool) {
                let confirmation = self.confirm(key, &reply["result"]);
                let confirmed = confirmation["confirmed"] == json!(true);
                rec.insert("confirmed".into(), json!(confirmed));
                reply["confirmation"] = confirmation;
                if !confirmed {
                    reply["hint"] = json!(UNCONFIRMED_HINT);
                }
            }
        }
        let kept = if shot && reply["ok"] == json!(true) {
            // #11694: the journal never holds pixels; a replay says to take a new one.
            json!({"ok": true, "result": {"replayed_image": screenshot::REPLAY_NOTE}})
        } else {
            reply.clone()
        };
        let journal = self.journals.entry(grant_id.to_owned()).or_default();
        if let Err(e) = journal.record(&rid, kept, outcome) {
            reply = json!({"ok": false, "code": e.code(), "error": e.to_string(), "result": reply});
        }
        rec.insert("phase".into(), json!("done"));
        rec.insert("ok".into(), reply["ok"].clone());
        rec.insert("ms".into(), json!(started.elapsed().as_millis() as u64));
        self.audited(rec, reply)
    }

    /// The daemon call and its error mapping.
    ///
    /// Why: no driver failure may read as success, and a mutating call must
    /// never run twice.
    /// What: `isError` -> `driver_refused`; a mutating call cut by an ended
    /// session -> `outcome_unknown` (journaled as such); the manifest
    /// idle-timeout lockout -> restart, then a read-only retry once or
    /// `driver_restarted` for a mutating call (the daemon refused it before
    /// running it); any other failure -> `driver_error`.
    /// Test: `tool_error_is_driver_refused`, `mutating_call_cut_by_session_end_is_outcome_unknown`,
    /// `idle_timeout_lockout_restarts_and_retries_read_only`,
    /// `idle_timeout_lockout_does_not_rerun_mutating_call`.
    pub(crate) fn drive(
        &mut self,
        tool: &str,
        args: &Value,
        scope: crate::manifest::LeaseScope,
    ) -> (Value, Outcome) {
        let mut result = self.supervisor.call(tool, args);
        if result.as_ref().err().is_some_and(is_manifest_idle) {
            self.snaps.clear();
            self.scope_ready = false;
            if let Err(e) = self.supervisor.restart(scope) {
                return (
                    refusal("driver_error", &format!("restart after idle lockout: {e}")),
                    Outcome::Known,
                );
            }
            self.scope_ready = true;
            if !READ_ONLY_TOOLS.contains(&tool) {
                let detail = "the daemon was locked out by its idle timeout and restarted; \
                              the call did not run; take get_window_state, then retry with a new request_id";
                return (refusal("driver_restarted", detail), Outcome::Known);
            }
            result = self.supervisor.call(tool, args);
        }
        match result {
            Ok(result) => (json!({"ok": true, "result": result}), Outcome::Known),
            Err(DriverError::ToolError { message, result }) => (
                json!({"ok": false, "code": "driver_refused", "error": message, "result": result}),
                Outcome::Known,
            ),
            Err(e @ DriverError::SessionRestarted { .. }) => {
                (refusal("outcome_unknown", &e.to_string()), Outcome::Unknown)
            }
            Err(e) => (refusal("driver_error", &e.to_string()), Outcome::Known),
        }
    }

    /// Confirm a mutating call by re-reading its window.
    ///
    /// Why: the driver's `effect: unverifiable` is not evidence the call worked
    /// (GO-STOP.md:76-87).
    /// What: re-snapshots at each [`CONFIRM_POLLS`] delay until the redacted
    /// fingerprint differs from the pre-call one. A read-back failure, no
    /// pre-call snapshot or no window in the args is `confirmed: false`,
    /// whatever the driver's `effect`.
    /// Postcondition: `confirmed` is true only when the fingerprint changed
    /// from a known one, or the driver itself said `effect: confirmed`.
    /// Test: `broker_click_confirmation_by_readback_button`,
    /// `broker_click_confirmation_by_readback_inert`, `unverifiable_effect_is_not_confirmed`,
    /// `readback_failure_is_not_confirmed`.
    pub(crate) fn confirm(&mut self, key: Option<(u32, u64)>, result: &Value) -> Value {
        let effect = result
            .pointer("/structuredContent/effect")
            .cloned()
            .unwrap_or(Value::Null);
        let by_driver = effect == json!("confirmed");
        let Some((pid, window)) = key else {
            return json!({"confirmed": false, "driver_effect": effect, "method": "state_readback",
                "state_changed": false, "readback_error": "no pid and window_id to read back"});
        };
        let before = self
            .snaps
            .get(&(pid, window))
            .map(|s| s.1.clone())
            .unwrap_or_default();
        let mut after = before.clone();
        for delay in CONFIRM_POLLS {
            std::thread::sleep(delay);
            let snap = self.supervisor.call(
                "get_window_state",
                &json!({"pid": pid, "window_id": window, "include_screenshot": false}),
            );
            let snap = match snap {
                Ok(s) => s,
                Err(e) => {
                    // The call already ran; it is reported unconfirmed, never as failed.
                    self.snaps.remove(&(pid, window));
                    return json!({"confirmed": false, "driver_effect": effect, "method": "state_readback",
                        "state_changed": false, "readback_error": e.to_string()});
                }
            };
            let (paths, _) = menu::allowed_paths(&snap);
            let red = redact_reply(&snap);
            after = red.fingerprint.clone();
            self.snaps
                .insert((pid, window), (red.tokens, red.fingerprint, paths));
            if after != before {
                break;
            }
        }
        let changed = !before.is_empty() && !after.is_empty() && after != before;
        json!({"confirmed": changed || by_driver, "driver_effect": effect,
            "method": "state_readback", "state_changed": changed})
    }
}
