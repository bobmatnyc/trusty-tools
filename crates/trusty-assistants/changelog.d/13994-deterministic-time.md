Fixed

- Arrival, lateness and clock-interval questions are computed by the engine, not the model ([#13994](https://github.com/bobmatnyc/trusty-tools/issues/13994), parent #12453). A matched owner question gives the model a `## Computed time facts` block (arrival, signed margin, verdict) and the model still writes the reply, so other requests in the same message are answered. Every turn is offered the read-only `arrival_time` tool for any other phrasing; bad or ambiguous input is a tool error.
- A leave time and an appointment on the same later day ("both tomorrow") no longer add a day to the margin; times written with am/pm come back with am/pm.
