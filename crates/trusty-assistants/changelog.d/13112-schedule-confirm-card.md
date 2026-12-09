Added

- Asked to schedule something, the assistant now ends its answer with one
  fenced `schedule` JSON block (`instruction`, `rule`, optional `title`; no
  time zone), and the console's Trusty Assistants page and the ta-chat
  prototype show it as a confirm card
  ([#13112](https://github.com/bobmatnyc/trusty-tools/issues/13112)). The card
  shows the instruction, the schedule in plain words and the browser's time
  zone, and says "Drafts only, never sends" when the task mentions mail or
  messages. The plan is created only when the owner clicks Create, through the
  existing plan route with the browser's zone, and never when an active plan
  with the same instruction and rule already exists ("Already scheduled"). A
  scheduled run, a plan thread
  or a turn of unknown origin never shows a card, and a request for several
  days a week is refused with a note. ta-chat gains `POST /api/plans`, a
  same-origin proxy to the console's create route.
