//! The character-class pass for the Unicode rules (PI-004, PI-005, PI-006).
//!
//! Why: invisible, bidi and tag characters hide text from a human reviewer
//! while the model still reads it; a regex over the text cannot express the
//! neighbour-based exemptions that keep emoji and non-Latin scripts quiet.
//! What: [`find`] returns one span per run of adjacent flagged characters in
//! the original text, after the rule's exemptions.
//! Test: `zero_width_and_bidi_cases`, `emoji_and_script_joiners_are_exempt`,
//! `only_a_well_formed_subdivision_flag_exempts_tag_characters`.

use super::rules::Exempt;

/// Black flag, the base of a subdivision flag sequence.
const BLACK_FLAG: u32 = 0x1F3F4;
/// Cancel tag, the only legal end of a subdivision flag sequence.
const CANCEL_TAG: u32 = 0xE007F;
/// Most tag characters between the base and the cancel tag (`gbsct` is 5).
const FLAG_TAG_MAX: usize = 6;

/// Spans of runs of characters in `ranges`, minus the exempt ones.
pub(crate) fn find(text: &str, ranges: &[(u32, u32)], exempt: &[Exempt]) -> Vec<(usize, usize)> {
    let in_ranges = |c: char| ranges.iter().any(|(a, b)| (*a..=*b).contains(&(c as u32)));
    if !text.chars().any(in_ranges) {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out: Vec<(usize, usize)> = Vec::new();
    // Index of the last character of the well-formed flag being walked.
    let mut flag_end: Option<usize> = None;
    for (k, &(at, c)) in chars.iter().enumerate() {
        if c as u32 == BLACK_FLAG {
            flag_end = flag_sequence_end(&chars, k);
        }
        let flag_member = flag_end.is_some_and(|end| k <= end);
        let prev = k.checked_sub(1).map(|p| chars[p].1);
        let next = chars.get(k + 1).map(|n| n.1);
        if !in_ranges(c) || is_exempt(c, at, prev, next, flag_member, exempt) {
            continue;
        }
        let end = at + c.len_utf8();
        match out.last_mut() {
            Some(last) if last.1 == at => last.1 = end,
            _ => out.push((at, end)),
        }
    }
    out
}

/// The index of the cancel tag closing the flag that starts at `base`, if
/// the sequence is well formed: 1 to [`FLAG_TAG_MAX`] tags in `E0061..=E007A`
/// then [`CANCEL_TAG`]. Anything else exempts nothing (see PI-006).
fn flag_sequence_end(chars: &[(usize, char)], base: usize) -> Option<usize> {
    let mut k = base + 1;
    while let Some(&(_, c)) = chars.get(k) {
        let cp = c as u32;
        if cp == CANCEL_TAG {
            let tags = k - base - 1;
            return (1..=FLAG_TAG_MAX).contains(&tags).then_some(k);
        }
        if !(0xE0061..=0xE007A).contains(&cp) || k - base > FLAG_TAG_MAX {
            return None;
        }
        k += 1;
    }
    None
}

fn is_exempt(
    c: char,
    at: usize,
    prev: Option<char>,
    next: Option<char>,
    flag_member: bool,
    exempt: &[Exempt],
) -> bool {
    let cp = c as u32;
    let script = |o: Option<char>| o.is_some_and(|x| x.is_alphabetic() && !x.is_ascii());
    exempt.iter().any(|e| match e {
        Exempt::LeadingBom => cp == 0xFEFF && at == 0,
        Exempt::ScriptJoiner => (0x200C..=0x200F).contains(&cp) && (script(prev) || script(next)),
        Exempt::EmojiJoiner => {
            cp == 0x200D && prev.is_some_and(emoji_like) && next.is_some_and(emoji_like)
        }
        Exempt::FlagTag => flag_member,
    })
}

/// Whether `c` can sit inside an emoji ZWJ sequence.
fn emoji_like(c: char) -> bool {
    matches!(
        c as u32,
        0x1F000..=0x1FAFF
            | 0x2190..=0x21FF
            | 0x2300..=0x23FF
            | 0x2600..=0x27BF
            | 0x2B00..=0x2BFF
            | 0xFE0F
            | 0x00A9
            | 0x00AE
            | 0x2122
    )
}
