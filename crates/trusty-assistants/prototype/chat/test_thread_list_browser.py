"""The thread list's project order and its loading, failed and empty texts (#12453).

Why: a list that is loading or failed must never read "No threads yet", and
"Sort by Project" must follow the titles on screen.
What: opens the page of a disposable mock server in WebKit; the assistant and
thread list answers are this test's own. Skipped without Playwright.
Run: ``python3 -m unittest -v test_thread_list_browser`` from this directory.
"""
import json
import unittest
from pathlib import Path

from test_assistants import A, MockCase

try:
    from playwright.sync_api import sync_playwright
except ImportError:
    sync_playwright = None

LOADING, EMPTY = "Loading threads\u2026", "No threads yet"


def thread(n, project="notes", waiting=0):
    return {"id": "thr_" + str(n) * 16, "assistant": A, "name": f"Plan {n}", "name_source": "model", "project": project,
            "project_source": "root", "parent": None, "created": n, "updated": n, "turn_count": 0, "waiting": waiting}


@unittest.skipUnless(sync_playwright, "Playwright unavailable")
class ThreadListTests(MockCase):
    def setUp(self):
        super().setUp()
        pw = sync_playwright().start()
        self.addCleanup(pw.stop)
        if not Path(pw.webkit.executable_path).exists():
            self.skipTest("Browser unavailable")
        browser = pw.webkit.launch()
        self.addCleanup(browser.close)
        self.page = browser.new_page()
        self.page.set_default_timeout(4000)
        self.answer = {"threads": [], "projects": []}  # None holds the answer; an int is a failure's status
        self.held = []
        self.page.route("**/api/threads?*", self.reply)

    def reply(self, route):
        if self.answer is None:
            self.held.append(route)
        elif isinstance(self.answer, int):
            route.fulfill(status=self.answer, json={"error": "unavailable"})
        else:
            route.fulfill(json=self.answer)

    def open_list(self):
        self.page.locator("#menu-btn").click()

    def start(self):
        self.page.goto(self.base + "/")
        self.page.wait_for_function("document.getElementById('ab-name').textContent === 'Mock A'")

    def expect_state(self, text):
        """The text is shown and is a live region; both tabs show the same one."""
        for tab in ("#tab-threads", "#tab-projects"):
            self.page.locator(tab).click()
            self.page.locator("#threads-screen").get_by_text(text).wait_for()
            status = self.page.locator("#threads-screen").get_by_role("status")
            self.assertIn(text, status.inner_text())
            if text != EMPTY:
                self.assertNotIn(EMPTY, self.page.locator("#threads-screen").inner_text())

    def names(self):
        return self.page.locator("#threads-list .tname").all_text_contents()

    def test_sort_by_project_follows_the_shown_titles_only(self):
        entries = [("p1", "trusty-tools", "~/a"), ("p2", "trusty", "~/z"), ("p3", "Site 2", None), ("p4", "Site", "~/x"),
                   ("p6", "Same", "~/a"), ("p5", "Same", "~/b"), ("p7", "Garden", "~/g")]
        self.answer = {"threads": [thread(6, "p1"), thread(5, "p2"), thread(4, "p3"), thread(3, "p4", waiting=2), thread(2, "p6"), thread(1, "p5")],
                       "projects": [{"name": n, "title": t, "path": p} for n, t, p in entries]}
        self.start()
        self.open_list()
        self.page.locator("#threads-list h3").first.wait_for()
        self.page.locator("#threads-sort").select_option("project")
        heads = "[...document.querySelectorAll('#threads-list h3')].map(h => [h.firstChild.textContent, h.querySelector('.ppath').textContent])"
        order = [["Garden", "~/g"], ["Same", "~/b"], ["Same", "~/a"], ["Site", "~/x"], ["Site 2", "home directory not set"],
                 ["trusty", "~/z"], ["trusty-tools", "~/a"]]
        self.assertEqual(self.page.locator("#threads-list h3 .wait-badge").all_text_contents(), ["2 waiting"])
        self.assertEqual(self.page.evaluate(heads), order)
        self.answer["threads"][1]["waiting"] = 1  # a request arrives in "trusty"
        self.page.locator("#threads-back").click()
        self.open_list()
        self.page.wait_for_function("document.querySelectorAll('#threads-list h3 .wait-badge').length === 2")
        self.assertEqual(self.page.evaluate(heads), order)

    def test_a_load_still_running_says_so_until_the_empty_answer(self):
        self.start()
        self.answer = None
        self.open_list()
        self.page.wait_for_function("!document.getElementById('threads-screen').hidden")
        self.expect_state(LOADING)
        while self.held:
            self.held.pop().fulfill(json={"threads": [], "projects": []})
        self.expect_state(EMPTY)
        self.assertNotIn(LOADING, self.page.locator("#threads-screen").inner_text())

    def test_a_failed_load_with_no_saved_list_says_it_failed(self):
        self.answer = 503
        self.start()
        self.open_list()
        self.expect_state("Couldn\u2019t load the threads (503 unavailable)")
        self.assertEqual(self.names(), [])

    def test_a_failed_load_over_a_saved_list_says_it_may_be_out_of_date(self):
        for threads in ([thread(1)], []):  # an empty saved list too
            with self.subTest(saved=len(threads)):
                self.answer = {"threads": threads, "projects": []}
                self.start()
                self.open_list()
                self.page.wait_for_function("(n) => document.querySelectorAll('#threads-list .tname').length === n", arg=len(threads))
                self.page.wait_for_function("sessionStorage.getItem('trusty.chat.session.v1').includes('/api/threads?assistant=')")
                self.page.locator("#threads-back").click()
                self.answer = 503
                self.open_list()
                self.expect_state("This saved list may be out of date.")
                self.assertEqual(self.names(), [t["name"] for t in threads])

    def test_a_list_opened_before_the_assistants_arrive_fills_itself(self):
        pending = []
        self.page.route("**/api/assistants", lambda route: pending.append(route))
        self.answer = {"threads": [thread(1)], "projects": []}
        with self.page.expect_request("**/api/assistants"):
            self.page.goto(self.base + "/")
        self.open_list()
        self.expect_state(LOADING)
        pending.pop().continue_()
        self.page.locator("#threads-list .tname").wait_for()
        self.assertEqual(self.names(), ["Plan 1"])
        picker = self.page.locator("#threads-assistant")
        self.assertEqual((picker.input_value(), picker.locator("option").count() >= 2), (A, True))
        self.assertTrue(self.page.locator("#threads-screen").is_visible())
        self.assertEqual(self.page.locator("#threads-state").inner_text().strip(), "")

    def test_a_failed_assistant_list_does_not_leave_the_thread_list_loading(self):
        self.page.route("**/api/assistants", lambda route: route.fulfill(status=503, json={"error": "unavailable"}))
        self.page.goto(self.base + "/")
        self.open_list()
        self.expect_state("Couldn\u2019t load the assistants (503 unavailable)")

    def test_a_delete_during_a_load_starts_the_load_again(self):
        self.answer = {"threads": [thread(1), thread(2)], "projects": []}
        self.start()
        self.open_list()
        self.page.locator("#tab-threads").click()
        self.page.locator("#threads-list .tname").first.wait_for()
        self.page.locator("#threads-back").click()
        self.answer = None
        self.open_list()
        gone = thread(2)["id"]
        self.page.route("**/delete", lambda route: route.fulfill(json={"deleted": gone}))
        self.page.locator(f'[data-thread-id="{gone}"] + .delete-thread').click()
        self.answer = {"threads": [thread(1)], "projects": []}
        self.page.locator("#delete-confirm").click()
        self.page.wait_for_function("document.getElementById('threads-state').textContent === ''")
        self.assertEqual(self.names(), ["Plan 1"])
        for route in self.held:  # the cancelled load's late answer changes nothing
            with self.page.expect_response("**/api/threads?*"):
                route.fulfill(json={"threads": [thread(1), thread(2)], "projects": []})
        self.assertEqual(self.names(), ["Plan 1"])


if __name__ == "__main__":
    unittest.main()
