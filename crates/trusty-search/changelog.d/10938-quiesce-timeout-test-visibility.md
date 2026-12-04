Changed
- Test builds only: the 1.5 s delete quiesce timeout is now crate-visible, so the keep-data delete/re-open race tests drive a paused clock by its real value. Release builds are unchanged (#10938).
