"""Exercise deletion only on a disposable chat server, never the installed one."""
import unittest
from pathlib import Path

from test_assistants import A, B, MockCase

try:
    from playwright.sync_api import sync_playwright
except ImportError:
    sync_playwright = None


@unittest.skipUnless(sync_playwright, "Playwright unavailable")
class DeleteThreadTests(MockCase):
    def test_remove_current_and_retain_another_assistants_thread(self):
        with sync_playwright() as pw:
            for engine in (pw.webkit, pw.chromium):
                with self.subTest(engine=engine.name):
                    if not Path(engine.executable_path).exists():
                        self.skipTest("Browser unavailable")
                    self.exercise(engine)

    def test_sorted_rows_are_scoped_to_the_selected_assistant(self):
        store = self.srv.assistant(A).threads
        for title, project in [("A2", "Delta"), ("B", "Zulu"), ("A10", "Alpha")]:
            tid = store.create()["id"]
            store.set_name(tid, title)
            store.set_project(tid, project)
        other = self.srv.assistant(B).threads
        other.set_name(other.create()["id"], "Other only")
        with sync_playwright() as pw:
            browser = pw.webkit.launch()
            page = browser.new_page()
            page.set_default_timeout(4000)
            page.goto(self.base + "/")
            page.locator("#menu-btn").click()
            page.locator("#tab-threads").click()
            page.locator(".tname").first.wait_for()
            names = page.locator(".tname")
            for order, expected in [("date", ["A10", "B", "A2"]), ("name", ["A2", "A10", "B"]),
                                    ("project", ["A10", "A2", "B"])]:
                page.locator("#threads-sort").select_option(order)
                self.assertEqual(names.all_text_contents(), expected)
            page.locator("#threads-assistant").select_option(B)
            page.get_by_text("Other only", exact=True).last.wait_for()
            self.assertEqual(names.all_text_contents(), ["Other only"])
            page.locator("#threads-back").click()
            self.assertEqual(page.locator("#ab-name").inner_text(), "Mock B")
            browser.close()

    def exercise(self, engine):
        store = self.srv.assistant(A).threads
        tid = store.create()["id"]
        store.set_name(tid, "Remove this " + engine.name)
        other = self.srv.assistant(B).threads
        kept = other.create()["id"]
        other.set_name(kept, "Keep this " + engine.name)
        browser = engine.launch()
        page = browser.new_page(viewport=dict(width=390, height=760))
        page.set_default_timeout(4500)
        page.goto(self.base + "/")
        page.locator("#menu-btn").click()
        row = page.locator(f'[data-thread-id="{tid}"]')
        row.click()
        page.wait_for_function("document.getElementById('thread-title').textContent.startsWith('Remove this')")
        page.locator("#text").fill("keep draft")
        page.locator("#menu-btn").click()
        remove = page.locator(f'[data-thread-id="{tid}"] + .delete-thread')
        remove.click()
        page.locator("#delete-cancel").click()
        self.assertEqual(store.get(tid)["id"], tid)
        page.locator("#tab-threads").click()
        remove.click()
        page.keyboard.press("Escape")
        self.assertFalse(page.locator("#delete-dialog").is_visible())
        store.add_turn(tid, "pending", "fixture", [])
        remove.click()
        page.locator("#delete-confirm").click()
        page.locator("#delete-error").wait_for()
        self.assertIn("stop", page.locator("#delete-error").inner_text())
        store.finish_turn(tid, "pending", "done", None)
        page.locator("#delete-confirm").click()
        row.wait_for(state="detached")
        self.assertEqual(page.locator(f'[data-thread-id="{kept}"]').count(), 0)
        page.locator("#threads-back").click()
        self.assertEqual(page.locator("#text").input_value(), "keep draft")
        self.assertEqual(page.locator("#thread-title").inner_text(), "Untitled thread")
        self.assertNotIn(tid, page.evaluate("sessionStorage.getItem('trusty.chat.session.v1')"))
        page.reload()
        page.locator("#menu-btn").click()
        page.locator("#threads-assistant").select_option(B)
        page.locator(f'[data-thread-id="{kept}"]').wait_for()
        self.assertEqual(row.count(), 0)
        self.assertEqual(other.get(kept)["id"], kept)
        browser.close()
