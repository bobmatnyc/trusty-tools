"""HTTP routes for long-form Markdown writing (#12602).

Why: the document view edits the owner's own ``.md`` files under the
``--doc-root`` folders, one block at a time, and asks an assistant to
rewrite one block. ``server.py`` sits at its size cap, so the routes live
here; the file logic is ``doc_store.py`` and the block model ``md_blocks.py``.
What: ``GET /docs`` serves ``static/docs.html``. Every other route checks
``Host`` and ``Origin`` with ``doc_routes.refused`` (a POST has already
passed ``origin_allowed`` in ``server.py``):

- ``GET /api/docs/blocks?root=&path=``: ``{"root", "path", "name",
  "file_hash", "blocks": [{"index", "kind", "start_line", "end_line",
  "hash", "text"}]}``; the document goes to the top of the recent list;
- ``GET /api/docs/recent``: ``{"recent": [{"root", "path"}], "writer"}``;
- ``POST /api/docs/create`` ``{root, folder, name}``: a new ``.md`` stub, 409
  if the file exists;
- ``POST /api/docs/block`` ``{root, path, file_hash, block_hash, index,
  text}``: one block replaced; 409 ``{"conflict", "doc", "disk_block",
  "mine"}`` when the block changed on disk;
- ``POST /api/docs/append`` ``{root, path, file_hash, text}``: new blocks at
  the end;
- ``POST /api/docs/undo`` ``{root, path}``: the last write reverted, 409 when
  its text changed since;
- ``POST /api/docs/ask`` ``{root, path, file_hash, prompt, assistant?,
  scope?: "block"|"document", block_hash, index}``: the assistant's
  proposal ``{"assistant", "scope", "file_hash", "block_hash", "index",
  "before", "after"}``; nothing is written. Live mode asks through the
  console ask route with the block, the heading outline and the blocks
  either side; mock mode answers with ``mock_stream.mock_edit``. The
  assistant defaults to ``writing-assistant`` when the ``--assistants``
  allowlist has it, else the default assistant; an id outside the
  allowlist is 404 before any console request.

The undo stacks and the recent list live in ``<data dir>/<writer>/docs/``.
There is no delete, rename or move route.
Test: ``test_longform.RouteTests``, ``test_longform.LiveAskTests``,
``test_longform_browser.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import json
import urllib.parse
from http import HTTPStatus
from pathlib import Path
from typing import Any

import architect_chat
import design_assets
import mock_stream
from console_backend import BackendError
from doc_roots import DocRootError
from doc_routes import refused
from doc_store import DocConflict, DocStore
from workspace import WorkspaceError

PAGE = Path(__file__).resolve().parent / "static" / "docs.html"
WRITER = "writing-assistant"
MAX_WRITE_BODY = 2 * 1024 * 1024
MAX_PROMPT = 4000
MAX_CONTEXT = 4000  # characters of each neighbouring block sent with a prompt
POST_ROUTES = ("/api/docs/create", "/api/docs/block", "/api/docs/append", "/api/docs/undo", "/api/docs/ask")


def writer(server: Any) -> str:
    """``writing-assistant`` when allowlisted, else the server's default assistant."""
    return WRITER if server.assistants.allows(WRITER) else server.assistants.default_id


def store(server: Any) -> DocStore:
    """The server's ``DocStore``; rebuilt when ``server.doc_roots`` is replaced."""
    found = getattr(server, "_doc_store", None)
    if found is None or found.roots is not server.doc_roots:
        found = DocStore(server.doc_roots, server.assistants.run_dir / writer(server) / "docs")
        server._doc_store = found
    return found


def _field(body: dict[str, Any], key: str, kind: type = str) -> Any:
    value = body.get(key)
    if not isinstance(value, kind) or isinstance(value, bool):
        raise DocRootError(HTTPStatus.BAD_REQUEST, f"expected {key!r} as {kind.__name__}")
    return value


def _one(query: dict[str, list[str]], key: str) -> str:
    values = query.get(key, [])
    if len(values) != 1:
        raise DocRootError(HTTPStatus.BAD_REQUEST, f"expected one {key!r} value")
    return values[0]


def serve_get(handler: Any) -> bool:
    """Answer ``GET /docs``, ``/api/docs/blocks`` or ``/api/docs/recent``; False for any other path."""
    url = urllib.parse.urlsplit(handler.path)
    if url.path == "/docs":
        handler._send_bytes(HTTPStatus.OK, design_assets.versioned_page(PAGE.read_bytes()), "text/html; charset=utf-8")
        return True
    if url.path not in ("/api/docs/blocks", "/api/docs/recent"):
        return False
    if refused(handler):
        return True
    docs = store(handler.server)
    try:
        if url.path == "/api/docs/recent":
            handler._json(HTTPStatus.OK, {"recent": docs.recent(), "writer": writer(handler.server)})
            return True
        query = urllib.parse.parse_qs(url.query, keep_blank_values=True)
        handler._json(HTTPStatus.OK, docs.load(_one(query, "root"), _one(query, "path")))
    except DocRootError as e:
        handler._json(e.status, {"error": str(e)})
    return True


def _read_body(handler: Any) -> dict[str, Any]:
    try:
        length = int(handler.headers.get("Content-Length", "0"))
    except ValueError:
        length = -1
    if length < 0 or length > MAX_WRITE_BODY:
        handler.close_connection = True
        raise DocRootError(HTTPStatus.REQUEST_ENTITY_TOO_LARGE, "body too large")
    try:
        body = json.loads(handler.rfile.read(length) or b"{}")
    except ValueError:
        raise DocRootError(HTTPStatus.BAD_REQUEST, "body is not JSON") from None
    if not isinstance(body, dict):
        raise DocRootError(HTTPStatus.BAD_REQUEST, "body is not a JSON object")
    return body


def serve_post(handler: Any, path: str) -> bool:
    """Answer one of ``POST_ROUTES``; False for any other path."""
    if path not in POST_ROUTES:
        return False
    if refused(handler):
        return True
    docs = store(handler.server)
    try:
        body = _read_body(handler)
        root = _field(body, "root")
        if path == "/api/docs/create":
            out = docs.create(root, _field(body, "folder"), _field(body, "name"))
        elif path == "/api/docs/block":
            out = docs.write_block(root, _field(body, "path"), file_hash=_field(body, "file_hash"),
                                   block_hash=_field(body, "block_hash"), index=_field(body, "index", int),
                                   text=_field(body, "text"))
        elif path == "/api/docs/append":
            out = docs.append(root, _field(body, "path"), file_hash=_field(body, "file_hash"), text=_field(body, "text"))
        elif path == "/api/docs/undo":
            out = docs.undo(root, _field(body, "path"))
        else:
            out = _ask(handler, docs, root, body)
            if out is None:
                return True
        handler._json(HTTPStatus.OK, out)
    except DocConflict as e:
        handler._json(HTTPStatus.CONFLICT, e.body)
    except DocRootError as e:
        handler._json(e.status, {"error": str(e)})
    except BackendError as e:
        handler._json(HTTPStatus.BAD_GATEWAY, {"error": str(e)})
    return True


def _ask(handler: Any, docs: DocStore, root: str, body: dict[str, Any]) -> Any:
    """The assistant's proposal for one block (or new blocks at the end); None when answered 404."""
    srv = handler.server
    aid = body.get("assistant") or writer(srv)
    if not isinstance(aid, str) or srv.assistant(aid) is None:
        handler._json(HTTPStatus.NOT_FOUND, {"error": "unknown assistant"})
        return None
    try:
        architect_chat.check_indirect(aid)  # #14124: this ask is no relay turn
    except WorkspaceError as e:
        raise DocRootError(e.status, str(e)) from None
    prompt, rel = _field(body, "prompt"), _field(body, "path")
    if not prompt.strip() or len(prompt) > MAX_PROMPT:
        raise DocRootError(HTTPStatus.BAD_REQUEST, f"a prompt is 1 to {MAX_PROMPT} characters")
    scope = body.get("scope", "block")
    if scope == "document":
        ctx = docs.doc_context(root, rel)
        before, block_hash, index = "", None, None
    elif scope == "block":
        ctx = docs.context(root, rel, file_hash=_field(body, "file_hash"), block_hash=_field(body, "block_hash"),
                           index=_field(body, "index", int))
        before, block_hash, index = ctx["block"].text, ctx["block"].hash, ctx["block"].index
    else:
        raise DocRootError(HTTPStatus.BAD_REQUEST, 'scope is "block" or "document"')
    if srv.backend is None:
        after = mock_stream.mock_edit(before, prompt, scope)
    else:
        after = unwrap(srv.backend.ask(question(ctx, prompt, scope), instance=aid))
    return {"assistant": aid, "scope": scope, "file_hash": ctx["file_hash"], "block_hash": block_hash,
            "index": index, "before": before, "after": after}


def _fenced(text: Any, empty: str) -> str:
    body = empty if text is None else str(text)[:MAX_CONTEXT]
    return f"<<<\n{body}\n>>>"


def question(ctx: dict[str, Any], prompt: str, scope: str) -> str:
    """The console question for a prompt: the instruction, the heading outline and the context blocks.

    Test: ``test_longform.LiveAskTests.test_a_block_prompt_asks_the_writing_assistant_with_outline_and_neighbours``.
    """
    lines = [f'You are helping write the Markdown document "{ctx["name"]}".', "", "Heading outline:"]
    lines += [f"- {h}" for h in ctx["outline"][:80]] or ["- (no headings)"]
    if scope == "block":
        lines += ["", "Block before:", _fenced(ctx["prev"], "(start of document)"),
                  "", "Block to rewrite:", _fenced(ctx["block"].text, ""),
                  "", "Block after:", _fenced(ctx["next"], "(end of document)"),
                  "", f"Instruction: {prompt}", "",
                  "Reply with the rewritten block only, as Markdown, with no commentary."]
    else:
        lines += ["", "Last block:", _fenced(ctx["last"], "(empty document)"), "", f"Instruction: {prompt}", "",
                  "Reply with only the new Markdown blocks to add at the end, with no commentary."]
    return "\n".join(lines)


def unwrap(answer: str) -> str:
    """An answer wrapped whole in one ```markdown fence, unwrapped; anything else as given."""
    text = answer.strip()
    lines = text.split("\n")
    if len(lines) >= 3 and lines[0].strip() in ("```", "```markdown", "```md") and lines[-1].strip() == "```":
        return "\n".join(lines[1:-1])
    return text
