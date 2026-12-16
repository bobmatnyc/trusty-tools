Added

- The Architect dashboard shows when a decision arrived, `raised Dec 15 16:01` in local time, on an expanded decision's session line. The bundled dashboard store now stamps `created` on a new owner-queue item's first write and keeps it on later writes; an item stored without `created` shows no time ([#13565](https://github.com/bobmatnyc/trusty-tools/issues/13565)).
