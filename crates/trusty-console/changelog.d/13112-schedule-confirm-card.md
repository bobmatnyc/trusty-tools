Added

- The Trusty Assistants page shows a confirm card under an answer that
  proposes a scheduled task in one fenced `schedule` block
  ([#13112](https://github.com/bobmatnyc/trusty-tools/issues/13112)). The card
  shows the instruction, the schedule in plain words and the browser's time
  zone, plus "Drafts only, never sends" when the task mentions mail or
  messages. Create posts `{instruction, rule, title?, tz}` to the existing
  `POST /api/console/assistants/{id}/plans` route with the browser's zone; a
  400 shows `ta`'s message in the card. A scheduled run, a `plan_` thread or a
  turn of unknown origin gets no card, and a request for several days a week
  is refused with a note.
