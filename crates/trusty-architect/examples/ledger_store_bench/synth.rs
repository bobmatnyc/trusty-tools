//! The bench's seeded synthetic ledger state, its sweeps, and the entry and
//! row encoding the two database stores share.
//!
//! Why: the storage comparison must load the same state into every backend,
//! with the v1 shapes, from a seed, and without reading any live state.
//! What: [`state`] builds a v1 state of `files` entries and `rows` rows;
//! every path, entry, row key and count is a pure function of the seed and
//! an index, so a child process rebuilds any sweep without the state.
//! [`sweep`] and [`apply`] are one refresh's change. [`Known`] and [`Plan`]
//! give the database stores a diff of what a save must write.
//! Test: run time; the bench exits 1 when a backend's round trip differs.

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hasher as _};
use std::path::Path;

use serde_json::{Map, Value, json};
use trusty_architect::tasks::track::token_ledger::{Counts, FileState};
use trusty_architect::tasks::track::token_store::{
    STATE_V, StateView, TokenState, TokenStoreError, parse_v1,
};

/// Row key space: a prime, so `i * ROW_STRIDE % ROW_KEY_SPACE` is one to one.
pub const ROW_KEY_SPACE: u64 = 99_991;
const ROW_STRIDE: u64 = 7_919;
/// About 2026-11-30; every synthetic time is in the week after it.
const BASE_EPOCH: u64 = 1_796_000_000;
const WEEK_S: u64 = 7 * 86_400;
const HOURS: u64 = 14 * 24;
const TASKS: u64 = 3_000;
const EFFORTS: [&str; 4] = ["high", "medium", "low", "unknown"];
const ENTRY_SALT: u64 = 0x0E17;
const ROW_SALT: u64 = 0x0A0B;
const SWEEP_SALT: u64 = 0x5EE9;

/// The size of the synthetic state.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    /// Per-file entries.
    pub files: usize,
    /// Rows.
    pub rows: usize,
    /// The seed every value derives from.
    pub seed: u64,
}

/// splitmix64: small, seeded and the same on every host.
pub struct Rng(u64);

impl Rng {
    /// A generator at `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn step(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in `0..n` (`n` of 0 reads as 1).
    pub fn below(&mut self, n: u64) -> u64 {
        self.step() % n.max(1)
    }
}

/// One seed per `(seed, a, b)`.
fn mix(seed: u64, a: u64, b: u64) -> u64 {
    let k = seed ^ a.wrapping_mul(0xA24B_AED4_963E_E407) ^ b.wrapping_mul(0x9FB2_1C65_1E98_DF25);
    Rng::new(k).step()
}

/// A time in the synthetic week, with a microsecond fraction.
fn epoch_frac(r: &mut Rng) -> f64 {
    (BASE_EPOCH + r.below(WEEK_S)) as f64 + r.below(1_000_000) as f64 / 1e6
}

fn task_id(r: &mut Rng) -> String {
    format!("task-{:05}", r.below(TASKS))
}

/// Two of every five files are main transcripts; the rest are subagents.
fn is_main(i: usize) -> bool {
    i % 5 < 2
}

/// The transcript path of file `i`; a subagent sits under its main session.
pub fn path_of(i: usize) -> String {
    let root = "/synthetic/claude/projects/-synthetic-workspace-org-project";
    if is_main(i) {
        format!("{root}-{:03}/session-{i:05}.jsonl", i % 40)
    } else {
        let parent = i - i % 5;
        format!(
            "{root}-{:03}/session-{parent:05}/subagents/agent-{i:05}.jsonl",
            parent % 40
        )
    }
}

/// File `i`'s v1 entry at `version` (0 for the initial state). Keys follow
/// the script's `PERSIST` set; optional keys are sometimes absent, `ino` is
/// sometimes null, and `skip` is sometimes the integer 0.
fn entry(seed: u64, i: usize, version: u64) -> Value {
    let mut r = Rng::new(mix(seed ^ ENTRY_SALT, i as u64, version));
    let main = is_main(i);
    let mut m = Map::new();
    m.insert("kind".into(), json!(if main { "main" } else { "sub" }));
    m.insert("off".into(), json!(r.below(8_000_000)));
    let ino = if r.below(50) == 0 {
        Value::Null
    } else {
        json!(1_000_000 + r.below(1 << 40))
    };
    m.insert("ino".into(), ino);
    let last = if r.below(10) == 0 {
        json!([])
    } else {
        json!([format!("msg-{:08}", r.below(100_000_000))])
    };
    m.insert("last".into(), last);
    m.insert("mtime".into(), json!(epoch_frac(&mut r)));
    if r.below(10) != 0 {
        m.insert("hi".into(), json!(epoch_frac(&mut r)));
    }
    match r.below(5) {
        0 => {
            m.insert("skip".into(), json!(0));
        }
        1 => {
            m.insert("skip".into(), json!(epoch_frac(&mut r)));
        }
        _ => {}
    }
    if main {
        if r.below(10) < 7 {
            let ts = BASE_EPOCH + r.below(WEEK_S);
            m.insert("cur".into(), json!([ts, task_id(&mut r)]));
        }
        let n = r.below(9);
        let tl: Vec<Value> = (0..n)
            .map(|_| json!([BASE_EPOCH + r.below(WEEK_S), task_id(&mut r)]))
            .collect();
        m.insert("tl".into(), Value::Array(tl));
    } else if r.below(10) != 0 {
        m.insert("bind".into(), json!(task_id(&mut r)));
        m.insert("bound".into(), json!(true));
    }
    Value::Object(m)
}

/// `%Y-%m-%dT%H` of epoch `t`.
fn hour_key(t: u64) -> String {
    let at = i64::try_from(t).unwrap_or(0);
    chrono::DateTime::from_timestamp(at - at.rem_euclid(3600), 0)
        .map(|d| d.format("%Y-%m-%dT%H").to_string())
        .unwrap_or_default()
}

/// Row `i`'s key, `hour|session|task|effort`; distinct for every
/// `i < ROW_KEY_SPACE` because the session number is.
pub fn row_key(seed: u64, i: u64) -> String {
    let mut r = Rng::new(mix(seed ^ ROW_SALT, i, 0));
    let session = i.wrapping_mul(ROW_STRIDE) % ROW_KEY_SPACE;
    let hour = hour_key(BASE_EPOCH + r.below(HOURS) * 3600);
    let task = if r.below(8) == 0 {
        "unattributed".to_owned()
    } else {
        task_id(&mut r)
    };
    let effort = EFFORTS[r.below(EFFORTS.len() as u64) as usize];
    format!("{hour}|session-{session:05}|{task}|{effort}")
}

/// Seven counts: in, out, cc5, cc1h, read, turns, thinking.
fn counts(r: &mut Rng, scale: u64) -> Counts {
    let mut c = |n: u64| i64::try_from(r.below(n * scale)).unwrap_or(0);
    vec![
        c(4_000),
        c(20_000),
        c(50_000),
        c(80_000),
        c(2_000_000),
        c(40),
        c(5_000),
    ]
}

/// Parses a v1 document of `files` and `rows` with the store's own parser.
fn parse_doc(
    files: Map<String, Value>,
    rows: Map<String, Value>,
) -> Result<TokenState, TokenStoreError> {
    let doc = json!({"v": STATE_V, "files": files, "rows": rows});
    parse_v1(doc.to_string().as_bytes(), Path::new("synthetic"))
}

/// The initial synthetic state.
///
/// # Errors
/// The store's parser refused the generated document (a generator bug).
pub fn state(shape: Shape) -> Result<TokenState, TokenStoreError> {
    let files: Map<String, Value> = (0..shape.files)
        .map(|i| (path_of(i), entry(shape.seed, i, 0)))
        .collect();
    let rows: Map<String, Value> = (0..shape.rows as u64)
        .map(|i| {
            let mut r = Rng::new(mix(shape.seed ^ ROW_SALT, i, 1));
            (row_key(shape.seed, i), json!(counts(&mut r, 1)))
        })
        .collect();
    parse_doc(files, rows)
}

/// One refresh's change: replaced file entries and row increments.
pub struct Sweep {
    /// `(path, new entry)`.
    pub files: Vec<(String, FileState)>,
    /// `(row key, increment)`; a key not in the state is a new row.
    pub rows: Vec<(String, Counts)>,
}

/// Refresh `it`'s sweep: `changed` file entries rewritten at version
/// `it + 1`, and `incs` row increments, one in ten on a new row.
///
/// # Errors
/// The store's parser refused the generated entries (a generator bug).
pub fn sweep(shape: Shape, it: u64, changed: usize, incs: usize) -> Result<Sweep, TokenStoreError> {
    let mut r = Rng::new(mix(shape.seed ^ SWEEP_SALT, it, 0));
    let mut files = Map::new();
    for _ in 0..changed {
        let i = r.below(shape.files as u64) as usize;
        files.insert(path_of(i), entry(shape.seed, i, it + 1));
    }
    let st = parse_doc(files, Map::new())?;
    let new = incs.div_ceil(10) as u64;
    let rows = (0..incs as u64)
        .map(|j| {
            let i = if j < new {
                shape.rows as u64 + it * new + j
            } else {
                r.below(shape.rows as u64)
            };
            (row_key(shape.seed, i), counts(&mut r, 1))
        })
        .collect();
    Ok(Sweep {
        files: st.files.into_iter().collect(),
        rows,
    })
}

/// The highest row index [`sweep`] uses over `iters` refreshes, plus one.
pub fn row_indexes_used(shape: Shape, iters: u64, incs: usize) -> u64 {
    shape.rows as u64 + iters * incs.div_ceil(10) as u64
}

/// Applies `sw` to `state`, as the ledger's sweep would.
pub fn apply(state: &mut TokenState, sw: &Sweep) {
    for (path, fs) in &sw.files {
        state.files.insert(path.clone(), fs.clone());
    }
    for (key, inc) in &sw.rows {
        let row = state.rows.entry(key.clone()).or_insert_with(|| vec![0; 7]);
        for (a, b) in row.iter_mut().zip(inc) {
            *a += b;
        }
    }
}

/// An entry's stored form: its v1 JSON object (the fields are crate-private,
/// so serde is the only public encoding).
pub fn encode_entry(fs: &FileState) -> Result<String, TokenStoreError> {
    serde_json::to_string(fs).map_err(|e| TokenStoreError::Io(format!("encode entry: {e}")))
}

/// A row's stored form: its counts as little-endian `i64`s.
pub fn pack(c: &[i64]) -> Vec<u8> {
    c.iter().flat_map(|n| n.to_le_bytes()).collect()
}

/// The counts of a packed row.
///
/// # Errors
/// [`TokenStoreError::Corrupt`] when the length is not a multiple of 8.
pub fn unpack(b: &[u8], at: &Path) -> Result<Counts, TokenStoreError> {
    if !b.len().is_multiple_of(8) {
        return Err(TokenStoreError::Corrupt {
            path: at.display().to_string(),
            detail: format!("a row of {} bytes", b.len()),
        });
    }
    let word = |c: &[u8]| {
        let mut a = [0u8; 8];
        a.copy_from_slice(c);
        i64::from_le_bytes(a)
    };
    Ok(b.chunks_exact(8).map(word).collect())
}

fn fingerprint(b: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(b);
    h.finish()
}

/// Builds a v1 document from stored entries, so the store's own parser
/// (and its entry checks) turns them back into [`FileState`]s.
pub struct DocBuilder {
    text: String,
    first: bool,
}

impl DocBuilder {
    /// An empty document with room for `cap` bytes.
    pub fn new(cap: usize) -> Self {
        let mut text = String::with_capacity(cap + 32);
        text.push_str("{\"v\":1,\"files\":{");
        Self { text, first: true }
    }

    /// Adds one stored entry.
    pub fn push(&mut self, path: &str, entry: &str) -> Result<(), TokenStoreError> {
        if !self.first {
            self.text.push(',');
        }
        self.first = false;
        let key = serde_json::to_string(path).map_err(|e| TokenStoreError::Io(e.to_string()))?;
        self.text.push_str(&key);
        self.text.push(':');
        self.text.push_str(entry);
        Ok(())
    }

    /// The state: the parsed entries and `rows`.
    pub fn finish(
        mut self,
        rows: BTreeMap<String, Counts>,
        at: &Path,
    ) -> Result<TokenState, TokenStoreError> {
        self.text.push_str("},\"rows\":{}}");
        let mut st = parse_v1(self.text.as_bytes(), at)?;
        st.rows = rows;
        Ok(st)
    }
}

/// What a save writes: upserts with their fingerprints, and deletions.
#[derive(Default)]
pub struct Plan {
    /// Empty the tables first (the store has not read them since it opened).
    pub clear: bool,
    /// `(path, entry JSON, fingerprint)`.
    pub put_files: Vec<(String, String, u64)>,
    /// Paths to delete.
    pub del_files: Vec<String>,
    /// `(row key, packed counts, fingerprint)`.
    pub put_rows: Vec<(String, Vec<u8>, u64)>,
    /// Row keys to delete.
    pub del_rows: Vec<String>,
}

/// Why: the trait saves a whole state; a database store should write only
/// what changed, which needs the stored state's shape.
/// What: a fingerprint of every stored entry and row, as of the last load
/// or save. `synced` is false until the store has read or written all of
/// it. One writer is assumed, as `JsonFileStore::exclusive` gives.
#[derive(Default)]
pub struct Known {
    synced: bool,
    files: HashMap<String, u64>,
    rows: HashMap<String, u64>,
}

impl Known {
    /// Whether a load must record fingerprints.
    pub fn needs_prime(&self) -> bool {
        !self.synced
    }

    /// Forgets everything before a priming load.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Records a stored entry during a priming load.
    pub fn note_file(&mut self, path: &str, entry: &[u8]) {
        self.files.insert(path.to_owned(), fingerprint(entry));
    }

    /// Records a stored row during a priming load.
    pub fn note_row(&mut self, key: &str, packed: &[u8]) {
        self.rows.insert(key.to_owned(), fingerprint(packed));
    }

    /// Ends a priming load.
    pub fn mark_synced(&mut self) {
        self.synced = true;
    }

    /// The writes that turn the stored state into `st`.
    pub fn plan(&self, st: StateView<'_>) -> Result<Plan, TokenStoreError> {
        let clear = !self.synced;
        let mut plan = Plan {
            clear,
            ..Plan::default()
        };
        for (k, fs) in st.files {
            let enc = encode_entry(fs)?;
            let h = fingerprint(enc.as_bytes());
            if clear || self.files.get(k) != Some(&h) {
                plan.put_files.push((k.clone(), enc, h));
            }
        }
        for (k, c) in st.rows {
            let enc = pack(c);
            let h = fingerprint(&enc);
            if clear || self.rows.get(k) != Some(&h) {
                plan.put_rows.push((k.clone(), enc, h));
            }
        }
        if !clear {
            plan.del_files = self
                .files
                .keys()
                .filter(|k| !st.files.contains_key(*k))
                .cloned()
                .collect();
            plan.del_rows = self
                .rows
                .keys()
                .filter(|k| !st.rows.contains_key(*k))
                .cloned()
                .collect();
        }
        Ok(plan)
    }

    /// Records a committed `plan`.
    pub fn commit(&mut self, plan: Plan) {
        if plan.clear {
            self.files.clear();
            self.rows.clear();
        }
        for (k, _, h) in plan.put_files {
            self.files.insert(k, h);
        }
        for (k, _, h) in plan.put_rows {
            self.rows.insert(k, h);
        }
        for k in &plan.del_files {
            self.files.remove(k);
        }
        for k in &plan.del_rows {
            self.rows.remove(k);
        }
        self.synced = true;
    }
}

/// A lock-poisoned error.
pub fn poisoned<T>(_: T) -> TokenStoreError {
    TokenStoreError::Io("store lock poisoned".to_owned())
}

/// A database error as the store's error.
pub fn db_err<E: std::fmt::Display>(e: E) -> TokenStoreError {
    TokenStoreError::Io(e.to_string())
}
