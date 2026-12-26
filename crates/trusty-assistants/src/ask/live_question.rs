//! Which natural questions ask for the live task list (#12850).
//!
//! Why: #12830 made the engine read the task connector only for a question
//! that names `list_tasks`. After replayed turns a local model ignored
//! instructions to call the tool, so a natural question ("what is my first
//! open task?") was still answered from history.
//! What: [`is_live_task_question`] is a word rule over the question, with its
//! quoted spans (`"…"`, `“…”`, `` `…` ``) removed so a quoted task title adds
//! no word. Words are lower-cased runs of letters, digits, `_` and `-`. The
//! rule is true only when all four rows hold:
//!
//! | Row | The question holds |
//! |---|---|
//! | Task noun | one of [`TASK_NOUNS`] (`task`, `tasks`, `todo`, `to-do`, …) |
//! | Read opener | a first word in [`OPENERS`] (`what`, `is`, `show`, …), or `how many` |
//! | Live cue | one of [`OWNER_WORDS`] (`my`, `our`) or [`STATE_WORDS`] (`open`, `still`, `now`, …) |
//! | Not recap, draft, write or advice | none of [`NOT_LIVE`] (`draft`, `email`, `above`, `earlier`, `add`, `advice`, `tips`, …) |
//!
//! Example questions, the same rows as the two unit tables that test the rule:
//!
//! | Question | Engine read | Deciding row |
//! |---|---|---|
//! | What is my first open task? | yes | all four hold |
//! | What is on my task list now? | yes | all four hold |
//! | Is the task "Collect saffron tickets" still open? | yes | all four hold |
//! | Do I have any overdue to-dos? | yes | all four hold |
//! | How many tasks are still pending? | yes | all four hold |
//! | Show my tasks | yes | all four hold |
//! | Summarise my emails above. | no | no task noun |
//! | Draft an email to my boss about my open tasks. | no | draft |
//! | What did I say about my tasks earlier? | no | recap |
//! | Add a task to refill the amber spool tomorrow. | no | write |
//! | Can you create a task in my list for Friday? | no | write |
//! | What tasks should a project manager do? | no | no live cue |
//! | How do I split my big task? | no | no read opener |
//! | Is "Draft my open task list" done? | no | no task noun outside quotes |
//! | How should I prioritise my tasks? | no | no read opener |
//! | What is the best way to prioritise my tasks? | no | advice |
//! | Any tips for organising my open tasks? | no | advice |
//! | Can you help me plan my tasks for the week? | no | advice |
//! | What is a good strategy for my open tasks? | no | advice |
//! | Which of my open tasks should I do first? | yes | all four hold |
//!
//! The rule reads the user's own words: [`super::live_state::engine_read_for`]
//! takes off the text the chat server adds before it asks this rule.
//!
//! A question naming `list_tasks` is read whatever this rule says
//! ([`super::live_state::named_read`]). A natural question is read only when
//! the task connector is registered and takes no required argument;
//! otherwise the model answers as before ([`super::live_state::read_named`]).
//! Test: `super::tests::live_state_unit_tests::natural_task_questions_follow_the_trigger_table`,
//! `super::tests::live_state_unit_tests::advice_questions_about_tasks_are_no_live_read`,
//! `super::tests::live_state_tests::a_natural_live_state_question_triggers_one_engine_read`,
//! `super::tests::live_state_tests::a_natural_question_from_web_chat_triggers_one_engine_read`,
//! `super::tests::live_state_tests::a_web_request_to_reply_or_write_reads_no_task_connector`,
//! `super::tests::live_state_tests::recap_and_draft_questions_read_no_task_connector`,
//! `super::tests::live_state_tests::an_advice_question_about_tasks_keeps_the_models_answer`,
//! `super::tests::live_state_tests::an_event_turn_keeps_the_answer_to_an_advice_question`,
//! `super::tests::live_state_tests::an_event_turn_reads_once_for_a_live_task_question`,
//! `super::tests::live_state_tests::a_which_task_question_keeps_the_forced_read`.

/// Words that name the task list.
pub const TASK_NOUNS: &[&str] = &["task", "tasks", "todo", "todos", "to-do", "to-dos"];

/// First words that open a read of current state; `how` counts only as
/// `how many`.
pub const OPENERS: &[&str] = &[
    "what", "whats", "which", "is", "are", "am", "do", "does", "have", "has", "any", "anything",
    "show", "list", "check", "tell", "give", "get", "read", "can", "could", "please",
];

/// Words that make a task question the owner's own.
pub const OWNER_WORDS: &[&str] = &["my", "our"];

/// Words that ask about the current state of a task.
pub const STATE_WORDS: &[&str] = &[
    "open",
    "pending",
    "outstanding",
    "remaining",
    "left",
    "due",
    "overdue",
    "still",
    "now",
    "currently",
    "current",
    "today",
    "done",
    "finished",
    "completed",
    "closed",
    "unfinished",
];

/// Words that make a question a recap, a draft, a write or advice, never a
/// live read.
pub const NOT_LIVE: &[&str] = &[
    // Drafting.
    "draft",
    "write",
    "compose",
    "rewrite",
    "translate",
    "email",
    "emails",
    "mail",
    "reply",
    "message",
    "letter",
    // Recap of the conversation.
    "summarise",
    "summarize",
    "summary",
    "recap",
    "above",
    "earlier",
    "previous",
    "previously",
    "said",
    "say",
    "mentioned",
    "told",
    // Writes to the task list.
    "add",
    "create",
    "mark",
    "complete",
    "delete",
    "remove",
    "rename",
    "update",
    "edit",
    "move",
    "assign",
    // #13031: advice or planning about tasks; a read would swap the answer.
    // A word that also fits a which-task question (`should`, `best`) is not
    // one: "which of my open tasks should I do first?" keeps the read.
    "tip",
    "tips",
    "advice",
    "strategy",
    "strategies",
    "approach",
    "prioritise",
    "prioritize",
    "prioritising",
    "prioritizing",
    "prioritisation",
    "prioritization",
    "organise",
    "organize",
    "organising",
    "organizing",
    "plan",
    "planning",
];

/// `question` with every quoted span removed: a quoted span runs from an
/// opening `"`, `“` or `` ` `` to its matching close, or to the end.
fn unquoted(question: &str) -> String {
    let mut out = String::with_capacity(question.len());
    let mut close: Option<char> = None;
    for c in question.chars() {
        match close {
            Some(end) if c == end => {
                close = None;
                out.push(' ');
            }
            Some(_) => {}
            None => match c {
                '"' => close = Some('"'),
                '“' => close = Some('”'),
                '`' => close = Some('`'),
                _ => out.push(c),
            },
        }
    }
    out
}

/// Whether `question` asks for the live task list, by the rule in the module
/// doc table.
///
/// Why: a natural live-state question must get the engine read; a recap, a
/// draft, a write or advice (#13031) must not, or the answer check would
/// swap the model's answer for the task list.
/// What: lower-cases `question` without its quoted spans, splits it into
/// words and requires a [`TASK_NOUNS`] word, a first word in [`OPENERS`]
/// (or `how many`), an [`OWNER_WORDS`] or [`STATE_WORDS`] word, and no
/// [`NOT_LIVE`] word.
/// Test: `super::tests::live_state_unit_tests::natural_task_questions_follow_the_trigger_table`,
/// `super::tests::live_state_unit_tests::advice_questions_about_tasks_are_no_live_read`.
pub fn is_live_task_question(question: &str) -> bool {
    let lower = unquoted(question).to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .filter(|w| !w.is_empty())
        .collect();
    let has = |set: &[&str]| words.iter().any(|w| set.iter().any(|s| s == w));
    let opener = match words.as_slice() {
        ["how", "many", ..] => true,
        [first, ..] => OPENERS.iter().any(|o| o == first),
        [] => false,
    };
    let live = has(OWNER_WORDS) || has(STATE_WORDS);
    has(TASK_NOUNS) && opener && live && !has(NOT_LIVE)
}
