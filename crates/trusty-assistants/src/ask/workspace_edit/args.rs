//! Argument shapes for `workspace_edit` (#12453): file ids, A1 ranges,
//! value grids and size limits.
//!
//! Why: trusty-gworkspace puts Doc and Sheet ids into the request path
//! without percent-encoding, so an id must be checked before it reaches a URL;
//! a range and a grid must be exact so the owner approves exactly what is
//! written and the read-back reads exactly that range.
//! What: pure functions, no I/O. Every refusal is fixed text naming the
//! argument, never echoing a long value.
//! Test: `crate::ask::workspace_edit::tests::invalid_arguments_refuse_before_any_account_gate_or_google_call`,
//! `crate::ask::workspace_edit::tests::ranges_and_ids_have_one_canonical_form`.

use serde_json::Value;

/// Longest text an append or a replacement writes, in characters.
pub const MAX_TEXT_CHARS: usize = 20_000;
/// Longest text a replace searches for, in characters.
pub const MAX_FIND_CHARS: usize = 1_000;
/// Most cells one sheet write sets.
pub const MAX_GRID_CELLS: usize = 1_000;
/// Longest string one cell receives, in characters.
pub const MAX_CELL_CHARS: usize = 5_000;
/// Most cells one sheet read covers.
pub const MAX_READ_CELLS: usize = 10_000;
/// Last column Google Sheets allows (`ZZZ`).
const MAX_COLUMN: u32 = 18_278;
/// Last row this tool addresses.
const MAX_ROW: u32 = 10_000_000;
/// Longest sheet name accepted inside a range.
const MAX_SHEET_NAME_CHARS: usize = 100;

/// Which kind of Google file an action works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Doc,
    Sheet,
}

impl FileKind {
    fn url_prefix(self) -> &'static str {
        match self {
            Self::Doc => "https://docs.google.com/document/d/",
            Self::Sheet => "https://docs.google.com/spreadsheets/d/",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Doc => "Google Doc",
            Self::Sheet => "Google Sheet",
        }
    }
}

/// Whether `id` can stand in a URL path: 8..=128 of `[A-Za-z0-9_-]`.
pub fn is_file_id(id: &str) -> bool {
    (8..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The file id the owner named, from a bare id or a full Google URL.
///
/// Why: #12453 F — the id goes into a URL path unencoded.
/// What: a `https://docs.google.com/document/d/<id>/…` URL (or the
/// `spreadsheets` form for a Sheet) yields `<id>`; anything else must itself
/// be an id. The id is then shape-checked with [`is_file_id`].
/// Test: `crate::ask::workspace_edit::tests::ranges_and_ids_have_one_canonical_form`.
pub fn file_id(raw: &str, kind: FileKind) -> Result<String, String> {
    let raw = raw.trim();
    let id = if raw.starts_with("http://") || raw.starts_with("https://") {
        let rest = raw
            .strip_prefix(kind.url_prefix())
            .ok_or_else(|| format!("`file` is not a {} URL", kind.noun()))?;
        rest.split(|c: char| matches!(c, '/' | '?' | '#'))
            .next()
            .unwrap_or_default()
    } else {
        raw
    };
    if !is_file_id(id) {
        return Err(format!("`file` is not a {} id or URL", kind.noun()));
    }
    Ok(id.to_string())
}

/// One rectangular A1 range, 1-based, `start` <= `end` on both axes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A1Range {
    /// The sheet name, unquoted; `None` is the first sheet.
    pub sheet: Option<String>,
    /// (column, row) of the top-left cell.
    pub start: (u32, u32),
    /// (column, row) of the bottom-right cell.
    pub end: (u32, u32),
}

impl A1Range {
    /// Rows the range spans.
    pub fn rows(&self) -> u32 {
        self.end.1 - self.start.1 + 1
    }

    /// Columns the range spans.
    pub fn cols(&self) -> u32 {
        self.end.0 - self.start.0 + 1
    }

    /// The canonical notation: `'<sheet>'!A1:B2`, or `A1:B2` with no sheet.
    pub fn notation(&self) -> String {
        let cells = format!(
            "{}{}:{}{}",
            column_name(self.start.0),
            self.start.1,
            column_name(self.end.0),
            self.end.1
        );
        match &self.sheet {
            Some(name) => format!("'{name}'!{cells}"),
            None => cells,
        }
    }
}

/// `1` -> `A`, `27` -> `AA`.
fn column_name(mut column: u32) -> String {
    let mut out = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        out.push(char::from(b'A' + rem as u8));
        column = (column - 1) / 26;
    }
    out.iter().rev().collect()
}

/// One cell such as `B12`, letters case-insensitive.
fn cell(raw: &str) -> Option<(u32, u32)> {
    let split = raw.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = raw.split_at(split);
    if !(1..=3).contains(&letters.len())
        || !letters.bytes().all(|b| b.is_ascii_alphabetic())
        || !(1..=8).contains(&digits.len())
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let column = letters.bytes().fold(0u32, |acc, b| {
        acc * 26 + u32::from(b.to_ascii_uppercase() - b'A' + 1)
    });
    let row: u32 = digits.parse().ok()?;
    (column <= MAX_COLUMN && row <= MAX_ROW).then_some((column, row))
}

/// The sheet name of a range prefix, or the reason it is refused.
fn sheet_name(raw: &str) -> Result<String, String> {
    let name = match raw.strip_prefix('\'') {
        Some(quoted) => quoted
            .strip_suffix('\'')
            .ok_or("`range` has an unclosed sheet quote")?,
        None => raw,
    };
    let quoted_ok = raw.starts_with('\'');
    let shaped = !name.is_empty()
        && name.chars().count() <= MAX_SHEET_NAME_CHARS
        && name.chars().all(|c| {
            if quoted_ok {
                !c.is_control() && c != '\'' && c != '!'
            } else {
                c.is_ascii_alphanumeric() || c == '_'
            }
        });
    if !shaped {
        return Err("`range` names a sheet this tool cannot address".into());
    }
    Ok(name.to_string())
}

/// Parse an A1 range: `[Sheet!]A1` or `[Sheet!]A1:C3`, quoted sheet names
/// allowed (`'Q4 plan'!A1:B2`). A whole column or row is refused.
///
/// Test: `crate::ask::workspace_edit::tests::ranges_and_ids_have_one_canonical_form`.
pub fn parse_range(raw: &str) -> Result<A1Range, String> {
    let raw = raw.trim();
    let (sheet, cells) = match raw.rfind('!') {
        Some(at) => (Some(sheet_name(&raw[..at])?), &raw[at + 1..]),
        None => (None, raw),
    };
    let bad = || "`range` must be A1 notation such as A1 or Sheet1!A1:C3".to_string();
    let (start, end) = match cells.split_once(':') {
        Some((a, b)) => (cell(a).ok_or_else(bad)?, cell(b).ok_or_else(bad)?),
        None => {
            let one = cell(cells).ok_or_else(bad)?;
            (one, one)
        }
    };
    if start.0 > end.0 || start.1 > end.1 {
        return Err("`range` must run from its top-left to its bottom-right cell".into());
    }
    Ok(A1Range { sheet, start, end })
}

/// The exact range a `rows` x `cols` grid fills: a single start cell grows to
/// fit; a larger range must match the grid exactly.
pub fn write_range(range: &A1Range, rows: u32, cols: u32) -> Result<A1Range, String> {
    if range.start == range.end {
        let end = (range.start.0 + cols - 1, range.start.1 + rows - 1);
        if end.0 > MAX_COLUMN || end.1 > MAX_ROW {
            return Err("`values` run past the last column or row of the sheet".into());
        }
        return Ok(A1Range {
            end,
            ..range.clone()
        });
    }
    if range.rows() != rows || range.cols() != cols {
        return Err(format!(
            "`values` is {rows} x {cols} but `range` is {} x {}; give the top-left cell \
             or a range of exactly that size",
            range.rows(),
            range.cols()
        ));
    }
    Ok(range.clone())
}

/// Check a read range against [`MAX_READ_CELLS`].
pub fn read_range(range: A1Range) -> Result<A1Range, String> {
    let cells = u64::from(range.rows()) * u64::from(range.cols());
    if cells > MAX_READ_CELLS as u64 {
        return Err(format!(
            "`range` covers {cells} cells; read at most {MAX_READ_CELLS}"
        ));
    }
    Ok(range)
}

/// A rectangular, non-empty 2-D array of strings, numbers or booleans.
///
/// Why: #12453 F — the grid is written as is and compared on read-back, so
/// its shape and size are fixed before the owner sees it.
/// What: refuses a non-array, an empty or ragged grid, a null, array or
/// object cell, a string over [`MAX_CELL_CHARS`], and more than
/// [`MAX_GRID_CELLS`] cells.
pub fn grid(value: Option<&Value>) -> Result<Vec<Vec<Value>>, String> {
    let shape = "`values` must be a non-empty 2-D array of rows of equal length";
    let rows = value.and_then(Value::as_array).ok_or(shape)?;
    let width = rows.first().and_then(Value::as_array).map_or(0, Vec::len);
    if width == 0 {
        return Err(shape.into());
    }
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let cells = row.as_array().filter(|r| r.len() == width).ok_or(shape)?;
        for cell in cells {
            match cell {
                Value::String(s) if s.chars().count() > MAX_CELL_CHARS => {
                    return Err(format!(
                        "a `values` cell is over {MAX_CELL_CHARS} characters"
                    ));
                }
                Value::String(_) | Value::Number(_) | Value::Bool(_) => {}
                _ => return Err("`values` cells must be strings, numbers or booleans".into()),
            }
        }
        out.push(cells.clone());
    }
    if out.len() * width > MAX_GRID_CELLS {
        return Err(format!("`values` sets more than {MAX_GRID_CELLS} cells"));
    }
    Ok(out)
}

/// A required, non-empty text argument of at most `max` characters, kept
/// exactly as given (no trimming: it is the text written).
pub fn bounded_text(args: &Value, key: &str, max: usize) -> Result<String, String> {
    let text = args
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("`{key}` is required and must not be blank"))?;
    if text.chars().count() > max {
        return Err(format!("`{key}` is over {max} characters"));
    }
    Ok(text.to_string())
}
