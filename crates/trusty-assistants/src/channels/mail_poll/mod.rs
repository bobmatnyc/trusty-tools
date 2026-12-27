//! Mail event turns: the pieces that turn the owner's inbox into assistant
//! turns (#12453 M24).
//!
//! Why: M24 lets direct mail to the owner start an assistant turn. The owner
//! ruled which mail counts as direct; that decision is pure and is kept apart
//! from the network, cursor and dispatch code that later slices add here.
//! What: [`classify`] decides, for one Gmail message resource, whether it
//! starts a turn; [`turn_text`] builds the turn text a direct message posts,
//! with every sender-written field marked as untrusted data. #12800: a
//! plan's routine check (`crate::plan::check_mail`) uses both; no poller does
//! yet.
//! Test: `a_plain_message_is_direct`, `each_of_the_four_tabs_is_bulk`,
//! `event_text_marks_mail_fields_as_untrusted_data`.

// #12453: M24.A1 the direct-message classifier, slice S1 of the mail poller.
pub(crate) mod classify;
// #12453: M24.A2 the untrusted-data turn text, slice S2 of the mail poller.
pub(crate) mod turn_text;
