//! `doc_title` and `file_loc` with their caches (`_title_cache`,
//! `_loc_cache`), owned by the server through [`super::docs::DocState`].
//!
//! Why: the Docs tab re-polls every few seconds; a title or line count is
//! read again only when the file's mtime (and size) changed.
//! What: [`FileMeta::title`] is the first H1 of the first 8 KB, fenced code
//! skipped, else the basename made readable; [`FileMeta::loc`] counts
//! physical lines, `None` for a missing, non-regular or binary file.
//! Test: `harness_text_matches_python` (src/dashboard/harness/tests.rs).

use std::collections::HashMap;
use std::path::Path;

use super::files::mtime;
use super::text::chars;
use crate::lifecycle::pyos::basename;

/// The two per-path caches.
#[derive(Default)]
pub(crate) struct FileMeta {
    titles: HashMap<String, (f64, String)>,
    locs: HashMap<String, ((i128, u64), Option<i64>)>,
}

/// `os.path.splitext(base)[0]`.
fn stem(base: &str) -> &str {
    let Some(dot) = base.rfind('.') else {
        return base;
    };
    if base[..dot].chars().all(|c| c == '.') {
        return base;
    }
    &base[..dot]
}

/// The first 8 KB of a file, decoded with replacement.
fn read_head(path: &str) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(8192).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

impl FileMeta {
    /// `doc_title(path)`: the first H1 of the first 8 KB (fences skipped),
    /// else the basename made readable; cached by mtime.
    pub(crate) fn title(&mut self, path: &str) -> String {
        let (mt, head) = match mtime(Path::new(path)) {
            Some(m) => {
                if let Some(hit) = self.titles.get(path)
                    && hit.0 == m
                {
                    return hit.1.clone();
                }
                match read_head(path) {
                    Some(h) => (Some(m), h),
                    None => (None, String::new()),
                }
            }
            None => (None, String::new()),
        };
        let mut title = None;
        let mut fence = false;
        for ln in head.split('\n') {
            let l = crate::pystr::lstrip(ln);
            if l.starts_with("```") || l.starts_with("~~~") {
                fence = !fence;
            } else if !fence
                && let Some(rest) = ln.strip_prefix("# ")
                && !crate::pystr::strip(rest).is_empty()
            {
                let t = crate::pystr::strip(crate::pystr::strip(rest).trim_end_matches('#'));
                title = Some(chars(t, 120));
                break;
            }
        }
        let title = title.unwrap_or_else(|| {
            let base = stem(basename(path));
            let mut out = String::new();
            let mut run = false;
            for c in base.chars() {
                if matches!(c, '-' | '_' | '.') {
                    if !run {
                        out.push(' ');
                    }
                    run = true;
                } else {
                    out.push(c);
                    run = false;
                }
            }
            let t = crate::pystr::strip(&out);
            if t.is_empty() {
                base.to_owned()
            } else {
                t.to_owned()
            }
        });
        if let Some(m) = mt {
            if self.titles.len() > 500 {
                self.titles.clear();
            }
            self.titles.insert(path.to_owned(), (m, title.clone()));
        }
        title
    }

    /// `file_loc(path)`: physical lines; `None` when missing, not a file,
    /// unreadable or binary; cached by mtime and size.
    pub(crate) fn loc(&mut self, path: &str) -> Option<i64> {
        use std::os::unix::fs::MetadataExt;
        let st = std::fs::metadata(path).ok()?;
        if !st.is_file() {
            return None;
        }
        let key = (
            i128::from(st.mtime()) * 1_000_000_000 + i128::from(st.mtime_nsec()),
            st.len(),
        );
        if let Some(hit) = self.locs.get(path)
            && hit.0 == key
        {
            return hit.1;
        }
        let data = std::fs::read(path).ok()?;
        let n = if data.contains(&0) {
            None
        } else {
            let lines = data.iter().filter(|b| **b == b'\n').count() as i64;
            Some(if data.last().is_some_and(|b| *b != b'\n') {
                lines + 1
            } else {
                lines
            })
        };
        if self.locs.len() > 4096 {
            self.locs.clear();
        }
        self.locs.insert(path.to_owned(), (key, n));
        n
    }
}
