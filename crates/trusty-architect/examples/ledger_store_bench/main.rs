//! Ledger state storage comparison bench: v1 JSON (the baseline), redb and
//! SQLite, each behind the `TokenStore` trait. Never ships; picks nothing.
//!
//! Why: the owner chooses the token ledger state's backend for the Rust
//! dashboard from measured figures, on one host, like for like.
//! What: `ledger_store_bench [--files N] [--rows N] [--seed S] [--iters N]
//! [--full-iters N] [--changed-files N] [--row-incs N] [--cache-mib N]
//! [--backend all|<name>[,<name>...]] [--dir PATH] [--memory]`, names
//! json, redb, sqlite. It builds one seeded
//! synthetic state, then per backend times a full save (fresh store), a full
//! load (freshly opened store) and a refresh (load, apply one sweep, save),
//! and reads the on-disk size after the full save and after the refreshes,
//! each time with the store closed, then again after compaction (see
//! [`SIZE_METHOD`]). Both databases get the same page cache, `--cache-mib`.
//! It checks every backend's loaded state, after the full save and after
//! the refreshes, equal to the JSON store's (`==` and the same `export_v1`
//! bytes), and exits 1 on a mismatch. It prints one table and one JSON line.
//! `--memory` instead prepares the stores in one child process, then runs one
//! more exec'd child per backend that loads the state (idle) and runs the
//! refreshes (active), and prints its own peak RSS ([`measure::PEAK_METHOD`])
//! and footprint against the 75 MiB and 150 MiB goals.
//! Test: run time; the equality checks are the bench's own assertions.

mod measure;
mod redb_store;
mod sqlite_store;
mod synth;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use serde_json::json;
use trusty_architect::tasks::track::token_store::{
    JsonFileStore, TokenState, TokenStore, export_v1,
};

use measure::{Mem, PEAK_METHOD, Stats, mib};
use redb_store::RedbStore;
use sqlite_store::SqliteStore;
use synth::Shape;

type Res<T> = Result<T, Box<dyn Error>>;

const IDLE_GOAL: u64 = 75 * 1024 * 1024;
const ACTIVE_GOAL: u64 = 150 * 1024 * 1024;
/// The page cache both databases get by default. The compacted state is
/// under 16 MiB at the default shape, so either engine can hold all of it
/// (loads measure the engine, not cache misses), and the cache stays well
/// inside the 75 MiB idle goal.
const DEFAULT_CACHE_MIB: usize = 16;
const DURABILITY: &str = "json: temp file, fsync (sync_all), rename per save; \
    redb: Durability::Immediate (default, synced at commit); \
    sqlite: WAL, synchronous=FULL, fullfsync=ON, checkpoint_fullfsync=ON";
const SIZE_METHOD: &str = "closed = bytes of the store's files after it is dropped \
    (sqlite's last close checkpoints and removes the WAL); compacted = closed, then \
    redb Database::compact until done, sqlite VACUUM + wal_checkpoint(TRUNCATE) + close, \
    json unchanged";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Json,
    Redb,
    Sqlite,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Json, Self::Redb, Self::Sqlite];

    fn name(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Redb => "redb",
            Self::Sqlite => "sqlite",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == s)
    }

    fn path(self, dir: &Path) -> PathBuf {
        dir.join(format!("state.{}", self.name()))
    }
}

fn open(kind: Kind, dir: &Path, cache: usize) -> Res<Box<dyn TokenStore>> {
    let path = kind.path(dir);
    Ok(match kind {
        Kind::Json => Box::new(JsonFileStore::exclusive(path)?),
        Kind::Redb => Box::new(RedbStore::open(&path, cache)?),
        Kind::Sqlite => Box::new(SqliteStore::open(&path, cache)?),
    })
}

/// The bytes of a closed store's files (the state file, plus SQLite's WAL
/// and shared-memory files when present).
fn closed_bytes(kind: Kind, dir: &Path) -> Res<u64> {
    let base = kind.path(dir).into_os_string();
    let mut total = 0;
    for suffix in ["", "-wal", "-shm"] {
        let mut p = base.clone();
        p.push(suffix);
        match std::fs::metadata(&p) {
            Ok(m) => total += m.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(total)
}

/// `(closed, compacted)` bytes of a store nobody has open, by [`SIZE_METHOD`].
fn sizes(kind: Kind, dir: &Path, cache: usize) -> Res<(u64, u64)> {
    let closed = closed_bytes(kind, dir)?;
    match kind {
        Kind::Json => {}
        Kind::Redb => redb_store::compact(&kind.path(dir), cache)?,
        Kind::Sqlite => sqlite_store::compact(&kind.path(dir))?,
    }
    Ok((closed, closed_bytes(kind, dir)?))
}

/// Deletes a store's files, so the next open starts empty.
fn remove_store(kind: Kind, dir: &Path) -> Res<()> {
    let base = kind.path(dir).into_os_string();
    for suffix in ["", "-wal", "-shm", ".lock"] {
        let mut p = base.clone();
        p.push(suffix);
        if let Err(e) = std::fs::remove_file(&p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
    }
    Ok(())
}

struct Args {
    shape: Shape,
    iters: u64,
    full_iters: usize,
    changed: usize,
    incs: usize,
    cache_mib: usize,
    backends: Vec<Kind>,
    dir: Option<PathBuf>,
    memory: bool,
    child: Option<Kind>,
    prepare: bool,
}

impl Args {
    fn cache_bytes(&self) -> usize {
        self.cache_mib * 1024 * 1024
    }
}

fn parse_args() -> Res<Args> {
    let mut a = Args {
        shape: Shape {
            files: 30_000,
            rows: 22_500,
            seed: 0x1ED6_E85E,
        },
        iters: 200,
        full_iters: 20,
        changed: 50,
        incs: 100,
        cache_mib: DEFAULT_CACHE_MIB,
        backends: Kind::ALL.to_vec(),
        dir: None,
        memory: false,
        child: None,
        prepare: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        if flag == "--memory" || flag == "--prepare-child" {
            a.memory |= flag == "--memory";
            a.prepare |= flag == "--prepare-child";
            continue;
        }
        let v = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--files" => a.shape.files = v.parse()?,
            "--rows" => a.shape.rows = v.parse()?,
            "--seed" => a.shape.seed = v.parse()?,
            "--iters" => a.iters = v.parse()?,
            "--full-iters" => a.full_iters = v.parse()?,
            "--changed-files" => a.changed = v.parse()?,
            "--row-incs" => a.incs = v.parse()?,
            "--cache-mib" => a.cache_mib = v.parse()?,
            "--dir" => a.dir = Some(PathBuf::from(v)),
            "--backend" if v == "all" => a.backends = Kind::ALL.to_vec(),
            "--backend" => {
                let kinds: Option<Vec<Kind>> = v.split(',').map(Kind::parse).collect();
                a.backends = kinds.ok_or("unknown --backend")?;
            }
            "--memory-child" => a.child = Some(Kind::parse(&v).ok_or("unknown backend")?),
            _ => return Err(format!("unknown flag {flag}").into()),
        }
    }
    if a.shape.files == 0 || a.shape.rows == 0 || a.full_iters == 0 || a.iters == 0 {
        return Err("--files, --rows, --iters and --full-iters must be positive".into());
    }
    if synth::row_indexes_used(a.shape, a.iters, a.incs) > synth::ROW_KEY_SPACE {
        return Err("--rows plus new rows over --iters exceed the row key space".into());
    }
    if a.cache_mib == 0 {
        return Err("--cache-mib must be positive".into());
    }
    if !a.memory && a.child.is_none() && !a.prepare && !a.backends.contains(&Kind::Json) {
        a.backends.insert(0, Kind::Json); // the reference
    }
    Ok(a)
}

/// Fails unless `got` equals `want` as a value and as `export_v1` bytes.
fn check_equal(what: &str, got: &TokenState, want: &TokenState) -> Res<()> {
    if got == want && export_v1(got.view()) == export_v1(want.view()) {
        return Ok(());
    }
    Err(format!(
        "MISMATCH {what}: {} files, {} rows; the JSON store has {} files, {} rows",
        got.files.len(),
        got.rows.len(),
        want.files.len(),
        want.rows.len()
    )
    .into())
}

fn timed<T>(f: impl FnOnce() -> Res<T>) -> Res<(T, Duration)> {
    let t = Instant::now();
    let v = f()?;
    Ok((v, t.elapsed()))
}

fn load_some(s: &dyn TokenStore) -> Res<TokenState> {
    s.load()?.ok_or_else(|| "the store holds no state".into())
}

struct Row {
    kind: Kind,
    /// `(closed, compacted)` bytes after the full save.
    size_full: (u64, u64),
    /// `(closed, compacted)` bytes after the refreshes.
    size_after: (u64, u64),
    load: Stats,
    save: Stats,
    refresh: Stats,
}

/// The loaded states the other backends must equal: after the full save
/// and after the refreshes.
struct Reference {
    full: TokenState,
    after: TokenState,
}

fn run_backend(
    kind: Kind,
    a: &Args,
    dir: &Path,
    st: &TokenState,
    re: &Reference,
) -> Res<(Row, Reference)> {
    let cache = a.cache_bytes();
    let mut saves = Vec::with_capacity(a.full_iters);
    for _ in 0..a.full_iters {
        remove_store(kind, dir)?;
        let mut s = open(kind, dir, cache)?;
        saves.push(timed(|| Ok(s.save(st.view())?))?.1);
    }
    let (mut loads, mut full) = (Vec::with_capacity(a.full_iters), TokenState::default());
    for _ in 0..a.full_iters {
        let s = open(kind, dir, cache)?;
        let (got, d) = timed(|| load_some(&*s))?;
        loads.push(d);
        full = got;
    }
    check_equal(&format!("{} full load", kind.name()), &full, &re.full)?;
    // Every store is closed here; the refreshes start from the compacted file.
    let size_full = sizes(kind, dir, cache)?;
    let mut s = open(kind, dir, cache)?;
    load_some(&*s)?; // primes a database store's diff, untimed
    let mut refresh = Vec::with_capacity(a.iters as usize);
    for it in 0..a.iters {
        let sw = synth::sweep(a.shape, it, a.changed, a.incs)?;
        let d = timed(|| {
            let mut cur = load_some(&*s)?;
            synth::apply(&mut cur, &sw);
            Ok(s.save(cur.view())?)
        })?
        .1;
        refresh.push(d);
    }
    let after = load_some(&*s)?;
    check_equal(
        &format!("{} after refreshes", kind.name()),
        &after,
        &re.after,
    )?;
    drop(s);
    let size_after = sizes(kind, dir, cache)?;
    let row = Row {
        kind,
        size_full,
        size_after,
        load: Stats::new(loads),
        save: Stats::new(saves),
        refresh: Stats::new(refresh),
    };
    Ok((row, Reference { full, after }))
}

fn compare(a: &Args, dir: &Path) -> Res<()> {
    let st = synth::state(a.shape)?;
    // The expected state after every sweep, applied in memory.
    let mut after = st.clone();
    for it in 0..a.iters {
        synth::apply(&mut after, &synth::sweep(a.shape, it, a.changed, a.incs)?);
    }
    let mut re = Reference {
        full: st.clone(),
        after,
    };
    let mut rows = Vec::new();
    for &kind in &a.backends {
        let (row, got) = run_backend(kind, a, dir, &st, &re)?;
        if kind == Kind::Json {
            re = got; // equal to the in-memory reference; now the JSON store's own load
        }
        rows.push(row);
    }
    println!(
        "{:<8} {:>17} {:>17} {:>16} {:>16} {:>19}",
        "backend",
        "size MiB cl/cmp",
        "after MiB cl/cmp",
        "load p50/p95 ms",
        "save p50/p95 ms",
        "refresh p50/p95 ms"
    );
    let size_pair = |(c, k): (u64, u64)| format!("{:.2} / {:.2}", mib(c), mib(k));
    let pair = |s: &Stats| format!("{:.2} / {:.2}", s.pct_ms(50), s.pct_ms(95));
    for r in &rows {
        println!(
            "{:<8} {:>17} {:>17} {:>16} {:>16} {:>19}",
            r.kind.name(),
            size_pair(r.size_full),
            size_pair(r.size_after),
            pair(&r.load),
            pair(&r.save),
            pair(&r.refresh)
        );
    }
    println!(
        "equality: every backend matches the JSON store after the full save and after the refreshes"
    );
    let results: Vec<_> = rows
        .iter()
        .map(|r| {
            json!({
                "backend": r.kind.name(),
                "size_full_closed_bytes": r.size_full.0,
                "size_full_compacted_bytes": r.size_full.1,
                "size_after_closed_bytes": r.size_after.0,
                "size_after_compacted_bytes": r.size_after.1,
                "load_p50_ms": r.load.pct_ms(50), "load_p95_ms": r.load.pct_ms(95),
                "save_p50_ms": r.save.pct_ms(50), "save_p95_ms": r.save.pct_ms(95),
                "refresh_p50_ms": r.refresh.pct_ms(50), "refresh_p95_ms": r.refresh.pct_ms(95),
            })
        })
        .collect();
    let line = json!({
        "bench": "ledger_store", "host": measure::host(), "seed": a.shape.seed,
        "files": a.shape.files, "rows": a.shape.rows, "iters": a.iters,
        "full_iters": a.full_iters, "changed_files": a.changed, "row_incs": a.incs,
        "cache_mib": a.cache_mib, "durability": DURABILITY, "size_method": SIZE_METHOD,
        "equal": true, "results": results,
    });
    println!("{line}");
    Ok(())
}

/// The `--prepare-child` process: writes the synthetic state into every
/// store, so the memory parent never holds the state itself.
fn prepare(a: &Args, dir: &Path) -> Res<()> {
    let st = synth::state(a.shape)?;
    for &kind in &a.backends {
        remove_store(kind, dir)?;
        open(kind, dir, a.cache_bytes())?.save(st.view())?;
    }
    Ok(())
}

/// Runs this binary again with the shape flags, `--dir` and `extra`.
fn child(a: &Args, dir: &Path, extra: &[&str]) -> Res<()> {
    let num = [
        ("--files", a.shape.files.to_string()),
        ("--rows", a.shape.rows.to_string()),
        ("--seed", a.shape.seed.to_string()),
        ("--iters", a.iters.to_string()),
        ("--changed-files", a.changed.to_string()),
        ("--row-incs", a.incs.to_string()),
        ("--cache-mib", a.cache_mib.to_string()),
    ];
    let mut cmd = Command::new(std::env::current_exe()?);
    for (flag, v) in &num {
        cmd.arg(flag).arg(v);
    }
    let names: Vec<&str> = a.backends.iter().map(|k| k.name()).collect();
    cmd.arg("--backend").arg(names.join(","));
    let status = cmd.arg("--dir").arg(dir).args(extra).status()?;
    if !status.success() {
        return Err(format!("the child {extra:?} failed: {status}").into());
    }
    Ok(())
}

/// Why: a child's peak RSS must reflect its own backend only.
/// What: the stores are prepared in a child of their own; then each
/// backend runs in a fresh exec'd child (`Command`, so a new process image
/// and address space). The parent prints its own peak before each spawn,
/// the most a child could inherit.
fn memory(a: &Args, dir: &Path) -> Res<()> {
    child(a, dir, &["--prepare-child"])?;
    println!(
        "goals: idle {:.0} MiB, active {:.0} MiB, judged on peak RSS",
        mib(IDLE_GOAL),
        mib(ACTIVE_GOAL)
    );
    println!("peak RSS method: {PEAK_METHOD}");
    for &kind in &a.backends {
        let parent = Mem::sample();
        println!(
            "parent peak RSS before the {} child: {} MiB",
            kind.name(),
            opt_mib(parent.peak_rss)
        );
        child(a, dir, &["--memory-child", kind.name()])?;
    }
    Ok(())
}

fn opt_mib(b: Option<u64>) -> String {
    b.map_or_else(|| "n/a".to_owned(), |b| format!("{:.1}", mib(b)))
}

fn verdict(b: Option<u64>, goal: u64) -> &'static str {
    match b {
        Some(b) if b <= goal => "within",
        Some(_) => "OVER",
        None => "n/a",
    }
}

/// One `--memory` child: idle after the load, active after the refreshes.
fn memory_child(kind: Kind, a: &Args, dir: &Path) -> Res<()> {
    let reset = measure::reset_peak();
    let mut s = open(kind, dir, a.cache_bytes())?;
    let st = load_some(&*s)?;
    let idle = Mem::sample();
    drop(st);
    let mut times = Vec::with_capacity(a.iters as usize);
    for it in 0..a.iters {
        let sw = synth::sweep(a.shape, it, a.changed, a.incs)?;
        let t = Instant::now();
        let mut cur = load_some(&*s)?;
        synth::apply(&mut cur, &sw);
        s.save(cur.view())?;
        times.push(t.elapsed());
    }
    let active = Mem::sample();
    let times = Stats::new(times);
    println!(
        "memory {:<6} idle peak RSS {:>7} MiB ({}), footprint {} MiB | active peak RSS {:>7} MiB ({}), peak footprint {} MiB | refresh p50 {:.2} ms",
        kind.name(),
        opt_mib(idle.peak_rss),
        verdict(idle.peak_rss, IDLE_GOAL),
        opt_mib(idle.now),
        opt_mib(active.peak_rss),
        verdict(active.peak_rss, ACTIVE_GOAL),
        opt_mib(active.peak),
        times.pct_ms(50)
    );
    let line = json!({
        "bench": "ledger_store_memory", "host": measure::host(), "backend": kind.name(),
        "seed": a.shape.seed, "files": a.shape.files, "rows": a.shape.rows, "iters": a.iters,
        "peak_rss_method": PEAK_METHOD, "peak_reset": reset,
        "cache_mib": a.cache_mib, "durability": DURABILITY,
        "idle_peak_rss_bytes": idle.peak_rss, "idle_rusage_maxrss_bytes": idle.rusage_maxrss,
        "idle_footprint_bytes": idle.now,
        "active_peak_rss_bytes": active.peak_rss,
        "active_rusage_maxrss_bytes": active.rusage_maxrss,
        "active_peak_footprint_bytes": active.peak,
        "idle_goal_bytes": IDLE_GOAL, "active_goal_bytes": ACTIVE_GOAL,
    });
    println!("{line}");
    Ok(())
}

fn run() -> Res<()> {
    let a = parse_args()?;
    let tmp;
    let dir = match &a.dir {
        Some(d) => {
            std::fs::create_dir_all(d)?;
            d.clone()
        }
        None => {
            tmp = tempfile::tempdir()?;
            tmp.path().to_owned()
        }
    };
    if let Some(kind) = a.child {
        return memory_child(kind, &a, &dir);
    }
    if a.prepare {
        return prepare(&a, &dir);
    }
    println!("host: {}", measure::host());
    println!(
        "params: seed={} files={} rows={} iters={} full_iters={} changed_files={} row_incs={}",
        a.shape.seed, a.shape.files, a.shape.rows, a.iters, a.full_iters, a.changed, a.incs
    );
    println!(
        "cache: {} MiB page cache for redb (set_cache_size) and sqlite (cache_size); json has none",
        a.cache_mib
    );
    println!("durability: {DURABILITY}");
    if !a.memory {
        println!("size: {SIZE_METHOD}");
    }
    if a.memory {
        memory(&a, &dir)
    } else {
        compare(&a, &dir)
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ledger_store_bench: {e}");
            ExitCode::FAILURE
        }
    }
}
