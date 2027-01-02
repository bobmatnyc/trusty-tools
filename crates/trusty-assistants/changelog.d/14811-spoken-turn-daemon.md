Security

- A turn marked `"spoken": true` never approves, confirms or answers a pending action or memory change (Refs #14811). The ask daemon runs it as `chat` at every protocol, answers a spoken "yes" with a fixed reply that points at the approval card, and logs it as `chat`, so a later typed yes still grants. A spoken request goes at protocol 9, which an older daemon refuses, and a non-boolean `spoken` is a bad request. The daemon status reply names `features: ["spoken_turn_v1"]`.
