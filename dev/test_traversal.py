"""Run the real History controls with the simulator and screenshot dependencies."""

from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
import unittest

from playwright.sync_api import sync_playwright
from simulate import simulation


class TraversalTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        stack = ExitStack()
        cls.addClassCleanup(stack.close)
        _, _, port, _ = stack.enter_context(simulation())
        playwright = stack.enter_context(sync_playwright())
        cls.browser = playwright.chromium.launch()
        cls.addClassCleanup(cls.browser.close)
        cls.url = f"http://127.0.0.1:{port}"

    def setUp(self):
        self.page = self.browser.new_page(timezone_id="UTC", reduced_motion="reduce", has_touch=True)
        self.addCleanup(self.page.close)
        self.page.set_default_timeout(5000)
        self.page.goto(self.url)
        self.page.click("#historyNav")
        self.page.locator("#ruler .lane.mine").wait_for(state="attached")

    def test_day_label_sets_start_date_of_overnight_window(self):
        page = self.page
        yesterday = datetime.now(timezone.utc).date() - timedelta(days=1)
        start = (yesterday - timedelta(days=1)).isoformat() + "T23:30"
        page.evaluate("wall => traversal.model.jump(wall)", start)
        key = page.evaluate("day => Date.parse(day)", yesterday.isoformat())
        page.locator(f'.overDays [data-day="{key}"]').click()
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertEqual(page.evaluate("traversal.model.time.local(traversal.model.start)"),
                         yesterday.isoformat() + "T23:30")

    def test_vertical_touch_does_not_seek(self):
        page = self.page
        start = page.evaluate("traversal.model.start")
        box = page.locator("#over").bounding_box()
        session = page.context.new_cdp_session(page)
        for y in (12, 36):  # Day label, then activity strip.
            touch = dict(x=box["x"] + 40, y=box["y"] + y)
            session.send("Input.dispatchTouchEvent", dict(type="touchStart", touchPoints=[touch]))
            self.assertEqual(page.evaluate("traversal.model.start"), start)
            session.send("Input.dispatchTouchEvent", dict(type="touchCancel", touchPoints=[]))
            self.assertEqual(page.evaluate("traversal.model.start"), start)

    def test_mobile_status_and_calendar_survive_a_failed_return(self):
        page = self.page
        page.set_viewport_size({"width": 390, "height": 844})
        page.click("#home")
        page.route("**/api/history?minutes=*", lambda route: route.fulfill(status=503, body="Unavailable"), times=1)
        page.click("#historyNav")
        page.wait_for_selector("#notice:not(:empty)")
        page.wait_for_selector("#action")
        page.wait_for_selector("#mode")
        page.click("#dayOpen")
        page.wait_for_selector("#dayPop:popover-open")

    def test_reel_accumulates_small_trackpad_steps(self):
        page = self.page
        page.click("#dayOpen")
        minutes = page.locator("wnc-reel").last
        old = minutes.evaluate("el => el.value")
        for pixels in (1, 1, 38):
            minutes.dispatch_event("wheel", {"deltaY": pixels})
        self.assertEqual(minutes.evaluate("el => el.value"), (old + 1) % 60)


if __name__ == "__main__":
    unittest.main()
