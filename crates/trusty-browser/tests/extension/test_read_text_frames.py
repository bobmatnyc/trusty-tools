"""page_read text through the shipped extension, with cross-origin frames and closed shadow roots (#14810).

Why: a frame's hidden state, a frame Chrome does not inject into and a closed shadow root are only known to a real
extension.
What: loads the shipped extension with the harness of test_frames_uat.py and reads its a.test page /roots.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_read_text_frames.py
"""

import json

from test_frames_uat import READ, browse, site  # noqa: F401  (`site` is a fixture)

TEXT = {**READ, "include_text": True}


def test_roots_inside_a_permitted_frame_are_read_and_gaps_counted(site, tmp_path):  # noqa: F811
    def body(ask, _child):
        result = ask("page_read", TEXT)["result"]
        text = result["text"]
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
