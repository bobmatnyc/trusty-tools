Changed

- Markdown output has a new converter name, `xberg-1.3.10+w1+t2+md2` (was `+md1`), because HTML now converts to different Markdown; Markdown cached under the old name is not reused. Plain output and its name do not change. The worker protocol does not change either, so a `trusty-summarizer-convert` built before this fix is still accepted and still gives the old Markdown: install the matching worker (#14355)
