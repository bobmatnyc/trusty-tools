//! Concept groups that let recall match a paraphrase (#12453 M2).
//!
//! Why: lexical recall missed a question that shares no word with the fact it
//! asks about ("what is my kid called?" against "my daughter's name is Ines").
//! An embedding model would need a download or a provider call, which the
//! offline, keyless test and run path forbids, so recall maps words onto a
//! fixed table of concepts instead.
//! What: [`concept`] maps a token to the first word of the group that lists
//! it, trying the token and then the token less one trailing `s`; a token in
//! no group maps to itself. [`is_correction_cue`] names the words that mark a
//! turn as a correction of an earlier one.
//! Known limits: only the words in [`CONCEPT_GROUPS`] are linked; a paraphrase
//! outside the table is still missed. English only, no stemming beyond the
//! plural `s`, and no word sense: "date" always means a day.
//! Test: `super::tests::recall_tests::concept_groups_are_disjoint`,
//! `super::tests::recall_tests::paraphrased_questions_recall_facts_that_share_no_word`.

/// Words that name one concept; the first word is the concept's name. A word
/// appears in at most one group.
pub const CONCEPT_GROUPS: &[&[&str]] = &[
    &[
        "child",
        "children",
        "kid",
        "son",
        "daughter",
        "baby",
        "toddler",
        "boy",
        "girl",
        "offspring",
    ],
    &["name", "named", "called", "nickname", "surname"],
    &["spouse", "wife", "husband", "partner", "fiance", "fiancee"],
    &["parent", "mother", "mom", "mum", "father", "dad"],
    &["sibling", "brother", "sister"],
    &["pet", "dog", "cat", "puppy", "kitten"],
    &[
        "work",
        "worked",
        "working",
        "job",
        "employer",
        "employed",
        "employment",
        "company",
        "office",
        "career",
        "profession",
        "occupation",
        "workplace",
    ],
    &[
        "live",
        "lived",
        "living",
        "home",
        "house",
        "address",
        "apartment",
        "reside",
        "resides",
        "city",
        "town",
        "hometown",
        "neighborhood",
    ],
    &[
        "meeting",
        "meet",
        "appointment",
        "sync",
        "standup",
        "conference",
    ],
    &[
        "day",
        "date",
        "weekday",
        "weekend",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ],
    &["doctor", "physician", "dentist", "clinic", "hospital"],
    &[
        "allergy",
        "allergies",
        "allergic",
        "medication",
        "medicine",
        "meds",
        "prescription",
    ],
    &["birthday", "born", "birth", "age"],
    &[
        "travel",
        "flight",
        "fly",
        "flying",
        "plane",
        "airline",
        "trip",
        "traveling",
        "travelling",
        "vacation",
        "holiday",
    ],
    &["car", "vehicle", "drive", "driving"],
    &["phone", "mobile", "cell", "telephone"],
    &["email", "mail", "inbox"],
    &[
        "food",
        "eat",
        "eating",
        "diet",
        "vegetarian",
        "vegan",
        "meal",
        "lunch",
        "dinner",
        "breakfast",
        "cuisine",
    ],
    &["favorite", "favourite", "prefer", "preference"],
    &[
        "school",
        "college",
        "university",
        "class",
        "teacher",
        "study",
        "studies",
        "student",
    ],
    &[
        "money", "budget", "cost", "price", "spend", "salary", "pay", "paid",
    ],
    &["deadline", "due"],
];

/// Words in a turn's question that mark it as correcting an earlier turn.
const CORRECTION_CUES: &[&str] = &[
    "actually",
    "correction",
    "corrected",
    "changed",
    "moved",
    "rescheduled",
    "instead",
    "updated",
    "wrong",
    "mistake",
];

/// The concept `token` belongs to, or `token` itself.
pub fn concept(token: &str) -> String {
    lookup(token)
        .or_else(|| {
            token
                .strip_suffix('s')
                .filter(|stem| stem.len() >= 3 && !stem.ends_with('s'))
                .and_then(lookup)
        })
        .unwrap_or(token)
        .to_string()
}

/// The concept name of the group listing `token`, if any.
fn lookup(token: &str) -> Option<&'static str> {
    CONCEPT_GROUPS
        .iter()
        .find(|group| group.contains(&token))
        .and_then(|group| group.first().copied())
}

/// Whether `token` marks a correction.
pub fn is_correction_cue(token: &str) -> bool {
    CORRECTION_CUES.contains(&token)
}
