"""page_read text through the shipped extension, with cross-origin frames and closed shadow roots (#14810).

Why: a frame's hidden state, a frame Chrome does not inject into and a closed shadow root are only known to a real
extension.
What: loads the shipped extension with the harness of test_frames_uat.py and reads its a.test page /roots.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_read_text_frames.py
"""

import json
import re

import pytest

from test_frames_uat import READ, browse, site  # noqa: F401  (`site` is a fixture)

TEXT = {**READ, "include_text": True}


def test_roots_inside_a_permitted_frame_are_read_and_gaps_counted(site, tmp_path):  # noqa: F811
    def body(ask, _child):
        result = ask("page_read", TEXT)["result"]
        mark = result["text_marker"]
        assert re.fullmatch("[0-9a-f]{10}", mark) and ask("page_read", TEXT)["result"]["text_marker"] != mark
        text = result["text"].replace(mark + " [", "[")
        assert mark not in text and result["text"].count(mark) == 5
        child = next(f["id"] for f in result["frames"] if f["url"].endswith("/roots") and f["id"])
        assert text == (
            "Top button\nTOP-TEXT\n\n[within shadow #1]\nSHADOW-TEXT\n\n[within shadow/iframe #2]\nSAME-FRAME-TEXT"
            f"\n\n[frame {child}]\nChild button\n\nCHILD-TEXT\n\n[within shadow #1]\nCHILD-SHADOW-TEXT"
            "\n\n[within iframe #2]\nCHILD-INNER-TEXT").replace("Top button\nTOP", "Top button\n\nTOP"), text
        # Two closed roots with content; the two b.test frames not shown; the frame that failed to load.
        assert result["text_omitted"] == [{"kind": "closed_shadow", "count": 2}, {"kind": "hidden_frame", "count": 2},
                                          {"kind": "unreadable_frame", "count": 1}]
        assert [d["reason"] for d in result["denied_frames"]] == ["opaque"] and result["truncated"] is False
        assert "LEAK" not in json.dumps(result)
        print(json.dumps(result, indent=1))
    browse(tmp_path, site, ["a.test", "b.test"], body, "/roots")


def test_a_hidden_permitted_frame_gives_no_text(site, tmp_path):  # noqa: F811
    def body(ask, child):
        first = ask("page_read", TEXT)["result"]
        by_name = {e["name"]: e["ref"] for e in first["elements"]}
        assert "Unshown button" in by_name  # The element list is as before.
        for scoped in [ask("page_read", {**TEXT, "scope_ref": by_name["Unshown button"]})["result"]]:
            assert scoped["text"] == "" and scoped["text_omitted"] == [{"kind": "hidden_frame", "count": 1}]
        shown = ask("page_read", {**TEXT, "scope_ref": by_name["Child button"]})["result"]
        assert shown["text"] == "Child button" and "text_omitted" not in shown
    browse(tmp_path, site, ["a.test", "b.test"], body, "/roots")


def test_a_frame_without_permission_is_denied_and_not_counted_twice(site, tmp_path):  # noqa: F811
    def body(ask, _child):
        result = ask("page_read", TEXT)["result"]
        assert "CHILD" not in result["text"]
        assert {d["reason"] for d in result["denied_frames"]} == {"no_permission", "opaque"}
        assert result["text_omitted"] == [{"kind": "closed_shadow", "count": 2}]
    browse(tmp_path, site, ["a.test"], body, "/roots")


def counts(result):
    return {e["kind"]: e["count"] for e in result.get("text_omitted", [])}


# #14812: the review's pages for frames in shadow trees, each beside a shown light-DOM frame. Hidden frames
# give no text; a shown one that shares its place with a hidden one is withheld with it, as unplaced_frame.
@pytest.mark.parametrize("path, wanted, omitted", [
    ("/s-one", {"GTEXT": 0}, {"unplaced_frame": 2}),
    ("/s-none", {"GTEXT": 2}, {"hidden_frame": 1, "closed_shadow": 1}),
    ("/s-hop", {"GTEXT": 0}, {"unplaced_frame": 2}),
    ("/s-mid", {}, {"hidden_frame": 2}),
    ("/s-closed", {}, {"hidden_frame": 1, "closed_shadow": 1}),
    ("/s-mixed", {"FARTEXT": 0, "COVEREDTEXT": 0}, {"unplaced_frame": 3}),
    ("/s-all", {"FARTEXT": 1, "COVEREDTEXT": 1}, {}),
    ("/s-details", {}, {"hidden_frame": 1}),
])
def test_only_shown_frames_in_shadow_trees_give_text(site, tmp_path, path, wanted, omitted):  # noqa: F811
    def body(ask, _child):
        result = ask("page_read", TEXT)["result"]
        assert "LEAK" not in result["text"], result["text"]
        assert {word: result["text"].count(word) for word in wanted} == wanted, (result["text"], counts(result), result["frames"])
        assert counts(result) == {k: n for k, n in omitted.items() if n}, result["text"]
        assert result["denied_frames"] == []
        for ref in [e["ref"] for e in result["elements"] if e["name"] in ("hid", "leaf")]:
            scoped = ask("page_read", {**TEXT, "scope_ref": ref})["result"]
            assert scoped["text"] == "" and sum(counts(scoped).values()) == 1, scoped
    browse(tmp_path, site, ["a.test", "b.test"], body, path)


# #14812: a.test holds a frame of b.test, which has no permission, and that one a frame of a.test. How b.test shows it
# cannot be known, so only the known steps decide; "/d-hides" is the limit that the README names.
@pytest.mark.parametrize("path, leaves, omitted", [
    ("/d-near", 1, {}),
    ("/d-far", 1, {}),
    ("/d-hidden", 0, {"hidden_frame": 1}),
    ("/d-shadows", 0, {"unplaced_frame": 2}),
    ("/d-hides", 1, {}),
])
def test_a_permitted_frame_inside_a_denied_one_follows_the_known_steps(site, tmp_path, path, leaves, omitted):  # noqa: F811
    def body(ask, _child):
        result = ask("page_read", TEXT)["result"]
        assert (result["text"].count("LEAFTEXT"), counts(result)) == (leaves, omitted), result
        assert "LEAK" not in json.dumps(result)
        assert [d["reason"] for d in result["denied_frames"]] == ["no_permission"]
    browse(tmp_path, site, ["a.test"], body, path)


@pytest.mark.parametrize("granted", [["a.test", "b.test"], ["a.test"]], ids=["granted", "denied"])
def test_a_shown_object_is_counted_beside_other_frames(site, tmp_path, granted):  # noqa: F811
    def body(ask, _child):
        result = ask("page_read", TEXT)["result"]
        assert counts(result) == {"unreadable_frame": 1} and "LEAK" not in result["text"], result
    browse(tmp_path, site, granted, body, "/s-object")


def test_a_forged_marker_lacks_the_reply_s_value(site, tmp_path):  # noqa: F811
    def body(ask, child):
        result = ask("page_read", TEXT)["result"]
        lines, frame = result["text"].splitlines(), next(f["id"] for f in result["frames"] if f["id"])
        real = [line for line in lines if line.startswith(result["text_marker"] + " ")]
        assert real == [f"{result['text_marker']} [within shadow #1]", f"{result['text_marker']} [frame {frame}]"]
        assert {"[within shadow #2]", "[frame 2]"} <= set(lines)
        for page in [child, child.parent_frame]:  # Nothing of the value is left in the page.
            assert result["text_marker"] not in page.content()
            assert page.evaluate("() => Object.keys(window).filter(k => /trusty/i.test(k))") == []
    browse(tmp_path, site, ["a.test", "b.test"], body, "/s-forged")


def test_a_scoped_read_counts_a_hidden_cross_origin_frame(site, tmp_path):  # noqa: F811
    def body(ask, child):
        child.parent_frame.evaluate("""() => {
          const box = document.createElement("div");
          box.setAttribute("role", "button");
          box.append("BOX", document.querySelector("iframe").cloneNode());
          box.lastChild.style.visibility = "hidden";
          document.body.append(box);
        }""")
        ref = next(e["ref"] for e in ask("page_read", TEXT)["result"]["elements"] if e["name"] == "BOX")
        result = ask("page_read", {**TEXT, "scope_ref": ref})["result"]
        assert result["text"].strip() == "BOX" and counts(result) == {"hidden_frame": 1}, result
    browse(tmp_path, site, ["a.test", "b.test"], body, "/s-closed")
