Fixed

- A scheduled task keeps the time zone the owner names. The assistant writes
  the zone in its schedule block, and ta-chat's card shows it and creates the
  plan in it; with no zone named the browser's zone still applies. A zone that
  is unknown or only an offset is refused with a message, never replaced
  ([#14325](https://github.com/bobmatnyc/trusty-tools/issues/14325)).
