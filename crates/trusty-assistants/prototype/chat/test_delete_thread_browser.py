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
        self.assertTrue(page.locator(f'[data-thread-id="{kept}"]').is_visible())
        page.locator("#threads-back").click()
        self.assertEqual(page.locator("#text").input_value(), "keep draft")
        self.assertEqual(page.locator("#thread-title").inner_text(), "Untitled thread")
        self.assertNotIn(tid, page.evaluate("sessionStorage.getItem('trusty.chat.session.v1')"))
        page.reload()
        page.locator("#menu-btn").click()
        page.locator(f'[data-thread-id="{kept}"]').wait_for()
        self.assertEqual(row.count(), 0)
        self.assertEqual(other.get(kept)["id"], kept)
        browser.close()
