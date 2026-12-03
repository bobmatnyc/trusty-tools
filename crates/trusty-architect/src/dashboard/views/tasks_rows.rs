//! The `tasks.db` reads behind `dashboard_tasks.build`: the totals, the
//! agents, the children, the capped bricks and the unattributed projects.
//!
//! Why: `build` runs these queries in Python's order and needs their rows
//! with the transcript table filled as bricks are read.
//! What: [`read_rows`] (every query through `tasks_db::query`), [`Files`]
//! (`fref`: one row per transcript, with its chat link) and [`Brick`].
//! Test: `tasks_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 2.

use std::collections::BTreeMap;

use serde_json::Value;

use super::tasks_db::{int_col, quote, real, text_col};
use super::{ViewsError, dict, int, opt_text, text};
use crate::pyjson_load::PyValue;
use crate::tasks::timeline::Timeline;

/// Bricks kept per column.
pub const MAX_BRICKS: i64 = 200;
/// Bricks kept per unattributed project.
pub const MAX_UNATTR: i64 = 60;

pub(crate) fn float_or_null(v: Option<f64>) -> PyValue {
    v.map_or(PyValue::Null, PyValue::Float)
}

/// `{id: title}` of each newest incarnation (`tl.inc[tl.newest[id]]`).
pub(crate) fn newest_titles(tl: &Timeline) -> BTreeMap<String, String> {
    let newest: BTreeMap<&str, f64> = tl.newest().collect();
    tl.incarnations()
        .filter(|i| newest.get(i.id.as_str()) == Some(&i.open))
        .map(|i| (i.id.clone(), i.title.clone()))
        .collect()
}

/// The `files` table and the index of each transcript path in it.
pub(crate) struct Files<'a> {
    pub(crate) rows: Vec<PyValue>,
    pub(crate) index: BTreeMap<String, usize>,
    pub(crate) arch: &'a str,
    pub(crate) urls: BTreeMap<String, String>,
}

impl Files<'_> {
    /// `fref(path, project, kind, agent, what, tm, transcript)`.
    pub(crate) fn fref(&mut self, r: &[Value]) -> usize {
        let s = |i: usize| r.get(i).and_then(text_col).unwrap_or_default();
        let path = s(4);
        if let Some(i) = self.index.get(&path) {
            return *i;
        }
        let (project, kind, tm) = (s(5), s(6), s(9));
        let arch = project == self.arch;
        let url = if arch {
            Some("#view/chat".to_owned())
        } else {
            self.urls.get(&tm).cloned()
        };
        let label = if arch {
            "Architect chat (#view/chat)".to_owned()
        } else if url.is_some() {
            format!("Remote Control of {tm}")
        } else {
            String::new()
        };
        let agent = if kind == "agent" {
            s(7)
        } else {
            "PM main".to_owned()
        };
        self.rows.push(dict(vec![
            ("kind", text(kind)),
            ("agent", text(agent)),
            ("what", text(s(8))),
            ("project", text(project)),
            ("tm_session", text(tm)),
            ("transcript", text(s(10))),
            ("chat_url", opt_text(url.as_deref())),
            ("chat_label", text(label)),
        ]));
        self.index.insert(path, self.rows.len() - 1);
        self.rows.len() - 1
    }
}

const BR: &str = "SELECT col AS c0, quote(ts) AS c1, out_tokens AS c2, task_id AS c3, path AS c4, project AS c5, kind AS c6, agent AS c7, what AS c8, tm AS c9, transcript AS c10 FROM (SELECT m.col, m.ts, m.out_tokens, m.task_id, f.path, f.project, f.kind, f.agent, f.what, f.tm, f.transcript, row_number() OVER (PARTITION BY {part} ORDER BY m.ts DESC, m.msg_id) AS rn FROM msgs m JOIN files f ON f.id=m.file_id WHERE m.ts >= {since} AND {cond}) WHERE rn <= {n} ORDER BY ts DESC, rn";
const JOIN: &str = "FROM msgs m JOIN files f ON f.id=m.file_id";

/// One brick: `{at, tokens, f[, t]}` with `f` still the build-time index.
pub(crate) struct Brick {
    pub(crate) at: PyValue,
    pub(crate) tokens: i64,
    pub(crate) f: usize,
    pub(crate) t: Option<PyValue>,
}

impl Brick {
    pub(crate) fn value(&self, remap: &BTreeMap<usize, usize>) -> PyValue {
        let f = remap.get(&self.f).copied().unwrap_or_default();
        let mut v = vec![
            ("at", self.at.clone()),
            ("tokens", int(self.tokens)),
            ("f", int(i64::try_from(f).unwrap_or(i64::MAX))),
        ];
        v.extend(self.t.clone().map(|t| ("t", t)));
        dict(v)
    }
}

/// `(count, sum(out_tokens), max(ts))` of one column.
pub(crate) type Tot = (i64, i64, Option<f64>);

/// One unattributed project: its sort key, head fields and bricks.
pub(crate) struct Unattr {
    pub(crate) last: f64,
    pub(crate) project: String,
    pub(crate) head: Vec<(&'static str, PyValue)>,
    pub(crate) bricks: Vec<Brick>,
}

/// The rows `build` reads from `tasks.db`.
#[derive(Default)]
pub(crate) struct Rows {
    pub(crate) tot: BTreeMap<Option<String>, Tot>,
    pub(crate) agents: BTreeMap<String, Vec<(String, PyValue)>>,
    pub(crate) kids: BTreeMap<String, Vec<(f64, String, PyValue)>>,
    pub(crate) bricks: BTreeMap<String, Vec<Brick>>,
    pub(crate) unattr: Vec<Unattr>,
}

fn s_at(r: &[Value], i: usize) -> String {
    r.get(i).and_then(text_col).unwrap_or_default()
}

pub(crate) fn v_at(r: &[Value], i: usize) -> &Value {
    r.get(i).unwrap_or(&Value::Null)
}

/// The `build` queries, in Python's order; `files` collects the
/// transcripts as bricks are read.
pub(crate) fn read_rows(
    q: &dyn Fn(String) -> Result<Vec<Vec<Value>>, ViewsError>,
    sv: &str,
    titles: &BTreeMap<String, String>,
    files: &mut Files<'_>,
) -> Result<Rows, ViewsError> {
    let mut rows = Rows::default();
    let tot_sql = format!(
        "SELECT col AS c0, count(*) AS c1, sum(out_tokens) AS c2, quote(max(ts)) AS c3 FROM msgs WHERE ts >= {sv} GROUP BY col"
    );
    for r in q(tot_sql)? {
        let t = (
            int_col(v_at(&r, 1)),
            int_col(v_at(&r, 2)),
            real(v_at(&r, 3)),
        );
        rows.tot.insert(text_col(v_at(&r, 0)), t);
    }
    let ag_sql = format!(
        "SELECT m.col AS c0, CASE WHEN f.kind='agent' THEN f.agent ELSE 'PM main' END AS c1, count(*) AS c2 {JOIN} WHERE m.ts >= {sv} AND m.col IS NOT NULL GROUP BY 1, 2"
    );
    for r in q(ag_sql)? {
        let e = rows.agents.entry(s_at(&r, 0)).or_default();
        let (label, n) = (s_at(&r, 1), int(int_col(v_at(&r, 2))));
        match e.iter_mut().find(|(k, _)| *k == label) {
            Some(slot) => slot.1 = n,
            None => e.push((label, n)),
        }
    }
    let kid_sql = format!(
        "SELECT m.col AS c0, f.tm AS c1, m.task_id AS c2, count(*) AS c3, sum(m.out_tokens) AS c4, quote(max(m.ts)) AS c5 {JOIN} WHERE m.ts >= {sv} AND m.col IS NOT NULL GROUP BY 1, 2, 3"
    );
    for r in q(kid_sql)? {
        let (pm, last) = (s_at(&r, 2), real(v_at(&r, 5)));
        let title: String = titles
            .get(&pm)
            .map(|t| t.chars().take(90).collect())
            .unwrap_or_default();
        let kid = dict(vec![
            ("id", text(pm.clone())),
            ("session", text(s_at(&r, 1))),
            ("count", int(int_col(v_at(&r, 3)))),
            ("tokens", int(int_col(v_at(&r, 4)))),
            ("last", float_or_null(last)),
            ("title", text(title)),
        ]);
        let e = rows.kids.entry(s_at(&r, 0)).or_default();
        e.push((last.unwrap_or(0.0), pm, kid));
    }
    let br = |part: &str, cond: &str, n: i64| {
        BR.replace("{part}", part)
            .replace("{cond}", cond)
            .replace("{since}", sv)
            .replace("{n}", &n.to_string())
    };
    for r in q(br("m.col", "m.col IS NOT NULL", MAX_BRICKS))? {
        let b = Brick {
            at: float_or_null(real(v_at(&r, 1))),
            tokens: int_col(v_at(&r, 2)),
            f: files.fref(&r),
            t: Some(text(s_at(&r, 3))),
        };
        rows.bricks.entry(s_at(&r, 0)).or_default().push(b);
    }
    let mut ub: BTreeMap<String, Vec<Brick>> = BTreeMap::new();
    for r in q(br("f.project", "m.col IS NULL", MAX_UNATTR))? {
        let b = Brick {
            at: float_or_null(real(v_at(&r, 1))),
            tokens: int_col(v_at(&r, 2)),
            f: files.fref(&r),
            t: None,
        };
        ub.entry(s_at(&r, 5)).or_default().push(b);
    }
    let ul_sql = format!(
        "SELECT f.project AS c0, count(*) AS c1, sum(m.out_tokens) AS c2, quote(max(m.ts)) AS c3 {JOIN} WHERE m.ts >= {sv} AND m.col IS NULL GROUP BY f.project"
    );
    for r in q(ul_sql)? {
        let project = s_at(&r, 0);
        let tm_sql = format!(
            "SELECT tm AS c0 FROM files WHERE project={} AND tm != '' LIMIT 1",
            quote(&project)
        );
        let tm = q(tm_sql)?.first().map(|x| s_at(x, 0)).unwrap_or_default();
        let last = real(v_at(&r, 3));
        rows.unattr.push(Unattr {
            last: last.unwrap_or(0.0),
            head: vec![
                ("project", text(project.clone())),
                ("tm_session", text(tm)),
                ("count", int(int_col(v_at(&r, 1)))),
                ("tokens", int(int_col(v_at(&r, 2)))),
                ("last", float_or_null(last)),
            ],
            bricks: ub.remove(&project).unwrap_or_default(),
            project,
        });
    }
    rows.unattr.sort_by(|a, b| {
        b.last
            .total_cmp(&a.last)
            .then_with(|| a.project.cmp(&b.project))
    });
    Ok(rows)
}
