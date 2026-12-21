Added

- A device approval page at `/tools/presence/` lists pending presence requests, enrols a passkey, and approves a request with it through tm's `mpm.presence.*` methods. It is served only on the https `tailscale serve` front, to the configured owner login; plain loopback and the plain-HTTP tailnet listener are refused, and tm unreachable is a 503 ([#13963](https://github.com/bobmatnyc/trusty-tools/issues/13963)).
