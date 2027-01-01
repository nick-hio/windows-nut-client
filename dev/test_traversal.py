"""Run the real History controls with the simulator and screenshot dependencies."""

from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
import unittest
from urllib.parse import parse_qs, urlparse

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
        target = datetime.now(timezone.utc).date() - timedelta(days=2)
        start = (target - timedelta(days=1)).isoformat() + "T23:30"
        page.evaluate("wall => traversal.model.jump(wall)", start)
        key = page.evaluate("day => Date.parse(day)", target.isoformat())
        page.locator(f'.overDays [data-day="{key}"]').click()
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertEqual(page.evaluate("traversal.model.time.local(traversal.model.start)"),
                         target.isoformat() + "T23:30")

    def test_show_keeps_precise_time_when_fields_are_unchanged(self):
        page = self.page
        page.evaluate("""() => {
            const model = traversal.model;
            model.set(Math.floor(model.now / 60000) * 60000 - 63211, 1);
            return model.commit();
        }""")
        start = page.evaluate("traversal.model.start")
        page.click("#dayOpen")
        page.click("#show")
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertEqual(page.evaluate("traversal.model.start"), start)

    def test_navigation_uses_the_pending_window(self):
        page = self.page
        held = []
        page.route("**/api/history?*minutes=360", held.append, times=1)
        page.click("#timeline360")
        page.locator("#ruler .frame").press("ArrowLeft")
        page.wait_for_selector("#archive:not([aria-busy])")
        held.pop().continue_()
        self.assertEqual(page.evaluate("traversal.model.range"), 360)

        page.click("#dayBack")
        page.wait_for_selector("#archive:not([aria-busy])")
        page.route("**/api/history?*minutes=360", held.append, times=1)
        now = page.evaluate("""() => {
            document.getElementById("now").click();
            dayBack.click();
            return traversal.model.now;
        }""")
        page.wait_for_selector("#archive:not([aria-busy])")
        held.pop().continue_()
        self.assertEqual(page.evaluate("traversal.model.end"), now - 86400000)

    def test_strip_advances_when_status_crosses_midnight(self):
        page = self.page
        labels = page.locator(".overDays")
        before = labels.inner_text()
        page.evaluate("traversal.updateBounds(traversal.model.now + 86400000)")
        self.assertNotEqual(labels.inner_text(), before)

    def test_end_grip_shows_the_actual_hour_when_midnight_is_skipped(self):
        page = self.page
        page.evaluate("localStorage.setItem('wnc.timeZone', 'America/Santiago')")
        page.reload()
        page.click("#historyNav")
        page.locator("#ruler .lane.mine").wait_for(state="attached")
        page.evaluate('traversal.model.jump("2024-09-07T23:00")')
        self.assertEqual(page.locator('[data-grip=end] b').inner_text(), "01:00")

    def test_new_range_supersedes_wheel_and_held_edge(self):
        page = self.page
        # Hold the range response until after the wheel timer would have fired.
        held = []
        page.route("**/api/history?*minutes=360", held.append, times=1)
        page.evaluate("""() => {
            ruler.dispatchEvent(new WheelEvent("wheel", {deltaX:-200}));
            timeline360.click();
        }""")
        page.wait_for_timeout(250)
        grip = page.locator('.grip[data-grip="start"]').bounding_box()
        x, y = grip["x"] + grip["width"] - 5, grip["y"] + 50
        page.mouse.move(x, y)
        page.mouse.down()
        held[0].continue_()
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertEqual(page.evaluate("traversal.model.range"), 360)
        page.mouse.move(x - 12, y)
        page.mouse.up()
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertEqual(page.evaluate("traversal.model.range"), 360)

    def test_tap_in_a_long_outage_uses_the_pointer_time(self):
        page = self.page

        def outage(route):
            end = int(parse_qs(urlparse(route.request.url).query)["end"][0])
            route.fulfill(json={"end": end, "start": end-86400000, "older": 1, "history": [
                {"at": end-15*3600000, "power": "on_battery"},
                {"at": end-9*3600000, "power": "online"},
            ]})

        page.route("**/api/history?timeline=1440&end=*", outage)
        day = datetime.now(timezone.utc).date() - timedelta(days=7)
        page.evaluate("""day => {
            const m = traversal.model;
            m.set(Date.parse(day + 'T12:00Z'), 15);
            return m.commit();
        }""", day.isoformat())
        page.locator("#ruler .out").wait_for(state="attached")
        start = page.evaluate("traversal.model.start")
        box = page.locator("#ruler").bounding_box()
        page.mouse.click(box["x"] + box["width"] * .9, box["y"] + 45)
        page.wait_for_selector("#archive:not([aria-busy])")
        # 40% of the 45-minute ruler, rounded to a minute.
        self.assertAlmostEqual(page.evaluate("traversal.model.start") - start, 18 * 60000, delta=60000)

    def test_late_preview_catches_up_to_the_selected_window(self):
        page = self.page
        held = []
        page.route("**/api/history?timeline=*&source=office*", held.append, times=1)
        page.evaluate("traversal.invalidate()")
        with page.expect_request("**/api/history?timeline=*&source=office*"):
            page.evaluate("traversal.model.latest()")
        page.evaluate("traversal.model.latest()")
        end = page.evaluate("traversal.model.end")
        with page.expect_request(f"**/api/history?timeline=*&end={end}&source=office*"):
            held[0].continue_()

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
