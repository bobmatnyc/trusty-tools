//! Mail event turns: the pieces that turn the owner's inbox into assistant
//! turns (#12453 M24).
//!
//! Why: M24 lets direct mail to the owner start an assistant turn. The owner
//! ruled which mail counts as direct; that decision is pure and is kept apart
//! from the network, cursor and dispatch code that later slices add here.
//! What: [`classify`] decides, for one Gmail message resource, whether it
//! starts a turn. Nothing calls it yet.
//! Test: `a_plain_message_is_direct`, `each_of_the_four_tabs_is_bulk`.

// #12453: M24.A1 the direct-message classifier, slice S1 of the mail poller.
pub(crate) mod classify;
