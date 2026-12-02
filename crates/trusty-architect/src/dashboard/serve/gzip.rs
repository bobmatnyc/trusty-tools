//! gzip for response bodies, written by hand (the crate's leaf dependency
//! rule leaves no compression crate; see the `[dependencies]` comment).
//!
//! Why: a phone over the tailnet loads the page and the JSON views gzipped
//! (177 KB to ~23 KB); the Python server compresses JSON and HTML over
//! `GZIP_MIN` bytes when the client accepts gzip.
//! What: [`gzip`] is RFC 1952 around one RFC 1951 block with the fixed
//! Huffman codes and LZ77 matches from 3-byte hash chains; `mtime` is 0.
//! The bytes differ from zlib's (parity is on the decompressed body).
//! [`GzipMemo`] is `DashboardServer.gzip_of`: the last 16 bodies by hash.
//! Test: `gzip_round_trips_through_flate2` (tests/dashboard_serve_parity.rs),
//! `crc32_known_vector`.

use std::collections::VecDeque;
use std::sync::Mutex;

/// `GZIP_MIN`: smaller bodies are not compressed.
pub(crate) const GZIP_MIN: usize = 1400;
const WINDOW: usize = 32 * 1024;
const MAX_MATCH: usize = 258;
const MIN_MATCH: usize = 3;
const HASH_BITS: u32 = 15;
const CHAIN: usize = 48;

fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    for (n, slot) in t.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    t
}

/// CRC-32 (IEEE) of `data`.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let t = crc_table();
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = t[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, value: u32, len: u32) {
        self.acc |= u64::from(value) << self.n;
        self.n += len;
        while self.n >= 8 {
            self.out.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// A Huffman code, most significant bit first.
    fn code(&mut self, code: u32, len: u32) {
        let mut rev = 0;
        for i in 0..len {
            rev |= ((code >> i) & 1) << (len - 1 - i);
        }
        self.put(rev, len);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push((self.acc & 0xFF) as u8);
        }
        self.out
    }
}

fn literal(b: &mut Bits, sym: u32) {
    match sym {
        0..=143 => b.code(0x30 + sym, 8),
        144..=255 => b.code(0x190 + sym - 144, 9),
        256..=279 => b.code(sym - 256, 7),
        _ => b.code(0xC0 + sym - 280, 8),
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn emit_match(b: &mut Bits, len: usize, dist: usize) {
    let li = LEN_BASE
        .iter()
        .rposition(|&x| usize::from(x) <= len)
        .unwrap_or(0);
    literal(b, 257 + li as u32);
    b.put(
        (len - usize::from(LEN_BASE[li])) as u32,
        u32::from(LEN_EXTRA[li]),
    );
    let di = DIST_BASE
        .iter()
        .rposition(|&x| usize::from(x) <= dist)
        .unwrap_or(0);
    b.code(di as u32, 5);
    b.put(
        (dist - usize::from(DIST_BASE[di])) as u32,
        u32::from(DIST_EXTRA[di]),
    );
}

fn hash3(d: &[u8], i: usize) -> usize {
    let v = u32::from(d[i]) << 16 | u32::from(d[i + 1]) << 8 | u32::from(d[i + 2]);
    (v.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize
}

/// One fixed-Huffman deflate block (final) over `data`.
fn deflate(data: &[u8]) -> Vec<u8> {
    let mut b = Bits {
        out: Vec::with_capacity(data.len() / 2 + 16),
        acc: 0,
        n: 0,
    };
    b.put(1, 1); // BFINAL
    b.put(1, 2); // BTYPE 01: fixed Huffman
    let mut head = vec![usize::MAX; 1 << HASH_BITS];
    let mut prev = vec![usize::MAX; data.len()];
    let mut i = 0;
    let insert = |head: &mut Vec<usize>, prev: &mut Vec<usize>, j: usize| {
        if j + MIN_MATCH <= data.len() {
            let h = hash3(data, j);
            prev[j] = head[h];
            head[h] = j;
        }
    };
    while i < data.len() {
        let (mut best_len, mut best_dist) = (0, 0);
        if i + MIN_MATCH <= data.len() {
            let mut cand = head[hash3(data, i)];
            let mut steps = 0;
            while cand != usize::MAX && i - cand <= WINDOW && steps < CHAIN {
                let max = MAX_MATCH.min(data.len() - i);
                let l = data[cand..]
                    .iter()
                    .zip(&data[i..i + max])
                    .take_while(|(a, b)| a == b)
                    .count();
                if l > best_len {
                    best_len = l;
                    best_dist = i - cand;
                    if l == max {
                        break;
                    }
                }
                cand = prev[cand];
                steps += 1;
            }
        }
        if best_len >= MIN_MATCH {
            emit_match(&mut b, best_len, best_dist);
            for j in i..i + best_len {
                insert(&mut head, &mut prev, j);
            }
            i += best_len;
        } else {
            literal(&mut b, u32::from(data[i]));
            insert(&mut head, &mut prev, i);
            i += 1;
        }
    }
    literal(&mut b, 256);
    b.finish()
}

/// `gzip.compress(data, mtime=0)`: header, one deflate block, CRC-32, size.
pub(crate) fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    out.extend(deflate(data));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// `gzip_of`: the gzip of a body, memoised for the last 16 bodies by sha1.
#[derive(Debug, Default)]
pub(crate) struct GzipMemo {
    recent: Mutex<VecDeque<(String, Vec<u8>)>>,
}

impl GzipMemo {
    /// The gzip of `body`, from the memo when it holds it.
    pub(crate) fn of(&self, body: &[u8]) -> Vec<u8> {
        let key = crate::sha1::sha1_hex(body);
        if let Ok(m) = self.recent.lock()
            && let Some((_, gz)) = m.iter().find(|(k, _)| *k == key)
        {
            return gz.clone();
        }
        let gz = gzip(body);
        if let Ok(mut m) = self.recent.lock() {
            if m.len() >= 16 {
                m.pop_front();
            }
            m.push_back((key, gz.clone()));
        }
        gz
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let g = gzip(b"");
        assert_eq!(&g[..3], &[0x1f, 0x8b, 8]);
        assert!(gzip(&b"abc".repeat(1000)).len() < 200);
    }
}
