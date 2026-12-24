//! Building and creating instruction records: codes, the bright line, sources, history (#12283).
//!
//! Why: every write goes through the same checks: an instruction is a way to
//! behave with no finish line (owner ruling, the "can this be marked done?"
//! test), it cites at least one verified or relayed owner source (IN-6), and
//! its code is never reused.
//! What: [`next_code`] (`IN` + 4 hex, one past every code in the registry and
//! the store), [`check_class`], [`build_sources`], [`new_doc`] and [`create`];
//! [`register`] and [`append_log`] write the registry and the history log;
//! [`check_schema`] runs the dashboard schema.
//! Test: `instructions_steps_match_python_goldens` (the `create` steps).

use super::sources::verify;
use super::{
    Ctx, InstructionsError, MAX_TAGS, R, append, dict, int, is_code, list, refuse, s, text,
};
use crate::dashboard::store::py::{PyStoreError, sorted, to_json};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{collapse_space, strip};
use crate::pyval::{dumps, get, py_str, repr, truthy};

/// The bright-line test, quoted in every refusal (`CLASS_TEST`).
pub(crate) const CLASS_TEST: &str = "Test: \"Can this be marked done?\" Yes = it is a task. No = it is an instruction. An instruction is a way to behave: it has no finish line and still applies after any piece of work is done. A task is a request to do a thing and can be marked done. A message holding both is split: the behaviour part becomes an instruction, the work part a task";
const TASK_COMMANDS: &str = "File it as a task: python3 scripts/datg.py --project local/il add T --goal <G id> --title '<ask>' and python3 scripts/dashboard-db.py create items T --json '<task item>'";

/// Every code number in the registry; a missing registry holds none.
///
/// Why: the registry is what keeps a burned code from being reissued, so a
/// registry that cannot be read must stop `next_code`, not read as empty.
/// What: `numbers()`'s registry half. A missing file is empty (the
/// prototype's `os.path.isfile` check); any other read error, bytes that are
/// not UTF-8, or a line that is not a row with a hex `id` fails with exit 1,
/// where the prototype raises and exits 1 with a traceback.
/// Test: `instructions_unreadable_registry_fails_closed`.
fn registry_numbers(path: &str) -> R<Vec<u32>> {
    // #12283: a read or parse failure fails closed; only NotFound is empty.
    let body = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(PyStoreError::os(path, &e).into()),
    };
    let bad = |n: usize, why: &str| InstructionsError::Uncaught(format!("{path} line {n}: {why}"));
    let body = String::from_utf8(body).map_err(|e| {
        let at = e.utf8_error().valid_up_to();
        InstructionsError::Uncaught(format!("{path}: not UTF-8 at byte {at}"))
    })?;
    let mut used = Vec::new();
    for (i, line) in body.lines().enumerate() {
        if strip(line).is_empty() {
            continue;
        }
        let row = loads(line).map_err(|e| bad(i + 1, &e.py_str()))?;
        let id = match get(&row, "id") {
            Some(PyValue::Str(id)) => id,
            _ => return Err(bad(i + 1, "no string \"id\"")),
        };
        let n = id.get(2..).and_then(|h| u32::from_str_radix(h, 16).ok());
        used.push(n.ok_or_else(|| bad(i + 1, &format!("bad code {id:?}")))?);
    }
    Ok(used)
}

/// Every code number used, in the registry or the store.
fn numbers(ctx: &Ctx) -> R<Vec<u32>> {
    let mut used = registry_numbers(&ctx.registry)?;
    for d in ctx.docs("instructions")? {
        if is_code(&d.id) {
            used.extend(u32::from_str_radix(&d.id[2..], 16).ok());
        }
    }
    Ok(used)
}

/// `next_code()`: one past the highest code ever used; codes never wrap.
pub(crate) fn next_code(ctx: &Ctx) -> R<String> {
    let n = numbers(ctx)?.into_iter().max().map_or(0, |m| m + 1);
    if n > 0xFFFF {
        return refuse("instruction codes exhausted (INffff reached); codes never wrap");
    }
    Ok(format!("IN{n:04x}"))
}

/// `register(code, title, scope)`: one registry line.
pub(crate) fn register(ctx: &Ctx, code: &str, doc: &PyValue) -> R<()> {
    let row = dict(vec![
        ("id", s(code)),
        ("title", get(doc, "title").cloned().unwrap_or(PyValue::Null)),
        ("scope", get(doc, "scope").cloned().unwrap_or(PyValue::Null)),
        ("created", s(&ctx.now())),
    ]);
    append(&ctx.registry, &dumps(&row, None, false), false)
}

/// `append_log(code, entry, **extra)`: one sorted-key log line, fsynced.
pub(crate) fn append_log(
    ctx: &Ctx,
    code: &str,
    entry: &PyValue,
    extra: Vec<(&str, PyValue)>,
) -> R<()> {
    let mut pairs = vec![("code".to_owned(), s(code))];
    if let PyValue::Dict(e) = entry {
        pairs.extend(e.iter().cloned());
    }
    pairs.extend(extra.into_iter().map(|(k, v)| (k.to_owned(), v)));
    append(
        &ctx.paths.log,
        &dumps(&sorted(&PyValue::Dict(pairs)), None, false),
        true,
    )
}

/// `check_schema(code, data)`: the first four schema errors, refused.
pub(crate) fn check_schema(ctx: &Ctx, code: &str, data: &PyValue) -> R<()> {
    let errs = crate::dashboard::schema_check::script::validate(
        &ctx.schema_dir,
        "instructions",
        code,
        &to_json(data),
    )
    .map_err(|e| InstructionsError::Store(PyStoreError::Schema(e.to_string())))?;
    if errs.is_empty() {
        return Ok(());
    }
    let more = if errs.len() > 4 {
        format!(" (+{} more)", errs.len() - 4)
    } else {
        String::new()
    };
    refuse(errs[..errs.len().min(4)].join("; ") + &more)
}

/// `check_class(spec, have_applies)`: refuse a spec that can be marked done; the `applies_when` text.
pub(crate) fn check_class(spec: &PyValue, have_applies: Option<&PyValue>) -> R<String> {
    let params_done = matches!(get(spec, "params"), Some(p @ PyValue::Dict(_)) if get(p, "done_when").is_some_and(truthy));
    if get(spec, "done_when").is_some_and(truthy) || params_done {
        return refuse(format!(
            "an instruction has no finish line, so done_when is refused. {CLASS_TEST}. {TASK_COMMANDS}"
        ));
    }
    match get(spec, "can_be_marked_done") {
        Some(PyValue::Bool(true)) => {
            return refuse(format!(
                "refused: can_be_marked_done is true, so this is a task, not an instruction. {CLASS_TEST}. {TASK_COMMANDS}"
            ));
        }
        Some(PyValue::Bool(false)) => {}
        _ => {
            return refuse(format!(
                "state can_be_marked_done: false explicitly (the classification is a recorded decision). {CLASS_TEST}"
            ));
        }
    }
    let applies = match get(spec, "applies_when").or(have_applies) {
        Some(PyValue::Str(a)) if !strip(a).is_empty() => a,
        _ => {
            return refuse(
                "applies_when is required: a short trigger or situation the behaviour applies in (for example 'every Architect pass')",
            );
        }
    };
    if strip(applies).chars().count() > 200 || applies.contains('\n') {
        return refuse("applies_when is one line of at most 200 characters");
    }
    Ok(strip(applies).to_owned())
}

/// One verified source and the private reason its check gave.
pub(crate) struct Built {
    pub(crate) src: PyValue,
    pub(crate) why: String,
}

/// `usable(src)`: verified or relayed.
pub(crate) fn usable(src: &PyValue) -> bool {
    let state = get(src, "verified").map(|v| text(v, "state")).unwrap_or("");
    matches!(state, "verified" | "relayed")
}

/// `cite.channel` values the instructions schema allows.
const CHANNELS: [&str; 4] = ["chat", "pane", "dashboard", "palace"];
/// `source.role` values the instructions schema allows.
const ROLES: [&str; 3] = ["origin", "sharpens", "confirms"];

/// Refuses source `i`'s `field` unless it is one of `allowed`.
/// Test: `instructions_source_refusals_leave_every_file_unchanged`.
fn one_of(i: usize, field: &str, value: Option<&PyValue>, allowed: &[&str]) -> R<()> {
    if matches!(value, Some(PyValue::Str(v)) if allowed.contains(&v.as_str())) {
        return Ok(());
    }
    refuse(format!(
        "source {}: {field} {} must be one of {}",
        i + 1,
        value.map_or_else(|| "None".to_owned(), repr),
        allowed.join(", ")
    ))
}

/// `build_sources(specs, first_sid, rev)`: verify each given source and number it.
pub(crate) fn build_sources(ctx: &Ctx, specs: &[PyValue], first: i64, rev: i64) -> R<Vec<Built>> {
    let mut out = Vec::new();
    for (i, sp) in specs.iter().enumerate() {
        let quote = match (get(sp, "cite"), get(sp, "quote")) {
            (Some(PyValue::Dict(_)), Some(PyValue::Str(q))) if !q.is_empty() => q,
            _ => {
                return refuse(format!(
                    "source {}: needs cite {{channel, ref, ts}} and a non-empty verbatim quote",
                    i + 1
                ));
            }
        };
        let cite = get(sp, "cite").cloned().unwrap_or(PyValue::Null);
        // #14222: name the allowed values before the source is verified.
        one_of(i, "cite.channel", get(&cite, "channel"), &CHANNELS)?;
        if let Some(role) = get(sp, "role") {
            one_of(i, "role", Some(role), &ROLES)?;
        }
        let quote = collapse_space(quote);
        let mut pairs = vec![
            ("sid", s(&format!("s{}", first + i as i64))),
            ("cite", cite.clone()),
            ("quote", s(&quote)),
            (
                "role",
                get(sp, "role").cloned().unwrap_or_else(|| s("sharpens")),
            ),
            ("added_in_rev", int(rev)),
            ("quote_sha256", s(&super::cite::quote_sha256(&quote))),
        ];
        let v = verify(ctx, &dict(pairs.clone()), None);
        let kept = ["state", "at", "by", "step"]
            .into_iter()
            .filter_map(|k| get(&v, k).map(|x| (k, x.clone())))
            .collect();
        let state = text(&v, "state");
        let recorded = text(&cite, "channel") == "palace" || text(sp, "trust") == "recorded";
        let trust = if recorded {
            "recorded"
        } else if state == "relayed" {
            "relayed"
        } else {
            "direct"
        };
        pairs.push(("verified", dict(kept)));
        pairs.push(("trust", s(trust)));
        if let Some(note) = get(sp, "note").filter(|n| truthy(n)) {
            pairs.push(("note", note.clone()));
        }
        out.push(Built {
            src: dict(pairs),
            why: text(&v, "why").to_owned(),
        });
    }
    Ok(out)
}

/// The sid of a source.
pub(crate) fn sid(src: &PyValue) -> PyValue {
    get(src, "sid").cloned().unwrap_or(PyValue::Null)
}

/// `history_entry(...)`: one history row.
#[allow(clippy::too_many_arguments)] // the prototype's signature, one field each
pub(crate) fn history_entry(
    ctx: &Ctx,
    rev: i64,
    change: &str,
    (before, after): (PyValue, PyValue),
    basis: Vec<PyValue>,
    call: &str,
    rationale: Option<&PyValue>,
    reason: Option<&PyValue>,
    by: &PyValue,
) -> PyValue {
    let rationale = rationale
        .filter(|r| truthy(r))
        .cloned()
        .unwrap_or_else(|| s(change));
    let mut pairs = vec![
        ("rev", int(rev)),
        ("at", s(&ctx.now())),
        ("by", by.clone()),
        ("change", s(change)),
        ("text_before", before),
        ("text_after", after),
        ("basis", PyValue::List(basis)),
        (
            "classification",
            dict(vec![
                ("call", s(call)),
                ("decided_by", by.clone()),
                ("rationale", rationale),
            ]),
        ),
    ];
    if let Some(r) = reason.filter(|r| truthy(r)) {
        pairs.push(("reason", r.clone()));
    }
    dict(pairs)
}

/// The `[[sid, state], ...]` list a create answers with.
pub(crate) fn sid_states(doc: &PyValue) -> PyValue {
    PyValue::List(
        list(doc, "sources")
            .iter()
            .map(|x| {
                PyValue::List(vec![
                    sid(x),
                    s(get(x, "verified").map(|v| text(v, "state")).unwrap_or("")),
                ])
            })
            .collect(),
    )
}

/// `new_doc(spec, supersedes)`: the full record for a create or supersede spec; not written.
pub(crate) fn new_doc(ctx: &Ctx, spec: &PyValue, supersedes: Vec<PyValue>) -> R<PyValue> {
    for k in ["title", "text", "scope"] {
        if !get(spec, k).is_some_and(truthy) {
            return refuse(format!("create: {k} is required"));
        }
    }
    let applies = check_class(spec, None)?;
    if list(spec, "tags").len() > MAX_TAGS {
        return refuse(format!("at most {MAX_TAGS} tags"));
    }
    let built = build_sources(ctx, list(spec, "sources"), 1, 1)?;
    if built.is_empty() {
        return refuse(
            "missing field sources: an instruction needs at least one cited source (IN-6); run `instructions.py create --help` for the spec and an example",
        );
    }
    let migrated = get(spec, "migrated").is_some_and(truthy);
    if !migrated && !built.iter().any(|b| usable(&b.src)) {
        let bad: Vec<String> = built
            .iter()
            .map(|b| {
                let step = get(&b.src, "verified")
                    .and_then(|v| get(v, "step"))
                    .map_or_else(|| "None".to_owned(), py_str);
                format!("{}: {step}: {}", py_str(&sid(&b.src)), b.why)
            })
            .collect();
        return refuse(format!(
            "no verified or relayed owner source (IN-6): {}",
            bad.join("; ")
        ));
    }
    let t = s(&ctx.now());
    let mut notes: Vec<PyValue> = list(spec, "architect_notes")
        .iter()
        .map(|n| dict(vec![("at", t.clone()), ("text", n.clone())]))
        .collect();
    if migrated {
        notes.push(dict(vec![("at", t.clone()), ("text", s("migrated"))]));
    }
    let field = |k: &str| get(spec, k).cloned().unwrap_or(PyValue::Null);
    let sources: Vec<PyValue> = built.into_iter().map(|b| b.src).collect();
    let basis = sources.iter().map(sid).collect();
    let mut pairs = vec![
        ("title", field("title")),
        ("text", field("text")),
        (
            "kind",
            get(spec, "kind").cloned().unwrap_or_else(|| s("note")),
        ),
        ("scope", field("scope")),
        ("status", s("active")),
        ("rev", int(1)),
        ("confirmed", PyValue::Null),
        ("sources", PyValue::List(sources)),
        ("supersedes", PyValue::List(supersedes)),
        ("superseded_by", PyValue::List(Vec::new())),
        ("ended_by", PyValue::Null),
        ("outcomes", PyValue::List(Vec::new())),
        ("architect_notes", PyValue::List(notes)),
        ("conflicts", PyValue::List(Vec::new())),
        ("reconciled_through", field("reconciled_through")),
        ("owner_action", PyValue::Null),
        ("applies_when", s(&applies)),
        ("can_be_marked_done", PyValue::Bool(false)),
        ("created", t.clone()),
        ("updated", t),
    ];
    for k in ["params", "tags", "effective"] {
        if let Some(v) = get(spec, k).filter(|v| truthy(v)) {
            pairs.push((k, v.clone()));
        }
    }
    let entry = history_entry(
        ctx,
        1,
        "create",
        (PyValue::Null, field("text")),
        basis,
        "create",
        get(spec, "rationale"),
        get(spec, "reason"),
        &s("Architect"),
    );
    pairs.push(("history", PyValue::List(vec![entry])));
    Ok(dict(pairs))
}

/// The first history entry of a record.
pub(crate) fn first_history(doc: &PyValue) -> PyValue {
    list(doc, "history")
        .first()
        .cloned()
        .unwrap_or(PyValue::Null)
}

/// `create(spec, dry_run)`: write a new record under the next code.
pub(crate) fn create(ctx: &Ctx, spec: &PyValue, dry_run: bool) -> R<PyValue> {
    let _lock = ctx.lock()?;
    let code = next_code(ctx)?;
    let doc = new_doc(ctx, spec, Vec::new())?;
    check_schema(ctx, &code, &doc)?;
    if dry_run {
        return Ok(dict(vec![
            ("code", s(&code)),
            ("dry_run", PyValue::Bool(true)),
            ("sources", sid_states(&doc)),
        ]));
    }
    register(ctx, &code, &doc)?;
    let r = ctx.store.set(
        &s("instructions"),
        &s(&code),
        Some(&doc),
        Some(&int(0)),
        Some(&ctx.actor),
    )?;
    append_log(ctx, &code, &first_history(&doc), Vec::new())?;
    Ok(dict(vec![
        ("code", s(&code)),
        ("version", version(r.version)),
        ("sources", sid_states(&doc)),
    ]))
}

/// A write's version as a value.
pub(crate) fn version(v: Option<crate::pyjson_load::PyInt>) -> PyValue {
    v.map_or(PyValue::Null, PyValue::Int)
}
