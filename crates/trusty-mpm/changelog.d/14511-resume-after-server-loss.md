Fixed

- After the tmux server is lost, a relaunched session resumes its earlier conversation: `SessionEnd` no longer erases the stored conversation id, it marks it ended, and the next `SessionStart` replaces it. A session that cannot resume now says so with the reason (no stored id, or the transcript is gone) in `tm session ls` and in the `conversation_lost` field of the session JSON. In a shared directory a session never takes a neighbour's stored id ([#14511](https://github.com/bobmatnyc/trusty-tools/issues/14511))
