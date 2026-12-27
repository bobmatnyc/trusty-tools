"""Page-side checks that a photo is converted on the device before it is uploaded (#14350).

Why: phone photos are over the model's limits, may be HEIC, and carry a location. The page must send a
smaller, upright picture without source metadata, or say why not; it must never send the original instead.
What: ``PhotoRulesTests`` runs the page's own script under Node with a stand-in decoder and canvas
(``test_composer_client.PHOTO_STUB``): what is decoded, refused, cancelled, held or left alone.
``ChromePhotoTests`` and ``WebKitPhotoTests`` drive the page in a real browser with pictures drawn there,
and check the uploaded bytes with the server's own rules. All samples are made in code.
Limits: the HEIC sample has a valid container and no picture, so no test here reads a real HEIC; Playwright's
WebKit is not iPhone Safari. The browser classes are skipped without Chrome or Playwright, Node ones without Node.
Run: ``python3 -m unittest -v test_photo_prep`` from this directory (``test_photo_prep.PhotoRulesTests``: Node only).
"""

from __future__ import annotations

import base64
import json
import shutil
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any

import ask_attachments
import server
import turn_files
from test_composer_client import HARNESS, PAGE
from test_layout import chrome
from test_stop_browser import PROBE_HEAD, ProbeHandler, run_probe

try:
    from playwright.sync_api import sync_playwright
except ImportError:
    sync_playwright = None

PLACE = "GPS-51.5000N-0.1200W"  # stands for the location in every sample
# A lossless WebP of 4 x 4 pixels, red then blue: a canvas cannot make an animation.
MOVING_WEBP = "UklGRoQAAABXRUJQVlA4WAoAAAACAAAAAwAAAwAAQU5JTQYAAAAAAAAAAABBTk1GKAAAAAAAAAAAAAMAAAMAAGQAAAJWUDhMDwAAAC8DwAAABxD9j/4HIqL/AQBBTk1GKAAAAAAAAAAAAAMAAAMAAGQAAABWUDhMDwAAAC8DwAAABxDR//4HIqL/AQA="

RULES = HARNESS[: HARNESS.index("const uploads = [];")] + r"""
const PLACE = "__PLACE__";
const uploads = [], posts = [];
const threads = [];
let made = 0, reads = 0, hold = null, down = false;
global.fetch = async (url, opts) => {
  const m = /assistants\/(\w+)\/chat\/attach\?name=([^&]+)$/.exec(url);
  let body = { mode: "console", backend: "fixture", default: "uat",
    assistants: ["uat", "two"].map((id) => ({ id, name: id, instructions: "", answering: 0 })) };
  if (m && down) throw new TypeError("ENGINE TEXT");
  if (m) {
    if (hold) await hold;
    const name = decodeURIComponent(m[2]);
    uploads.push({ aid: m[1], name, type: opts.body.type, text: Buffer.from(await opts.body.arrayBuffer()).toString("latin1").slice(0, 200), same: opts.body === sent, signal: !!opts.signal });
    body = { id: "att" + uploads.length, name, size: opts.body.size };
  } else if (/\/uat\/threads$/.test(url) && opts && opts.method === "POST") {
    made += 1;
    body = { id: "thr_" + String(made).repeat(16), assistant: "uat", name: "t", turn_count: 0, turns: [], updated: made, created: made }; threads.push(body);
  } else if (/\/uat\/threads\/thr_\d+$/.test(url)) { reads += 1; body = threads.find((t) => url.endsWith(t.id));
  } else if (url.startsWith("/api/threads")) body = { threads, projects: [] };
  else if (/chat\/history$/.test(url)) body = { turns: [] };
  else if (/chat\/turn$/.test(url)) { posts.push(JSON.parse(opts.body)); body = { turn_id: "T1", attachments: [] }; }
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 25));
const $ = (id) => document.getElementById(id);
const u16 = (v) => be(2, v), u32 = (v) => be(4, v);
const box = (name, ...parts) => { const b = Buffer.concat(parts); return Buffer.concat([u32(b.length + 8), Buffer.from(name), b]); };
const heic = (w, h) => Buffer.concat([box("ftyp", Buffer.from("heic"), u32(0), Buffer.from("mif1heic")),
  box("meta", u32(0), box("iprp", box("ipco", box("ispe", u32(0), u32(512), u32(512)), box("ispe", u32(0), u32(w), u32(h))))), box("mdat", Buffer.from(PLACE))]);
const notes = () => $("events").children.flatMap((t) => t.children).filter((c) => /\bfail\b/.test(c.className)).map((c) => c.textContent);
let sent = null;
const pick = (...files) => { sent = files[0]; $("file").files = files; $("file").onchange(); };
// One attach: what was uploaded, decoded, encoded and refused because of it.
async function run(content, name, type = "", setup = {}) {
  const was = { size: photo.size, decode: photo.decode, outBytes: photo.outBytes };
  Object.assign(photo, setup, { encodes: [], draws: [], decodes: 0, fills: 0, type: undefined });
  const u = uploads.length, n = notes().length, k = remarks().length;
  pick(new File([content], name, { type })); await tick();
  const r = { uploaded: uploads.slice(u), notes: notes().slice(n), remarks: remarks().slice(k), draws: photo.draws, decodes: photo.decodes, decodedAs: photo.type, encodes: photo.encodes, fills: photo.fills, send: $("send").disabled };
  Object.assign(photo, was);
  return r;
}
const gif = (...pictures) => Buffer.concat([Buffer.from("GIF89a"), Buffer.from([1, 0, 1, 0, 0x80, 0, 0, 255, 0, 0, 0, 0, 255]),
  Buffer.from([0x21, 0xfe, PLACE.length]), Buffer.from(PLACE), Buffer.from([0]),
  ...pictures.map((c) => Buffer.from([0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44 + 8 * c, 1, 0])), Buffer.from([0x3b])]);
const webp = (flags) => Buffer.concat([Buffer.from("RIFF"), Buffer.from([22, 0, 0, 0]), Buffer.from("WEBPVP8X"), Buffer.from([10, 0, 0, 0, flags, 0, 0, 0, 39, 0, 0, 29, 0, 0])]);
const apng = (frames) => { const b = png(40, 30); return Buffer.concat([b.subarray(0, 33), u32(8), Buffer.from("acTL"), u32(frames), u32(0), u32(0), b.subarray(33)]); };
const avif = (brand) => Buffer.concat([box("ftyp", Buffer.from(brand), u32(0), Buffer.from("mif1")), heic(40, 30).subarray(24)]);
const remarks = () => $("events").children.flatMap((t) => t.children).filter((c) => /\bnote\b/.test(c.className)).map((c) => c.textContent);
const broken = async () => { throw new Error("EncodingError"); };
const out = {};
(async () => {
  new Function(code)(); await tick();
  const exif = "Exif\0\0" + PLACE;
  out.small_jpeg = await run(jpeg(640, 480, exif), "a.jpg", "image/jpeg", { size: [640, 480] });
  out.small_png = await run(png(640, 480, PLACE), "a.PNG", "image/png", { size: [640, 480] });
  out.big_jpeg = await run(jpeg(4032, 3024, exif, 6 * 1024 * 1024), "big.jpeg", "image/jpeg", { size: [4032, 3024] });
  out.mp24 = await run(jpeg(5712, 4284, exif), "p.jpg", "image/jpeg", { size: [5712, 4284] });
  out.tall = await run(png(1170, 12000), "tall.png", "image/png", { size: [1170, 12000] });
  out.png_too_big = await run(png(2000, 2000), "shot.png", "image/png", { size: [2000, 2000], outBytes: (t) => t === "image/png" ? 3750001 : 9 });
  out.never_fits = await run(png(2000, 2000), "noise.png", "image/png", { size: [2000, 2000], outBytes: () => 3750001 });
  out.untyped_jpeg = await run(jpeg(640, 480, exif), "scan", "", {});
  out.mislabelled = await run(jpeg(640, 480, exif), "photo.heic", "text/plain", {});
  out.png_as_text = await run(png(640, 480, PLACE), "notes.txt", "text/plain", {});
  out.heic_ok = await run(heic(4032, 3024), "IMG_1.HEIC", "image/heic", {});
  out.heic_refused = await run(heic(4032, 3024), "IMG_1.HEIC", "image/heic", { decode: broken });
  out.heic_as_jpg = await run(heic(4032, 3024), "IMG_2.jpg", "image/jpeg", { decode: broken });
  out.heic_huge = await run(heic(9000, 9000), "IMG_3.HEIC", "", {});
  out.undecodable = await run(jpeg(640, 480), "bad.jpg", "image/jpeg", { decode: broken });
  out.cut_jpeg = await run(jpeg(640, 480).subarray(0, -2), "cut.jpg", "image/jpeg", {});
  out.cut_png = await run(png(640, 480).subarray(0, -12), "cut.png", "image/png", {});
  out.garbage = await run(Buffer.from("not a picture"), "x.jpg", "image/jpeg", {});
  out.tiff = await run(Buffer.concat([Buffer.from("II*\0"), Buffer.from(PLACE)]), "raw", "", {});
  out.bomb = await run(png(30000, 30000), "bomb.png", "image/png", {});
  out.over_input = await run(Buffer.alloc(50 * 1024 * 1024 + 1, 0xff), "vast.jpg", "image/jpeg", {});
  out.text = await run("plain text II* BM", "n.txt", "text/plain", {});
  out.svg = await run("<svg/>", "d.svg", "image/svg+xml", {});
  out.big_text = await run(Buffer.alloc(5 * 1024 * 1024 + 1, 97), "big.txt", "text/plain", {});
  out.gif_moving = await run(gif(0, 1), "a.gif", "image/gif"); out.gif_still = await run(gif(0), "a.gif", "image/gif");
  out.webp_moving = await run(webp(2), "a.webp", "image/webp"); out.webp_still = await run(webp(0), "a.webp", "image/webp");
  out.png_moving = await run(apng(2), "a.png", "image/png"); out.png_still = await run(png(40, 30), "a.png", "image/png");
  out.avif_moving = await run(avif("avis"), "a.avif", "image/avif"); out.avif_still = await run(avif("avif"), "a.avif", "image/avif");
  out.cut_gif = await run(gif(0, 1).subarray(0, -5), "cut.gif", "image/gif");
  out.cut_heic = await run(heic(40, 30).subarray(0, -5), "cut.heic", "image/heic");
  out.cut_avif = await run(avif("avif").subarray(0, -5), "cut.avif", "image/avif");
  out.no_data_heic = await run(heic(40, 30).subarray(0, -(PLACE.length + 8)), "none.heic", "image/heic");
  const raws = { cr3: box("ftyp", Buffer.from("crx "), u32(1), Buffer.from("crx isom")), rw2: Buffer.from("IIU\0\x18\0\0\0"), orf: Buffer.from("IIRO\x08\0\0\0"),
    raf: Buffer.from("FUJIFILMCCD-RAW 0201\0\0"), jp2: Buffer.concat([u32(12), Buffer.from("jP  \r\n"), Buffer.from([0x87, 10])]),
    j2k: Buffer.from([0xff, 0x4f, 0xff, 0x51]), psd: Buffer.from("8BPS\0\x01\0\0") };
  for (const [ext, head] of Object.entries(raws)) out["raw_" + ext] = await run(Buffer.concat([head, Buffer.from(PLACE)]), "untyped", "");
  for (const ext of ["cr2", "cr3", "nef", "arw", "rw2", "orf", "raf", "jp2", "j2k", "jpe", "psd", "svgz"]) out["name_" + ext] = await run(PLACE, "x." + ext, "");
  out.jpe = await run(jpeg(640, 480, exif), "p.jpe", "");
  const inner = '<svg xmlns="http://www.w3.org/2000/svg"><image href="data:image/jpeg;base64,/9j/4AAQ"/></svg>';
  out.svg_picture = await run(inner, "d.svg", "image/svg+xml");
  out.svg_untyped = await run('<?xml version="1.0"?>\n' + inner, "drawing", "");
  out.svg_utf16 = await run(Buffer.from("\ufeff" + inner, "utf16le"), "w.svg", "");
  out.xml = await run('<?xml version="1.0"?><a>data:image/png</a>', "a.xml", "text/xml");
  out.words = await run("The JXL format is new", "a.new", "");
  out.pdf = await run(Buffer.from("%PDF-1.7\n\x00\x01"), "a.pdf", "application/pdf");
  photo.broken = true; out.engine = await run(jpeg(640, 480), "e.jpg", "image/jpeg"); photo.broken = false;
  down = true; out.offline = await run("text", "o.txt", "text/plain"); down = false;
  const unread = new File(["t"], "gone.txt"); unread.slice = () => ({ arrayBuffer: async () => { throw new Error("ENGINE TEXT"); } });
  const n0 = notes().length; pick(unread); await tick(); out.unread = notes().slice(n0);
  const dt = (f) => ({ types: ["Files"], files: [f], dropEffect: "none" }), at = uploads.length;
  $("compose").l.drop({ preventDefault() {}, dataTransfer: dt(new File([jpeg(640, 480, exif)], "drop.jpg")) }); await tick();
  $("text").l.paste({ preventDefault() {}, clipboardData: dt(new File([png(640, 480, PLACE)], "paste.png")) }); await tick();
  out.other_ways = uploads.slice(at).map((u) => [u.name, u.text.includes(PLACE)]);

  // Send waits; the chip's x cancels; the next file goes on.
  const fresh = async () => { $("new-btn").onclick(); await tick(); };
  const chips = () => $("pending").children.map((c) => c.textContent);
  const decode = photo.decode;
  await fresh();
  let release; photo.decode = () => new Promise((r) => { release = r; });
  const before = chips().length, u0 = uploads.length;
  pick(new File([jpeg(640, 480)], "one.jpg"), new File(["t"], "two.txt")); await tick();
  $("text").value = "look"; $("compose").onsubmit({ preventDefault() {} }); await tick();
  out.waiting = { send: $("send").disabled, posts: posts.length, text: $("text").value, chips: chips().slice(before) };
  $("pending").children[before]?.children.at(-1).onclick(); await tick();
  release?.(); await tick();
  out.removed = { uploaded: uploads.slice(u0).map((u) => u.name), send: $("send").disabled, chips: chips().slice(before) };
  // A new thread, a saved one (drawn from the snapshot, then from the server) and another assistant, while a picture
  // is decoded; the late result lands nowhere and the note is there after the new thread is drawn.
  const saved = async () => {
    $("menu-btn").onclick(); await tick(); $("tab-threads").onclick();
    const all = (n) => [n, ...n.children.flatMap(all)], r = reads;
    all($("threads-list")).filter((n) => n.className === "trow").at(-1).onclick(); await tick();
    out.server_drew = reads > r;
  };
  for (const [key, leave] of [["thread", fresh], ["saved", saved], ["assistant", async () => { $("assistant").onclick({ target: { closest: () => ({ dataset: { aid: "two" } }) } }); await tick(); }]]) {
    const u = uploads.length, c = chips().length;
    pick(new File([jpeg(640, 480)], "late.jpg")); await tick();
    const during = chips().length - c;
    await leave(); release?.(); await tick();
    out[key] = { during, uploaded: uploads.length - u, late: chips().filter((x) => x.includes("late.jpg")).length, send: $("send").disabled, note: $("editor-note").textContent };
    if (key !== "assistant") $("editor-note").textContent = "";
  }
  $("text").value = "next"; $("compose").onsubmit({ preventDefault() {} }); out.sent_note = $("editor-note").textContent; await tick();
  // The same while the converted picture is on its way to the server.
  photo.decode = decode;
  $("assistant").onclick({ target: { closest: () => ({ dataset: { aid: "uat" } }) } }); await tick();
  let go; hold = new Promise((r) => { go = r; });
  pick(new File([jpeg(640, 480)], "slow.jpg")); await tick();
  await fresh(); go(); await tick();
  out.upload_late = chips().filter((x) => x.includes("slow.jpg")).length;
  console.log(JSON.stringify(out)); process.exit(0);
})().catch((e) => { console.error(e); process.exit(1); });
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class PhotoRulesTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(RULES.replace("__PLACE__", PLACE), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60, check=False)
        assert run.returncode == 0, run.stderr
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def sent(self, key: str) -> dict[str, Any]:
        self.assertEqual((len(self.got[key]["uploaded"]), self.got[key]["notes"]), (1, []), key)
        up: dict[str, Any] = self.got[key]["uploaded"][0]
        return up

    def refused(self, key: str, name: str, *parts: str) -> None:
        r = self.got[key]
        self.assertEqual((r["uploaded"], len(r["notes"]), r["send"]), ([], 1, False), key)
        for part in (name, *parts):
            self.assertIn(part, r["notes"][0], key)

    def test_every_image_is_drawn_anew_and_named_by_its_new_type(self) -> None:
        for key, name, kind in (
                ("small_jpeg", "a.jpg", "image/jpeg"), ("small_png", "a.png", "image/png"), ("big_jpeg", "big.jpg", "image/jpeg"),
                ("mp24", "p.jpg", "image/jpeg"), ("untyped_jpeg", "scan.jpg", "image/jpeg"), ("mislabelled", "photo.jpg", "image/jpeg"),
                ("png_as_text", "notes.txt.png", "image/png"), ("heic_ok", "IMG_1.jpg", "image/jpeg")):
            with self.subTest(key):
                up = self.sent(key)
                self.assertEqual((up["name"], up["type"], self.got[key]["decodes"]), (name, kind, 1))
                self.assertNotIn(PLACE, up["text"])
                _type, _quality, w, h = self.got[key]["encodes"][-1]
                self.assertEqual(self.got[key]["draws"], [[0, 0, w, h]], "the whole picture is drawn once")
        self.assertEqual(self.got["other_ways"], [["drop.jpg", False], ["paste.png", False]])
        self.assertEqual(self.got["mislabelled"]["decodedAs"], "image/jpeg", "the browser is told the type by content")

    def test_the_picture_is_made_smaller_only_when_it_has_to_be(self) -> None:
        self.assertEqual(self.got["small_jpeg"]["encodes"], [["image/jpeg", 0.85, 640, 480]])
        for key, ratio in (("big_jpeg", 4 / 3), ("mp24", 4 / 3), ("tall", 1170 / 12000)):
            _kind, _quality, w, h = self.got[key]["encodes"][-1]
            self.assertLessEqual(max(w, h), ask_attachments.MAX_IMAGE_SIDE, key)
            self.assertLess(w * h, 5_000_000, key)
            self.assertAlmostEqual(w / h, ratio, 2)
        self.assertGreater(self.got["tall"]["encodes"][0][2], 650, "a tall screenshot became too narrow to read")

    def test_a_png_that_does_not_fit_becomes_a_jpeg_on_white(self) -> None:
        self.assertEqual((self.got["small_png"]["fills"], self.got["png_too_big"]["fills"]), (0, 1))
        self.assertEqual(self.sent("png_too_big")["name"], "shot.jpg")
        self.refused("never_fits", "noise.png", "over 3.75 MB", "crop it")

    def test_a_heic_the_browser_cannot_read_is_refused_with_what_to_do(self) -> None:
        for key, name in (("heic_refused", "IMG_1.HEIC"), ("heic_as_jpg", "IMG_2.jpg")):
            self.refused(key, name, "is a HEIC photo that this browser cannot read; save it as a JPEG or PNG")

    def test_a_damaged_or_unknown_image_is_refused_and_never_sent_as_it_is(self) -> None:
        for key, name, decodes in (("undecodable", "bad.jpg", 1), ("cut_jpeg", "cut.jpg", 0), ("cut_png", "cut.png", 0),
                                   ("garbage", "x.jpg", 0), ("tiff", "raw", 0)):
            self.refused(key, name, "is damaged or not an image this browser can read; save it as a JPEG or PNG")
            self.assertEqual(self.got[key]["decodes"], decodes, key)

    def moving(self, kind: str, name: str) -> None:
        for state, remarks in (("moving", [f"a.{kind} is an animation; only its first picture is sent."]), ("still", [])):
            key = f"{kind}_{state}"
            self.assertEqual((self.sent(key)["name"], self.got[key]["remarks"]), (name, remarks), key)

    def test_a_gif_with_a_second_picture_is_attached_with_one_note(self) -> None:
        self.moving("gif", "a.png")

    def test_a_webp_with_the_animation_bit_is_attached_with_one_note(self) -> None:
        self.moving("webp", "a.png")

    def test_a_png_with_an_animation_chunk_is_attached_with_one_note(self) -> None:
        self.moving("png", "a.png")

    def test_an_avif_sequence_is_attached_with_one_note(self) -> None:
        self.moving("avif", "a.png")

    def test_a_cut_off_gif_heic_or_avif_is_refused_before_it_is_decoded(self) -> None:
        for key, name in (("cut_gif", "cut.gif"), ("cut_heic", "cut.heic"), ("cut_avif", "cut.avif"), ("no_data_heic", "none.heic")):
            self.refused(key, name, "is damaged or not an image this browser can read")
            self.assertEqual(self.got[key]["decodes"], 0, key)

    def test_camera_raw_and_other_pictures_are_refused_by_content_or_name(self) -> None:
        keys = [k for k in self.got if k.startswith(("raw_", "name_"))]
        self.assertEqual(len(keys), 19)
        for key in keys:
            self.refused(key, "untyped" if key.startswith("raw_") else "x." + key[5:], "is damaged or not an image this browser can read")
        self.assertEqual(self.sent("jpe")["name"], "p.jpg")

    def test_an_svg_with_a_picture_inside_is_refused(self) -> None:
        for key, name in (("svg_picture", "d.svg"), ("svg_untyped", "drawing"), ("svg_utf16", "w.svg")):
            self.refused(key, name, "is an SVG with a picture inside", "save it as a JPEG or PNG")

    def test_a_failure_note_carries_no_browser_error_text(self) -> None:
        self.refused("engine", "e.jpg", "could not be converted in this browser; save it as a JPEG or PNG")
        self.refused("offline", "o.txt", "upload failed: the server did not answer; try again")
        self.assertEqual(self.got["unread"], ["attach failed: gone.txt could not be read; choose it again"])
        self.assertNotIn("ENGINE TEXT", json.dumps(self.got))

    def test_size_and_dimensions_are_checked_before_anything_is_decoded(self) -> None:
        for key, name, why in (("bomb", "bomb.png", "over 64 megapixels"), ("heic_huge", "IMG_3.HEIC", "over 64 megapixels"),
                               ("over_input", "vast.jpg", "over 50 MB")):
            self.refused(key, name, why, "make it smaller")
            self.assertEqual(self.got[key]["decodes"], 0, key)

    def test_a_file_that_is_no_image_is_uploaded_as_it_is_up_to_5_mb(self) -> None:
        for key, name in (("text", "n.txt"), ("svg", "d.svg"), ("xml", "a.xml"), ("words", "a.new"), ("pdf", "a.pdf")):
            up = self.sent(key)
            self.assertEqual((up["name"], up["same"], self.got[key]["decodes"]), (name, True, 0))
        self.refused("big_text", "big.txt", "is over 5 MB")
        self.assertNotRegex(PAGE.read_text("utf-8"), r'<input[^>]*id="file"[^>]*accept', "an accept list would hide text files")

    def test_send_waits_for_the_conversion_and_removing_the_item_cancels_it(self) -> None:
        w = self.got["waiting"]
        self.assertEqual((w["send"], w["posts"], w["text"]), (True, 0, "look"))
        self.assertEqual([c.startswith("preparing: ") for c in w["chips"]], [True, True])
        r = self.got["removed"]
        self.assertEqual((r["uploaded"], r["send"], len(r["chips"])), (["two.txt"], False, 1))

    def test_leaving_the_thread_cancels_and_no_late_result_lands_in_another(self) -> None:
        for key in ("thread", "saved", "assistant"):
            self.assertEqual({k: self.got[key][k] for k in ("during", "uploaded", "late", "send")},
                             {"during": 1, "uploaded": 0, "late": 0, "send": False}, key)
            self.assertEqual(self.got[key]["note"], "attach cancelled: late.jpg was not ready when you left the thread", key)
        self.assertTrue(self.got["server_drew"])
        self.assertEqual(self.got["sent_note"], "", "a sent message leaves the old note standing")
        self.assertEqual(self.got["upload_late"], 0)


# Draws each sample in the browser, attaches it through the page's file input, and records the uploaded bytes.
PROBE = (PROBE_HEAD + r"""
const PLACE = "__PLACE__";
const bytes = async (blob) => new Uint8Array(await blob.arrayBuffer());
const u16 = (v) => [v >> 8 & 255, v & 255], u32 = (v) => [...u16(v >>> 16), ...u16(v)];
const chars = (s) => [...s].map((c) => c.charCodeAt(0));
function draw(w, h, paint) { const c = document.createElement("canvas"); c.width = w; c.height = h; paint(c.getContext("2d"), w, h); return c; }
const blobOf = (c, type, q) => new Promise((r) => c.toBlob(r, type, q));
const halves = (x, w, h) => { x.fillStyle = "#ff0000"; x.fillRect(0, 0, w / 2, h); x.fillStyle = "#0000ff"; x.fillRect(w / 2, 0, w / 2, h); };
const quarters = (x, w, h) => [["#ff0000", 0, 0], ["#0000ff", 1, 0], ["#00ff00", 0, 1], ["#ffffff", 1, 1]].forEach(([c, i, j]) => {
  x.fillStyle = c; x.fillRect(i * w / 2, j * h / 2, w / 2, h / 2); });
const noise = (alpha) => (x, w, h) => {
  const d = x.createImageData(w, h), a = new Uint32Array(d.data.buffer); let s = 12345;
  for (let i = 0; i < a.length; i += 1) { s ^= s << 13; s ^= s >>> 17; s ^= s << 5; a[i] = alpha ? s : s | 0xff000000; }
  x.putImageData(d, 0, 0);
};
// A JPEG with an EXIF block: the orientation, a GPS block (latitude 51 N), and PLACE as its description.
async function withExif(blob, orientation) {
  const b = await bytes(blob), text = [...chars(PLACE), 0];
  const entry = (tag, type, n, value) => [...u16(tag), ...u16(type), ...u32(n), ...value];
  const ifd0 = 8, gps = ifd0 + 2 + 36 + 4, lat = gps + 2 + 24 + 4, desc = lat + 24;
  const tiff = [...chars("MM"), 0, 42, ...u32(ifd0), ...u16(3), ...entry(0x010e, 2, text.length, u32(desc)), ...entry(0x0112, 3, 1, [...u16(orientation), 0, 0]),
    ...entry(0x8825, 4, 1, u32(gps)), ...u32(0), ...u16(2), ...entry(1, 2, 2, [78, 0, 0, 0]), ...entry(2, 5, 3, u32(lat)), ...u32(0),
    ...[51, 1, 30, 1, 0, 1].flatMap(u32), ...text];
  const app1 = [...chars("Exif"), 0, 0, ...tiff];
  return new Blob([b.slice(0, 2), new Uint8Array([0xff, 0xe1, ...u16(app1.length + 2), ...app1]), b.slice(2)], { type: "image/jpeg" });
}
function crc(b) { let c = -1; for (const x of b) { c ^= x; for (let k = 0; k < 8; k += 1) c = c >>> 1 ^ (c & 1 ? 0xedb88320 : 0); } return ~c >>> 0; }
async function withText(blob) { // a PNG with PLACE in a text chunk after IHDR
  const b = await bytes(blob), body = chars("tEXtLocation").concat(0, chars(PLACE));
  return new Blob([b.slice(0, 33), new Uint8Array([...u32(body.length - 4), ...body, ...u32(crc(body))]), b.slice(33)], { type: "image/png" });
}
const box = (name, ...parts) => { const b = parts.flat(); return [...u32(b.length + 8), ...chars(name), ...b]; };
const base64 = (blob) => new Promise((r) => { const f = new FileReader(); f.onload = () => r(f.result.split(",")[1]); f.readAsDataURL(blob); });
let upload = null;
async function attach(key, blob, name) {
  const w = W(), fetched = w.fetch, box = $("file"), dt = new w.DataTransfer();
  upload = null;
  w.fetch = (url, o) => { if (/chat\/attach\?/.test(url)) upload = { name: decodeURIComponent(url.split("name=")[1]), body: o.body }; return fetched.call(w, url, o); };
  const notes = () => [...D().querySelectorAll(".ev.fail, .ev.note")].map((e) => e.textContent), before = notes().length;
  let last = performance.now(), gap = 0;
  const beat = setInterval(() => { const now = performance.now(); gap = Math.max(gap, now - last); last = now; }, 10), start = last;
  dt.items.add(new w.File([blob], name, { type: blob.type })); box.files = dt.files;
  box.dispatchEvent(new w.Event("change"));
  await until(key, () => !D().querySelector(".chip.preparing"), 40000);
  clearInterval(beat); w.fetch = fetched;
  const r = { notes: notes().slice(before), input: blob.size, gap: Math.round(gap), ms: Math.round(performance.now() - start) };
  if (upload) {
    const img = await createImageBitmap(upload.body).catch(() => null);
    r.name = upload.name; r.data = await base64(upload.body);
    if (img) {
      const x = draw(img.width, img.height, (c) => c.drawImage(img, 0, 0)).getContext("2d"), at = (px, py) => [...x.getImageData(px, py, 1, 1).data];
      r.top = at(img.width >> 1, img.height >> 3); r.bottom = at(img.width >> 1, img.height - 1 - (img.height >> 3)); r.corner = at(2, 2);
      r.quarters = [[1, 1], [3, 1], [1, 3], [3, 3]].map(([i, j]) => at(img.width * i >> 2, img.height * j >> 2).slice(0, 3).map((v) => v > 127 ? 1 : 0).join(""));
    }
  }
  out[key] = r;
}
addEventListener("load", () => finish(async () => {
  await ready();
  await attach("rotated", await withExif(await blobOf(draw(400, 300, halves), "image/jpeg", 0.9), 6), "turned.jpg");
  for (const o of [2, 3, 6, 8]) await attach("turn" + o, await withExif(await blobOf(draw(400, 300, quarters), "image/jpeg", 0.9), o), "t.jpg");
  const gif = (...colours) => new Blob([new Uint8Array([...chars("GIF89a"), 1, 0, 1, 0, 0x80, 0, 0, 255, 0, 0, 0, 0, 255,
    ...colours.flatMap((c) => [0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44 + 8 * c, 1, 0]), 0x3b])], { type: "image/gif" });
  await attach("gif_moving", gif(0, 1), "a.gif"); await attach("gif_still", gif(0), "a.gif");
  await attach("webp_moving", new Blob([Uint8Array.from(atob("__WEBP__"), (c) => c.charCodeAt(0))], { type: "image/webp" }), "a.webp");
  await attach("big_jpeg", await withExif(await blobOf(draw(4032, 3024, noise(false)), "image/jpeg", 0.9), 1), "big.jpg");
  await attach("mp24", await withExif(await blobOf(draw(5712, 4284, halves), "image/jpeg", 0.8), 6), "p24.jpg");
  const shape = (x, w, h) => { x.fillStyle = "#00ff00"; x.fillRect(w / 4, 0, w / 2, h); };
  await attach("clear_png", await withText(await blobOf(draw(400, 300, shape), "image/png")), "clear.png");
  await attach("big_png", await withText(await blobOf(draw(2200, 2200, (x, w, h) => { noise(true)(x, w, h); x.clearRect(0, 0, 40, 40); }), "image/png")), "layers.png");
  const cut = await blobOf(draw(400, 300, noise(false)), "image/png");
  await attach("cut", cut.slice(0, cut.size >> 1, "image/png"), "cut.png");
  const ftyp = box("ftyp", chars("heic"), u32(0), chars("mif1heic")), size = box("ispe", u32(0), u32(4032), u32(3024));
  await attach("heic", new Blob([new Uint8Array([...ftyp, ...box("meta", u32(0), box("iprp", box("ipco", size))), ...box("mdat", chars(PLACE))])], { type: "image/heic" }), "IMG_1.HEIC");
  await attach("text", new Blob(["plain words"], { type: "text/plain" }), "n.txt");
}));
</script></body></html>""").replace("__PLACE__", PLACE).replace("__WEBP__", MOVING_WEBP)


class PhotoBytes:
    """The checks on the bytes a real browser uploaded; ``got`` is the probe's record."""

    got: dict[str, Any]

    def picture(self: Any, key: str, kind: str) -> tuple[int, int]:
        self.assertNotIn("error", self.got)
        r = self.got[key]
        self.assertEqual(r["notes"], [], key)
        data = base64.b64decode(r["data"])
        self.assertEqual(ask_attachments.classify(r["name"], data), kind, key)
        self.assertLessEqual(len(data), ask_attachments.MAX_IMAGE_BYTES, key)
        self.assertNotIn(PLACE.encode(), data, key)
        self.assertNotIn(b"\x88\x25\x00\x04", data[:4096], f"{key}: a GPS block")
        size = turn_files.image_size(data)
        self.assertIsNotNone(size, key)
        self.assertLessEqual(max(size), ask_attachments.MAX_IMAGE_SIDE, key)
        self.assertLessEqual(size[0] * size[1], ask_attachments.MAX_IMAGE_PIXELS, key)
        return size

    def test_a_rotated_photo_arrives_upright_without_its_location(self: Any) -> None:
        for key in ("rotated", "mp24"):  # stored lying, red left and blue right; turned: red on top
            w, h = self.picture(key, "image/jpeg")
            self.assertLess(w, h, key)
            top, bottom = self.got[key]["top"], self.got[key]["bottom"]
            self.assertTrue(top[0] > 200 and top[2] < 60 and bottom[2] > 200 and bottom[0] < 60, (key, top, bottom))

    def test_mirrored_and_turned_photos_arrive_as_they_are_meant_to_be_seen(self: Any) -> None:
        red, blue, green, white = "100", "001", "010", "111"  # stored: red, blue over green, white
        for key, want in (("turn2", [blue, red, white, green]), ("turn3", [white, green, blue, red]),
                          ("turn6", [green, red, white, blue]), ("turn8", [blue, white, red, green])):
            self.picture(key, "image/jpeg")
            self.assertEqual(self.got[key]["quarters"], want, key)

    def test_an_animation_arrives_as_its_first_picture_with_one_note(self: Any) -> None:
        self.assertNotIn("error", self.got)
        for key, name, first in (("gif_moving", "a.gif", [255, 0, 0, 255]), ("webp_moving", "a.webp", [255, 0, 0, 255])):
            r = self.got[key]
            self.assertEqual(r["notes"], [f"{name} is an animation; only its first picture is sent."])
            self.assertEqual((ask_attachments.classify(r["name"], base64.b64decode(r["data"])), r["name"]), ("image/png", "a.png"))
            self.assertEqual(r["top"], first, key)
        self.picture("gif_still", "image/png")

    def test_a_photo_over_the_limits_arrives_within_them(self: Any) -> None:
        self.assertGreater(self.got["big_jpeg"]["input"], 5 * 1024 * 1024)
        self.picture("big_jpeg", "image/jpeg")
        self.assertLess(self.got["mp24"]["gap"], 3000, "the page stood still")

    def test_transparency_stays_in_a_png_that_fits_and_turns_white_in_one_that_does_not(self: Any) -> None:
        self.assertEqual(self.picture("clear_png", "image/png"), (400, 300))
        self.assertEqual(self.got["clear_png"]["corner"][3], 0)
        self.picture("big_png", "image/jpeg")
        self.assertEqual(self.got["big_png"]["name"], "layers.jpg")
        self.assertGreater(min(self.got["big_png"]["corner"]), 235)

    def test_unreadable_images_are_refused_and_text_is_untouched(self: Any) -> None:
        self.assertNotIn("error", self.got)
        for key, part in (("cut", "cut.png is damaged"), ("heic", "IMG_1.HEIC is a HEIC photo that this browser cannot read")):
            self.assertNotIn("data", self.got[key], key)
            self.assertIn(part, " ".join(self.got[key]["notes"]), key)
        self.assertEqual((self.got["text"]["name"], base64.b64decode(self.got["text"]["data"])), ("n.txt", b"plain words"))


@unittest.skipUnless(chrome(), "Chrome is not installed")
class ChromePhotoTests(PhotoBytes, unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.got, _ = run_probe(PROBE, live=False)


@unittest.skipUnless(sync_playwright, "Playwright unavailable")
class WebKitPhotoTests(PhotoBytes, unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory(prefix="ta-photo-ui-") as d, sync_playwright() as pw:
            if not Path(pw.webkit.executable_path).exists():
                raise unittest.SkipTest("Browser unavailable")
            srv = server.make_server(port=0, delay=0.0, run_dir=Path(d) / "run")
            srv.RequestHandlerClass = ProbeHandler
            ProbeHandler.probe, ProbeHandler.console, ProbeHandler.record = PROBE, None, {}
            ProbeHandler.got = threading.Event()
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            browser = pw.webkit.launch()
            try:
                page = browser.new_page()
                page.goto("http://127.0.0.1:%d/probe.html" % srv.server_address[1])
                for _ in range(180):  # wait_for_timeout keeps the page's events running
                    if ProbeHandler.got.is_set():
                        break
                    page.wait_for_timeout(500)
            finally:
                browser.close()
                srv.shutdown()
                srv.server_close()
        assert ProbeHandler.got.is_set(), "the probe never reported"
        cls.got = dict(ProbeHandler.record)


if __name__ == "__main__":
    unittest.main(verbosity=2)
