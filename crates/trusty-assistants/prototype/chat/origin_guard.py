"""Same-origin and same-host rules for the chat server's HTTP routes.

Why: a page on another site must not drive the prototype from the owner's
browser, including through DNS rebinding, where the attacker's name resolves
to 127.0.0.1 and the browser sends the attacker's ``Host``.
What: ``origin_allowed`` is the POST rule (and the ``Origin`` half of the
docs-route rule); ``host_allowed`` is the ``Host`` rule for every GET
(#12453; first the ``/api/docs/`` routes, #12595); ``check_origin`` validates ``--allow-origin``.
``server.py`` re-exports all three; it sits at its size cap.
Test: ``test_live.OriginTests``, ``test_assistants.AllowOriginTests``,
``test_doc_roots.RouteTests``, ``test_get_host.GetHostTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import re
import urllib.parse
from typing import Optional

ORIGIN_RE = re.compile(r"^https://[a-z0-9-]+(\.[a-z0-9-]+)*\.ts\.net(:[0-9]{1,5})?$")


def check_origin(origin: str) -> str:
    """Return an ``--allow-origin`` value if it is one exact ``https://*.ts.net`` origin."""
    if not ORIGIN_RE.match(origin):
        raise ValueError(f"--allow-origin {origin!r}: expected https://<host>.ts.net[:port], no path")
    return origin


def origin_allowed(
    origin: Optional[str], host: Optional[str], port: int, extra: tuple[str, ...] = ()
) -> bool:
    """Same-origin rule for every POST route.

    Why: a page on another site must not drive the prototype's write routes
    from the owner's browser, including through DNS rebinding.
    What: no ``Origin`` header passes here (browsers send one on every POST);
    ``server.do_POST`` then requires the owner token for it (#13159). Otherwise the origin must be the page's own: ``http://127.0.0.1:<port>``
    or ``http://localhost:<port>`` for the bound port, or ``https://<Host>`` when
    the ``Host`` header names a tailnet ``*.ts.net`` host (the tailnet HTTPS entry
    that proxies here). ``http://<Host>`` for any other host is refused, so a
    rebound attacker domain never matches. ``extra`` holds the exact origins
    given with ``--allow-origin``; each matches only itself.
    Test: ``test_live.OriginTests``, ``test_assistants.AllowOriginTests``.
    """
    if origin is None:
        return True
    if origin in (f"http://127.0.0.1:{port}", f"http://localhost:{port}") or origin in extra:
        return True
    name = (host or "").strip().lower()
    hostname = name.rsplit(":", 1)[0] if name.count(":") == 1 else name
    return bool(hostname.endswith(".ts.net")) and origin.lower() == f"https://{name}"


def host_allowed(host: Optional[str], port: int, extra: tuple[str, ...] = ()) -> bool:
    """``Host`` rule for every GET route (#12453, #12595: DNS rebinding on GET).

    Why: a GET needs no ``Origin``, so a rebound page can read a response
    unless the ``Host`` it sends is refused.
    What: ``Host`` must be ``127.0.0.1:<port>`` or ``localhost:<port>`` for the
    bound port, or exactly the host (with any port) of an ``--allow-origin``
    origin; case is ignored. A bare ``*.ts.net`` host is not enough: tailnet
    access needs ``--allow-origin``. A missing ``Host`` fails.
    Test: ``test_get_host.GetHostTests``, ``test_doc_roots.RouteTests.test_a_foreign_host_is_refused_on_every_docs_route``,
    ``test_doc_roots.RouteTests.test_only_an_allow_origin_tailnet_host_passes``.
    """
    name = (host or "").strip().lower()
    allowed = {f"127.0.0.1:{port}", f"localhost:{port}"}
    allowed.update(urllib.parse.urlsplit(o).netloc.lower() for o in extra)
    return name in allowed
