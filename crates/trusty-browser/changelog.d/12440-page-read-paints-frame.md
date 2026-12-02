Fixed

- `page_read` of a background tab returns a streamed page's rendered content, not its loading fallback: a hidden tab draws no frames, so a Suspense swap waiting on one never ran. The read now forces one frame with a discarded CDP capture first, without activating the tab. When it cannot, it still reads and the reply names why in `unpainted` (`debugger_busy`, `timed_out` or `capture_failed`) (Refs #12440).
