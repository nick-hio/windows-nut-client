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

    def test_language_choices_match_the_embedded_catalogs(self):
        choices = self.page.locator("#language option").evaluate_all("options => options.map(o => o.value).sort()")
        self.assertEqual(choices, self.page.evaluate("Object.keys(catalogs).sort()"))

    def test_phone_navigation_fits_each_language(self):
        page = self.page
        page.set_viewport_size({"width": 320, "height": 900})
        page.click("#preferences")
        page.evaluate("document.fonts.ready")
        for language in page.evaluate("Object.keys(catalogs)"):
            if page.input_value("#language") != language:
                page.select_option("#language", language)
                page.click("#prefssave")
            self.assertTrue(page.locator("aside nav, aside nav button").evaluate_all(
                "items => items.every(item => item.scrollWidth <= item.clientWidth)"), language)

    def test_cached_history_follows_language_when_refresh_fails(self):
        page = self.page
        event_type = page.locator("#eventType")
        event_type.select_option(label="On battery", force=True)
        self.assertEqual(event_type.input_value(), "on_battery")
        count = page.locator("#archiveEvents .entry").count()
        self.assertGreater(count, 0)
        page.click("#preferences")
        page.select_option("#language", "de-DE")
        page.click("#prefssave")
        page.route("**/api/history?minutes=*", lambda route: route.fulfill(status=503, body="NUT timed out"), times=1)
        page.click("#historyNav")
        page.wait_for_selector("#retryArchive")
        self.assertIn(" von ", page.locator("#eventsPage").text_content())
        self.assertIn(" von ", page.locator("#rowsPage").text_content())
        self.assertEqual(page.locator("#eventType option").first.text_content(), "Alle Ereignisse")
        self.assertEqual(event_type.input_value(), "")  # Leaving History resets the filters.
        event_type.select_option(label="Batteriebetrieb", force=True)
        self.assertEqual(event_type.input_value(), "on_battery")
        self.assertEqual(page.locator("#archiveEvents .entry").count(), count)
        self.assertRegex(page.locator("#readings td").first.text_content(), r"^\d{2}\.\d{2}\.\d{4}")
        page.click("#retryArchive")
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertTrue(page.locator("#retryArchive").is_hidden())

    def test_device_labels_and_calendar_follow_language_without_reload(self):
        page = self.page
        meter = page.locator("#devicePicker meter").first
        page.click("#deviceNav")
        self.assertEqual(meter.get_attribute("aria-label"), "Battery charge")
        page.click("#preferences")
        page.select_option("#language", "de-DE")
        page.click("#prefssave")
        page.click("#deviceNav")
        self.assertEqual(meter.get_attribute("aria-label"), "Batterieladung")
        self.assertEqual(page.locator("#codeRow code").text_content(), r".\wnc.exe --reset-password")
        self.assertIn("für --config denselben Pfad", page.locator("#unlockHooks p:has(code)").text_content())
        page.click("#historyNav")
        self.assertIn(" bis ", page.locator("#ruler .frame").get_attribute("aria-valuetext"))
        page.click("#dayOpen")
        self.assertEqual(page.locator(".calWeek span").all_text_contents(), ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"])

    def test_keyboard_can_leave_ruler_and_submit_time_once(self):
        page = self.page
        page.set_viewport_size({"width": 320, "height": 920})
        page.click("#dayBack")
        page.wait_for_selector("#archive:not([aria-busy])")
        page.focus("#dayForward")
        page.keyboard.press("Tab")
        self.assertTrue(page.evaluate('document.activeElement.matches("#ruler .frame")'))
        for key, edge in (("Tab", "start"), ("Tab", "end"), ("Shift+Tab", "start")):
            page.keyboard.press(key)
            self.assertEqual(page.evaluate("document.activeElement.dataset.grip"), edge)
        self.assertTrue(page.evaluate("""document.activeElement.dispatchEvent(new KeyboardEvent(
            "keydown", {altKey:true, key:"ArrowLeft", bubbles:true, cancelable:true}))"""))
        page.click("#dayOpen")
        page.locator("wnc-reel").first.focus()
        page.keyboard.type("09")
        page.keyboard.press("Enter")
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertFalse(page.evaluate('dayPop.matches(":popover-open")'))
        self.assertEqual(page.evaluate("traversal.model.time.clock(traversal.model.start).slice(0,2)"), "09")

    def test_late_navigation_script_uses_the_loaded_archive(self):
        page = self.page
        held = []
        page.route("**/traversal.js", held.append, times=1)
        page.reload(wait_until="commit")
        page.click("#historyNav")
        page.wait_for_function("() => !!traversal.model")
        held.pop().continue_()
        page.wait_for_selector("#dayLabel:not(:empty)")
        page.locator("#ruler .lane.mine").wait_for(state="attached")

    def test_calendar_and_grip_focus_while_returning_to_history(self):
        page = self.page
        errors, held = [], []
        page.on("pageerror", errors.append)
        page.click("#home")
        page.route("**/api/history?minutes=*", held.append, times=1)
        page.click("#historyNav")
        page.locator(".grip").first.focus()
        page.click("#dayOpen")
        page.wait_for_selector("#dayPop:popover-open")
        held.pop().continue_()
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertEqual(errors, [])

    def test_repeated_hour_identifies_both_zones(self):
        page = self.page
        page.evaluate("localStorage.setItem('wnc.timeZone', 'America/New_York')")
        page.reload()
        page.click("#historyNav")
        page.wait_for_selector("#archive:not([aria-busy])")
        page.evaluate("""() => {
            const m = traversal.model;
            m.set(Date.parse("2024-11-03T05:59Z"), 15);
            return m.commit();
        }""")
        self.assertIn("EDT → EST", page.locator(".rulerWrap .span").inner_text())
        page.click("#dayOpen")
        self.assertIn("01:59 EDT – 01:14 EST", page.locator("#draft").inner_text())

    def test_hold_zoom_at_phone_widths_keeps_long_offset_labels_inside(self):
        page = self.page
        page.evaluate("localStorage.setItem('wnc.timeZone', 'Pacific/Chatham')")
        page.reload()
        page.click("#historyNav")
        page.wait_for_selector("#archive:not([aria-busy])")
        page.evaluate("""() => {
            const m = traversal.model;
            m.set(Date.parse("2026-04-04T00:00Z"), 1440);
            return m.commit();
        }""")
        for width in (390, 414, 320):
            page.set_viewport_size({"width": width, "height": 920})
            page.wait_for_function("() => ruler.clientWidth === innerWidth - 52")
            grip = page.locator('.grip[data-grip="start"]').bounding_box()
            page.mouse.move(grip["x"] + grip["width"] - 6, grip["y"] + 50)
            page.mouse.down()
            page.locator(".rulerWrap .span", has_text="Ends").wait_for()
            self.assertEqual(page.evaluate("document.documentElement.scrollWidth"), width)
            page.mouse.up()
            page.wait_for_selector("#archive:not([aria-busy])")

    def test_tap_below_the_timestamp_reaches_the_outage(self):
        page = self.page
        page.set_viewport_size({"width": 390, "height": 920})

        def marker(route):
            end = int(parse_qs(urlparse(route.request.url).query)["end"][0])
            at = end - 12 * 3600000
            route.fulfill(json={"end": end, "start": end-86400000, "older": 1, "history": [
                {"at": at, "power": "on_battery"}, {"at": at+60000, "power": "online"},
            ]})

        page.route("**/api/history?timeline=1440&end=*", marker)
        page.evaluate("""() => {
            const m = traversal.model;
            m.set(Date.parse("2024-11-10T12:04Z"), 1);
            return m.commit();
        }""")
        # Each of the four UPS previews can replace the path as it arrives.
        page.wait_for_function("() => document.querySelector('#ruler .out')?.getAttribute('d').split('M').length === 5")
        box = page.locator("#ruler .out").bounding_box()
        page.mouse.click(box["x"] + box["width"] / 2, box["y"] + 4)
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertEqual(page.evaluate("traversal.model.time.local(traversal.model.start)"), "2024-11-10T12:00")

    def test_successful_preview_retry_clears_its_notice(self):
        page = self.page
        page.route("**/api/history?timeline=*&end=*&source=office*",
                   lambda route: route.fulfill(status=503, body="Unavailable"), times=1)
        page.reload()
        page.click("#historyNav")
        page.locator("#notice", has_text="Some timeline previews").wait_for()
        page.evaluate("traversal.updateBounds(traversal.model.now + 31000)")
        page.wait_for_selector("#notice:empty", state="attached")

    def test_narrow_resize_keeps_the_opposite_timestamp_in_view(self):
        page = self.page
        page.set_viewport_size({"width": 320, "height": 920})
        page.click("#timeline1440")
        page.wait_for_selector("#archive:not([aria-busy])")
        left, right = [grip.bounding_box() for grip in page.locator(".grip").all()]
        page.mouse.move(left["x"] + left["width"] - 4, left["y"] + 40)
        page.mouse.down()
        page.mouse.move(right["x"] + 3, left["y"] + 40)
        page.wait_for_selector("#ruler.seconds")
        self.assertTrue(page.locator(".grip").last.evaluate(
            "el => el.getBoundingClientRect().right <= ruler.getBoundingClientRect().right"))
        page.mouse.up()

    def test_overview_tap_finds_the_outage_on_the_tapped_row(self):
        page = self.page
        page.set_viewport_size({"width": 320, "height": 920})

        def outages(route):
            query = parse_qs(urlparse(route.request.url).query)
            end = int(query["end"][0])
            start = end - 86400000
            at = start + (420 if query["source"][0].startswith("office") else 465) * 60000
            route.fulfill(json={"end": end, "start": start, "older": 1, "history": [
                {"at": start, "power": "online"}, {"at": at, "power": "on_battery"},
                {"at": at+300000, "power": "online"}, {"at": end-1, "power": "online"},
            ]})

        page.route("**/api/history?timeline=1440&end=*", outages)
        page.evaluate("""() => {
            const m = traversal.model;
            m.set(Date.parse("2024-11-10T12:00Z"), 15);
            return m.commit();
        }""")
        page.wait_for_function("() => document.querySelector('.overLanes .out')?.getAttribute('d').split('M').length >= 13")
        box = page.locator(".overLanes").bounding_box()
        # The 07:00 marker on day two is three pixels wide. The next row has a 07:45 outage.
        page.touchscreen.tap(box["x"] + box["width"] * 31 / 72 + 1.5, box["y"] + 2)
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertEqual(page.evaluate("traversal.model.time.local(traversal.model.start)"), "2024-11-10T06:55")

        # The marker also sits inside the selection's six-pixel drag margin.
        page.evaluate("""() => {
            const m = traversal.model;
            m.set(Date.parse("2024-11-10T08:24Z"), 1);
            return m.commit();
        }""")
        page.mouse.click(box["x"] + box["width"] * 31 / 72 + 1.5, box["y"] + 2)
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertTrue(page.evaluate("""traversal.model.start >= Date.parse("2024-11-10T07:00Z") &&
            traversal.model.end <= Date.parse("2024-11-10T07:05Z")"""))

        # A touch in the first row of a different day must seek that outage,
        # even when the browser targets the day heading for the synthetic click.
        page.evaluate('traversal.model.jump("2024-11-10T12:00")')
        page.touchscreen.tap(box["x"] + box["width"] * 7 / 72 + 1.5, box["y"] + 2)
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertTrue(page.evaluate("""traversal.model.start >= Date.parse("2024-11-09T07:00Z") &&
            traversal.model.end <= Date.parse("2024-11-09T07:05Z")"""))

    def test_calendar_keyboard_focus_stays_visible_in_landscape(self):
        page = self.page
        page.set_viewport_size({"width": 640, "height": 320})
        page.evaluate('traversal.model.jump("2025-01-15T09:00")')
        page.click("#dayOpen")
        for key in ("Tab", "Shift+Tab", "ArrowUp", "ArrowUp", "ArrowDown", "ArrowDown", "ArrowDown", "ArrowDown"):
            page.keyboard.press(key)
            self.assertTrue(page.evaluate("""() => {
                const r = document.activeElement.getBoundingClientRect();
                return r.top >= dayPop.getBoundingClientRect().top &&
                    r.bottom <= dayPop.querySelector(".popFoot").getBoundingClientRect().top;
            }"""), key)

    def test_cross_year_selection_fits_both_dates_on_mobile(self):
        page = self.page
        page.set_viewport_size({"width": 320, "height": 920})
        page.evaluate('traversal.model.jump("2024-12-31T23:30")')
        self.assertEqual(" ".join(page.locator("#dayLabel").text_content().split()), "Dec 31, 2024 – Jan 1, 2025")
        self.assertTrue(page.evaluate("dayOpen.scrollWidth <= dayOpen.clientWidth"))

    def test_resize_fetches_activity_beyond_the_three_day_strip(self):
        page = self.page

        def online(route):
            end = int(parse_qs(urlparse(route.request.url).query)["end"][0])
            start = end - 86400000
            route.fulfill(json={"end": end, "start": start, "older": 1, "history": [
                {"at": start, "power": "online"}, {"at": end, "power": "online"},
            ]})

        page.route("**/api/history?timeline=1440&end=*", online)
        page.evaluate("""() => {
            const m = traversal.model;
            m.set(Date.parse("2024-11-10T12:00Z"), 1440);
            return m.commit();
        }""")
        page.wait_for_load_state("networkidle")
        with page.expect_request("**/api/history?timeline=1440&end=*&source=office*"):
            page.set_viewport_size({"width": 320, "height": 920})
        page.wait_for_function("() => document.querySelector('#ruler .lane.mine')?.getBBox().x === 0")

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

    def test_range_supersedes_wheel_but_keeps_a_newer_drag(self):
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
        with page.expect_response("**/api/history?*minutes=360"):
            held[0].continue_()
        page.wait_for_load_state("networkidle")
        self.assertEqual(page.evaluate("traversal.model.range"), 360)
        page.mouse.move(x - 12, y)
        page.mouse.up()
        page.wait_for_selector("#archive:not([aria-busy])")
        self.assertGreater(page.evaluate("traversal.model.range"), 360)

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
        page.wait_for_selector("#retryArchive")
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
