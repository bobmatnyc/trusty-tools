//! `user_state.py`'s effective state and owner-signal writes, for the hook's
//! live sources (#12291 W3c-5).
//!
//! Why: the hook's `USER STATE` line is the owner's presence, read from the
//! dashboard settings and every owner write in the store; an owner turn
//! records a signal that can flip a sleeping state to active. A shadow run
//! must not reach the live store; the router's live run must (#12599 PR 5).
//! What: [`Signals`] reads `meta/settings` through the Python-faithful store.
//! With an overlay (the shadow) it applies `<shadow>/owner-signal.json` to
//! it: `{"base_version": <settings version>, "patch": {...}}`, used only
//! while the live document still has that version (a later live write, such
//! as the script's own or the owner's, wins), and the two writes merge their
//! patch into the overlay. With none (live) the writes are the script's
//! `store.update("meta", "settings", patch, if_version=<version>,
//! actor=<user_state_by of the patch>)`, a `Conflict` being no write.
//! [`Signals::effective`], [`Signals::record_signal`] and
//! [`Signals::sync_signal`] are the script's functions.
//! Test: `live_sources_match_python_goldens` (`signal-sequence`, `mobile`,
//! `ups-owner-full`), `the_owner_signal_lands_in_the_shadow_overlay`,
//! `every_hook_entry_keeps_its_output_through_its_rule` (tests/hooks_route_parity.rs).

use std::path::PathBuf;

use crate::classify::alerts::iso;
use crate::dashboard::pending::from_iso;
use crate::dashboard::store::py::{PyStore, PyStoreError};
use crate::hooks::py::PyErr;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get, is_str, py_str, truthy};

/// `STATES`.
const STATES: [&str; 5] = ["active", "remote", "mobile", "away", "sleeping"];
/// `WINDOW_SECS`.
const WINDOW_SECS: f64 = 900.0;
/// `SIGNAL_THROTTLE_SECS`.
const THROTTLE_SECS: f64 = 60.0;
/// `SIGNAL_WRITERS_IGNORED`.
const IGNORED: &str = "architect";
/// `AUTO_PREFIX`.
const AUTO_PREFIX: &str = "auto:";
/// `AUTO_FROM`.
const AUTO_FROM: [&str; 2] = ["sleeping", "away"];
/// `GRACE_SECS`.
const GRACE_SECS: f64 = 300.0;
/// The kind an owner turn records.
pub(crate) const TURN_KIND: &str = "turn in tm-architect";

/// A store exception as the script's `except` sees it.
pub(crate) fn store_err(e: &PyStoreError) -> PyErr {
    PyErr::new(e.class(), e.to_string())
}

/// `_epoch(iso)`: seconds, `0.0` where `fromisoformat` raises (naive read as UTC).
fn epoch(v: Option<&PyValue>) -> f64 {
    let text = v
        .map_or_else(|| "None".to_owned(), py_str)
        .replace('Z', "+00:00");
    from_iso(&text).map_or(0.0, |us| us as f64 / 1e6)
}

/// `_iso(epoch)`: `%Y-%m-%dT%H:%M:%S.000Z`.
fn iso_ms(t: f64) -> String {
    let s = iso(t);
    format!("{}.000Z", s.trim_end_matches('Z'))
}

/// `str(data.get(k, ""))`.
fn text(data: &PyValue, k: &str) -> String {
    get(data, k).map_or_else(String::new, py_str)
}

fn in_auto_from(data: &PyValue) -> bool {
    AUTO_FROM.iter().any(|s| is_str(get(data, "user_state"), s))
}

/// `_hold_until(data)`: manual sleeping/away set time plus the grace, else 0.
fn hold_until(data: &PyValue) -> f64 {
    let by = text(data, "user_state_by").to_lowercase();
    if !in_auto_from(data) || by.contains(IGNORED) || by.starts_with(AUTO_PREFIX) {
        return 0.0;
    }
    let at = epoch(get(data, "user_state_at"));
    if at != 0.0 { at + GRACE_SECS } else { 0.0 }
}

/// Python's `max` over `(epoch, label)` tuples: the first of equal maxima.
fn newer(a: &(f64, String), b: &(f64, String)) -> bool {
    b.0 > a.0 || (b.0 == a.0 && b.1 > a.1)
}

/// The settings document: its version and its data with the overlay applied.
struct Settings {
    version: PyValue,
    data: PyValue,
}

/// `user_state.py` over one store and the shadow overlay.
pub(crate) struct Signals<'a> {
    /// The owner-queue store.
    pub(crate) store: &'a PyStore,
    /// `<shadow>/owner-signal.json`; `None` writes the store itself.
    pub(crate) overlay: Option<PathBuf>,
}

impl Signals<'_> {
    fn load_overlay(&self) -> Option<PyValue> {
        let bytes = std::fs::read(self.overlay.as_ref()?).ok()?;
        loads(&String::from_utf8(bytes).ok()?).ok()
    }

    /// `store.get("meta", "settings")`, the overlay merged in; `None` for `NotFound`.
    fn settings(&self) -> Result<Option<Settings>, PyErr> {
        let doc = match self.store.get(
            &PyValue::Str("meta".into()),
            &PyValue::Str("settings".into()),
        ) {
            Ok(d) => d,
            Err(PyStoreError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(store_err(&e)),
        };
        let version = PyValue::Int(doc.version);
        let mut data = doc.data;
        if let Some(o) = self.load_overlay()
            && get(&o, "base_version") == Some(&version)
            && let (PyValue::Dict(pairs), Some(PyValue::Dict(patch))) =
                (&mut data, get(&o, "patch"))
        {
            merge(pairs, patch);
        }
        Ok(Some(Settings { version, data }))
    }

    /// `read(root)`: the manual state, `active` when unset or unknown.
    fn manual(s: Option<&Settings>) -> String {
        s.and_then(|s| match get(&s.data, "user_state") {
            Some(PyValue::Str(v)) if STATES.contains(&v.as_str()) => Some(v.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "active".to_owned())
    }

    /// `_walk(store)`: `(epoch, label)` of every owner write in the store.
    fn walk(&self) -> Vec<(f64, String)> {
        let mut out = Vec::new();
        for coll in ["items", "sessions", "il_steers", "effort_tunes"] {
            // One unreadable collection must not hide the others.
            let Ok(docs) =
                self.store
                    .list_docs(&PyValue::Str(coll.into()), None, None, false, None)
            else {
                continue;
            };
            for d in docs {
                let (data, id) = (&d.data, &d.id);
                if text(data, "answered_by").to_lowercase().contains(IGNORED) {
                    continue;
                }
                match coll {
                    "items" => {
                        out.push((epoch(get(data, "answered_at")), format!("answered {id}")));
                        for (key, what) in
                            [("status_request", "asked status on"), ("parked", "parked")]
                        {
                            if let Some(sub @ PyValue::Dict(_)) = get(data, key)
                                && !text(sub, "by").to_lowercase().contains(IGNORED)
                            {
                                out.push((epoch(get(sub, "at")), format!("{what} {id}")));
                            }
                        }
                    }
                    "sessions" => {
                        if let Some(sub @ PyValue::Dict(_)) = get(data, "command") {
                            out.push((epoch(get(sub, "at")), format!("sent a command to {id}")));
                        }
                    }
                    _ => {
                        let label = coll.strip_suffix('s').unwrap_or(coll);
                        out.push((epoch(get(data, "at")), format!("{label} {id}")));
                    }
                }
            }
        }
        out
    }

    /// `last_signal(root)` on already-read settings.
    fn last_signal(&self, s: Option<&Settings>) -> (f64, String) {
        let empty = PyValue::Dict(Vec::new());
        let data = s.map_or(&empty, |s| &s.data);
        let mut best = (0.0, String::new());
        if get(data, "owner_signal_at").is_some_and(truthy) {
            let kind = get(data, "owner_signal_kind")
                .filter(|v| truthy(v))
                .map_or_else(|| "owner turn".to_owned(), py_str);
            best = (epoch(get(data, "owner_signal_at")), kind);
        }
        let by = text(data, "user_state_by").to_lowercase();
        if get(data, "user_state_at").is_some_and(truthy)
            && !by.contains(IGNORED)
            && !by.starts_with(AUTO_PREFIX)
            && !in_auto_from(data)
        {
            let set = (
                epoch(get(data, "user_state_at")),
                "set the state in the dashboard".to_owned(),
            );
            if newer(&best, &set) {
                best = set;
            }
        }
        let hold = hold_until(data);
        let mut top = (0.0, String::new());
        for c in std::iter::once(best).chain(self.walk()) {
            if c.0 > hold && newer(&top, &c) {
                top = c;
            }
        }
        top
    }

    /// Why: the `USER STATE` line and its reason.
    /// What: `effective(root, now)`: `mobile` is sticky; else `active` while
    /// the newest owner signal is under 15 min old; else the manual state.
    /// Test: `live_sources_match_python_goldens`.
    ///
    /// # Errors
    /// A store exception other than `NotFound`.
    pub(crate) fn effective(&self, now: f64) -> Result<(String, String), PyErr> {
        let s = self.settings()?;
        let manual = Self::manual(s.as_ref());
        let (at, kind) = self.last_signal(s.as_ref());
        let age = now - at;
        Ok(if manual == "mobile" {
            (
                "mobile".into(),
                "mobile: manual setting (owner activity does not change it)".into(),
            )
        } else if at != 0.0 && (0.0..WINDOW_SECS).contains(&age) {
            let mins = ((age / 60.0).floor() as i64).max(0);
            ("active".into(), format!("active: {kind} {mins} min ago"))
        } else {
            let tail = if manual == "active" {
                ""
            } else {
                ", no owner signal in 15 min"
            };
            (manual.clone(), format!("{manual}: manual setting{tail}"))
        })
    }

    /// `record_signal(root, kind, now)`, written to the overlay.
    ///
    /// # Errors
    /// A store exception other than `NotFound`; the overlay write's `OSError`.
    pub(crate) fn record_signal(&self, now: f64) -> Result<(), PyErr> {
        let Some(s) = self.settings()? else {
            return Ok(());
        };
        if now - epoch(get(&s.data, "owner_signal_at")) < THROTTLE_SECS
            || now <= hold_until(&s.data)
        {
            return Ok(());
        }
        self.write_signal(&s, TURN_KIND, now, now)
    }

    /// `sync_signal(root, now)`, written to the overlay.
    ///
    /// # Errors
    /// As [`Signals::record_signal`].
    pub(crate) fn sync_signal(&self, now: f64) -> Result<(), PyErr> {
        let (at, kind) = self.last_signal(self.settings()?.as_ref());
        let Some(s) = self.settings()? else {
            return Ok(());
        };
        if at == 0.0 || at <= epoch(get(&s.data, "owner_signal_at")) {
            return Ok(());
        }
        self.write_signal(&s, &kind, at, now)
    }

    /// `_write_signal`: the `_signal_patch` fields, to the store or the overlay.
    fn write_signal(&self, s: &Settings, kind: &str, sig: f64, now: f64) -> Result<(), PyErr> {
        let mut patch = vec![
            ("owner_signal_at".to_owned(), PyValue::Str(iso_ms(sig))),
            (
                "owner_signal_kind".to_owned(),
                PyValue::Str(kind.to_owned()),
            ),
        ];
        if in_auto_from(&s.data)
            && (0.0..WINDOW_SECS).contains(&(now - sig))
            && sig > hold_until(&s.data)
        {
            patch.push(("user_state".into(), PyValue::Str("active".into())));
            patch.push(("user_state_at".into(), PyValue::Str(iso_ms(now))));
            patch.push((
                "user_state_by".into(),
                PyValue::Str(format!("{AUTO_PREFIX} owner activity ({kind})")),
            ));
        }
        let Some(overlay) = self.overlay.as_ref() else {
            return self.update(s, patch);
        };
        // #12291 W3c-5: the shadow overlay, never `store.update` on the live store.
        let mut all = match self.load_overlay() {
            Some(o) if get(&o, "base_version") == Some(&s.version) => match get(&o, "patch") {
                Some(PyValue::Dict(p)) => p.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        merge(&mut all, &patch);
        let doc = PyValue::Dict(vec![
            ("base_version".into(), s.version.clone()),
            ("patch".into(), PyValue::Dict(all)),
        ]);
        let shown = overlay.to_string_lossy().into_owned();
        let tmp = overlay.with_extension("json.tmp");
        std::fs::write(&tmp, dumps(&doc, None, true))
            .and_then(|()| std::fs::rename(&tmp, overlay))
            .map_err(|e| store_err(&PyStoreError::os(&shown, &e)))
    }

    /// `store.update("meta", "settings", patch, if_version=..., actor=...)`;
    /// `ds.Conflict` (a concurrent owner edit) wins and is no write.
    // #12599 PR 5: the live write the script makes.
    fn update(&self, s: &Settings, patch: Vec<(String, PyValue)>) -> Result<(), PyErr> {
        let actor = patch
            .iter()
            .find(|(k, _)| k == "user_state_by")
            .map(|(_, v)| py_str(v));
        match self.store.update(
            &PyValue::Str("meta".into()),
            &PyValue::Str("settings".into()),
            Some(&PyValue::Dict(patch)),
            Some(&s.version),
            actor.as_deref(),
        ) {
            Ok(_) | Err(PyStoreError::Conflict(_)) => Ok(()),
            Err(e) => Err(store_err(&e)),
        }
    }
}

/// `dict.update`: each key of `patch` replaces or extends `into`.
fn merge(into: &mut Vec<(String, PyValue)>, patch: &[(String, PyValue)]) {
    for (k, v) in patch {
        match into.iter_mut().find(|(x, _)| x == k) {
            Some(slot) => slot.1 = v.clone(),
            None => into.push((k.clone(), v.clone())),
        }
    }
}
