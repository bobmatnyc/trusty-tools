"""Page-side checks that the attach icon, a drop and a paste share one upload path.

Why: #12594 adds drop and paste to the composer; each must upload through the
same code as the attach icon, keep the 5 MB refusal, and stay off while a
turn runs (the icon is disabled then).
What: runs the page's own script under Node against a stand-in DOM (the
``test_viz_client.py`` approach) whose elements record their event listeners.
Fetch answers from a test-only table and records every attach upload.
Limits: no layout and no real DataTransfer; ``test_layout.py`` fires real
drag and paste events in Chrome.
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_composer_client`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_stream_reader import STREAM_STUB

PAGE = Path(__file__).resolve().parent / "static" / "index.html"

# #14350: a stand-in for the browser's picture decoder and canvas. Image takes its size from ``photo.size`` and its
# decode result from ``photo.decode``; canvas records each draw and encode. A canvas nobody drew on gives no blob.
PHOTO_STUB = r"""
const photo = { size: [40, 30], decode: async () => {}, outBytes: () => 9, decodes: 0, draws: [], encodes: [], fills: 0, blobs: new Map() };
const makeUrl = URL.createObjectURL;
URL.createObjectURL = (b) => { const u = makeUrl.call(URL, b); photo.blobs.set(u, b); return u; };
global.Image = class {
  decode() { photo.decodes += 1; photo.type = photo.blobs.get(this.src).type; return photo.decode(); }
  get naturalWidth() { return photo.size[0]; }
  get naturalHeight() { return photo.size[1]; }
};
function canvasNode(t) {
  t.getContext = () => ({ drawImage(img, ...at) { t.drawn = img instanceof Image; photo.draws.push(at); }, fillRect() { photo.fills += 1; } });
  t.toBlob = (done, type, quality) => {
    if (photo.broken) throw new TypeError("ENGINE TEXT");
    photo.encodes.push([type, quality === undefined ? null : quality, t.width, t.height]);
    done(!t.drawn ? null : new Blob([Buffer.alloc(photo.outBytes(type, quality))], { type }));
  };
  return t;
}
// A PNG or JPEG header with the given size, a text or EXIF segment, and no picture data: the stand-in never decodes.
const be = (n, v) => { const b = Buffer.alloc(n); b.writeUIntBE(v, 0, n); return b; };
const png = (w, h, note = "") => Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 13, 10, 26, 10]), be(4, 13), Buffer.from("IHDR"), be(4, w), be(4, h),
  Buffer.from([8, 6, 0, 0, 0]), be(4, 0), be(4, note.length), Buffer.from("tEXt" + note), be(4, 0), be(4, 0), Buffer.from("IEND"), be(4, 0)]);
const jpeg = (w, h, exif = "", body = 0) => Buffer.concat([Buffer.from([0xff, 0xd8, 0xff, 0xe1]), be(2, exif.length + 2), Buffer.from(exif),
  Buffer.from([0xff, 0xc0, 0, 11, 8]), be(2, h), be(2, w), Buffer.from([1, 1, 17, 0, 0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0]), Buffer.alloc(body, 7), Buffer.from([0xff, 0xd9])]);
"""

HARNESS = r"""
const fs = require("fs");
const html = fs.readFileSync(process.argv[2], "utf8");
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
function node(tag) {
  const t = { tagName: String(tag).toLowerCase(), children: [], attrs: {}, dataset: {}, style: {}, l: {},
    hidden: false, value: "", disabled: false, className: "", _text: "", scrollHeight: 32 };
  const p = new Proxy(t, { get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); } });
  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === "string" ? text(x) : x));
  t.replaceChildren = (...xs) => { t.children = []; t.append(...xs); };
  t.setAttribute = (k, v) => { t.attrs[k] = String(v); };
  t.addEventListener = (k, f) => { t.l[k] = f; };
  t.classList = { add(c) { t.className = (t.className + " " + c).trim(); },
    remove(c) { t.className = t.className.split(" ").filter((x) => x && x !== c).join(" "); } };
  Object.defineProperty(t, "textContent", {
    get() { return t._text + t.children.map((c) => c.textContent).join(""); },
    set(v) { t.children = []; t._text = String(v); } });
  return p;
}
const text = (s) => ({ tagName: "#text", children: [], textContent: String(s) });
const byId = {};
global.document = { getElementById: (id) => (byId[id] = byId[id] || node("div")),
  createElement: (tag) => tag === "canvas" ? canvasNode(node(tag)) : node(tag), createElementNS: (ns, tag) => node(tag), createTextNode: text };
global.window = global;
""" + STREAM_STUB + PHOTO_STUB + r"""const uploads = [];
global.fetch = async (url, opts) => {
  const m = /\/chat\/attach\?name=([^&]+)$/.exec(url);
  let body = { mode: "console", backend: "fixture", default: "uat", assistants: [{ id: "uat", name: "uat", instructions: "", answering: 0 }] };
  if (/chat\/history$/.test(url)) body = { backend: "fixture", turns: [] };
  if (m && m[1] === "fail.txt") return { ok: false, status: 500, json: async () => ({ error: "disk full" }) }; // #12453
  if (m) { uploads.push(decodeURIComponent(m[1])); body = { id: "att" + uploads.length, name: decodeURIComponent(m[1]), size: opts.body.size }; }
  if (/chat\/turn$/.test(url)) body = { turn_id: "T1", attachments: [] };
  return { ok: true, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 20));
const file = (name, size = 3) => new File([/png$/.test(name) ? png(40, 30) : Buffer.alloc(size, 97)], name);
const ev = (extra) => { const e = { prevented: false, preventDefault() { e.prevented = true; }, ...extra }; return e; };
const dt = (files) => ({ types: files.length ? ["Files"] : ["text/plain"], files, dropEffect: "none" });
const step = async (f) => { const before = uploads.length; const r = f(); await tick(); return { prevented: r && r.prevented, uploaded: uploads.slice(before), status: byId.status.textContent }; };
const out = {};
(async () => {
  new Function(code)();
  await tick();
  out.icon = await step(() => { byId.file.files = [file("icon.txt")]; byId.file.onchange(); });
  out.drop = await step(() => { const e = ev({ dataTransfer: dt([file("d1.txt"), file("big.bin", 6 * 1024 * 1024), file("d2.txt")]) }); byId.compose.l.drop(e); return e; });
  out.paste_file = await step(() => { const e = ev({ clipboardData: dt([file("image.png")]) }); byId.text.l.paste(e); return e; });
  out.paste_text = await step(() => { const e = ev({ clipboardData: dt([]) }); byId.text.l.paste(e); return e; });
  out.pending = byId.pending.children.length;
  out.text_drop = await step(() => { const e = ev({ dataTransfer: dt([]) }); byId.compose.l.drop(e); return e; });
  // #12453: a refused and a failed attachment each leave a fail note in the transcript.
  out.attach_fail = await step(() => { byId.file.files = [file("huge.bin", 6 * 1024 * 1024), file("fail.txt")]; byId.file.onchange(); });
  out.attach_fail.notes = byId.events.children.flatMap((t) => t.children).filter((c) => /\bfail\b/.test(c.className)).map((c) => c.textContent);
  // A turn that never finishes keeps the composer busy: Send and the icon are disabled.
  byId.text.value = "question"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  out.busy = { send: byId.send.disabled, attach: byId["attach-btn"].disabled };
  out.busy_drop = await step(() => { const e = ev({ dataTransfer: dt([file("late.txt")]) }); byId.compose.l.drop(e); return e; });
  out.busy_paste = await step(() => { const e = ev({ clipboardData: dt([file("late.png")]) }); byId.text.l.paste(e); return e; });
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ComposerClientTests(unittest.TestCase):
    got: dict

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(HARNESS)
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60, check=False)
        assert run.returncode == 0, run.stderr
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_icon_drop_and_file_paste_upload_through_one_path(self) -> None:
        self.assertEqual(self.got["icon"]["uploaded"], ["icon.txt"])
        self.assertEqual(self.got["drop"]["uploaded"], ["d1.txt", "d2.txt"])
        self.assertTrue(self.got["drop"]["prevented"])
        self.assertEqual(self.got["paste_file"]["uploaded"], ["image.png"])
        self.assertTrue(self.got["paste_file"]["prevented"])
        self.assertEqual(self.got["pending"], 4, "every upload shows as a pending chip")

    def test_drop_keeps_the_5_mb_refusal(self) -> None:
        self.assertNotIn("big.bin", self.got["drop"]["uploaded"])

    def test_a_refused_or_failed_attachment_shows_a_note_in_the_transcript(self) -> None:
        # #12453 M16: the notice sits in the transcript, not only in the More popover status.
        notes = self.got["attach_fail"]["notes"]
        self.assertEqual(len(notes), 3, notes)  # the earlier drop's big.bin, then huge.bin and fail.txt
        for note, name, why in zip(notes, ("big.bin", "huge.bin", "fail.txt"), ("over 5 MB", "over 5 MB", "upload failed")):
            self.assertIn(name, note)
            self.assertIn(why, note)
        self.assertEqual(self.got["attach_fail"]["uploaded"], [])

    def test_text_paste_and_text_drop_are_left_to_the_browser(self) -> None:
        for key in ("paste_text", "text_drop"):
            self.assertEqual(self.got[key]["uploaded"], [], key)
            self.assertFalse(self.got[key]["prevented"], key)

    def test_drop_and_paste_attach_nothing_while_a_turn_runs(self) -> None:
        self.assertEqual(self.got["busy"], {"send": True, "attach": True})
        for key in ("busy_drop", "busy_paste"):
            self.assertEqual(self.got[key]["uploaded"], [], key)
            self.assertIn("attach unavailable while a turn runs", self.got[key]["status"], key)


if __name__ == "__main__":
    unittest.main(verbosity=2)
