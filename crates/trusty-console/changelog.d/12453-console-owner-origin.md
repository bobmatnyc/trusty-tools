Security

- `POST /api/console/assistants/{id}/ask` never forwards an ask admitted by the loopback listener, which carries `tailscale serve` traffic, as the owner's: the daemon request carries no `origin`, whatever `Tailscale-User-*`, `X-Forwarded-*` or other headers it holds, and a client-supplied `origin` body field is refused with `400` before any dial ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
