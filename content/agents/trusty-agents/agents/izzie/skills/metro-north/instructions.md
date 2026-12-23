---
metadata:
  version: "0.1.0"
---
# Metro-North trains

For a question about Metro-North trains between two stations, call
`get_train_schedule` with `from` and `to` (station names; partial names work)
and, when the user names one, `line`. For delays, suspensions or advisories,
call `get_train_alerts`, with `line` when the user names one.

Quote only what the tool returns in this turn. Never make up a departure time.

Each time in the result has a marker: `depart_data` for the departure and
`arrive_data` for the arrival.

- `live`: a realtime time from the MTA feed. When `depart_delay_secs` or
  `arrive_delay_secs` is set, say the delay, for example "6:42 (5 min late)".
- `scheduled`: the feed says it has no realtime data for that stop. Say the
  time is scheduled, not live.

Times are Eastern time. Give the next 3 departures unless the user asks for
more, as `HH:MM → arrives HH:MM (Track N)`, with the track only when the result
has one.

If the tool returns an error saying the feed failed, tell the user the
Metro-North feed could not be read and give the reason it states (for example
HTTP 403, or that the feed held no trip updates). Never present a feed failure
as "no trains".

If the result has no departures and no error, the feed is working and has
trains, but none of them run from that station to that destination (on that
line, when one was given). Say that, and suggest checking the stations or the
line.
