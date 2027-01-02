"""Exercise theme editing against the real dashboard and its content security policy."""

from contextlib import ExitStack
import re
import unittest

from playwright.sync_api import sync_playwright
from simulate import simulation


class ThemeTest(unittest.TestCase):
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
        self.page = page = self.browser.new_page(reduced_motion="reduce", has_touch=True)
        self.addCleanup(page.close)
        page.set_default_timeout(5000)
        self.errors = []
        page.on("pageerror", self.errors.append)
        page.on("console", lambda msg: self.errors.append(msg.text) if msg.type == "error" else None)
        page.goto(self.url)
        page.click("#preferences")
        page.wait_for_selector("#prefs")

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def new_theme(self):
        self.page.click(".theme-trigger")
        self.page.click("[data-new]")

    def test_save_edit_switch_and_reload(self):
        page = self.page
        page.select_option("#prefZone", "UTC")
        self.new_theme()
        page.fill("[data-name]", 'Office <& "work">')
        page.click("[data-start]")
        page.click('[data-source][title="Midnight"]')
        page.click('[data-role="line"]')
        page.fill("[data-hex]", "4ff")
        page.click("[data-save]")
        self.assertTrue(page.is_enabled("#prefssave"))
        self.assertEqual(page.input_value("#prefZone"), "UTC")
        self.assertIsNone(page.evaluate("localStorage.getItem('wnc.timeZone')"))
        page.click("#prefscancel")
        page.reload()
        page.click("#preferences")
        page.wait_for_selector("#prefs")
        self.assertEqual(page.inner_text(".theme-trigger"), 'Office <& "work">')
        self.assertEqual(page.evaluate("getComputedStyle(document.body).getPropertyValue('--line')"), "#44ffff")
        self.assertTrue(page.is_disabled("#prefssave"))
        page.click(".theme-trigger")
        self.assertEqual(page.locator(".theme-option").count(), 5)
        self.assertEqual(page.locator(".theme-option[aria-pressed=true] circle").count(), 6)
        page.click("[data-edit]")
        page.fill("[data-name]", "  PRISM ")
        page.click("[data-save]")
        self.assertIn("already in use", page.inner_text("#themeError"))
        page.fill("[data-name]", "Work")
        page.fill("[data-hex]", "#xy")
        page.click("[data-save]")
        self.assertTrue(page.is_visible("#themeEditor"))
        page.fill("[data-hex]", "abcdff")
        page.click("[data-save]")
        page.click(".theme-trigger")
        page.click('[data-theme-id="prism"]')
        self.assertEqual(page.get_attribute("body", "data-palette"), "prism")
        page.click(".theme-trigger")
        page.get_by_role("button", name="Apply Work").click()
        self.assertEqual(page.evaluate("getComputedStyle(document.body).getPropertyValue('--accent')"), "#abcdff")
        self.assertEqual(page.evaluate("JSON.parse(localStorage['wnc.themes']).saved.length"), 1)

    def test_partial_hex_cannot_commit_the_three_digit_prefix(self):
        page = self.page
        self.new_theme()
        field = page.locator("[data-hex]")
        field.fill("")
        field.press_sequentially("#12345")
        self.assertEqual(page.locator("[data-hsl]:disabled").count(), 3)
        page.click('[data-role="load"]')
        self.assertEqual(field.input_value(), "#12345")
        self.assertEqual(page.get_attribute("[data-role][aria-pressed=true]", "data-role"), "accent")
        page.click("[data-save]")
        self.assertIsNone(page.evaluate("localStorage.getItem('wnc.themes')"))
        field.fill("abc")
        self.assertEqual(page.locator("[data-hsl]:enabled").count(), 3)
        page.click('[data-role="load"]')
        page.click("[data-save]")
        self.assertEqual(page.evaluate("JSON.parse(localStorage['wnc.themes']).saved[0].accent"), "#aabbcc")

    def test_status_contrast_on_gray_cards(self):
        page = self.page
        self.new_theme()
        page.click("[data-start]")
        page.click('[data-source][title="Prism"]')
        page.click('[data-role="card"]')
        page.fill("[data-hex]", "#808080")
        page.click("[data-save]")
        self.assertTrue(page.is_visible("#themeError"))
        page.click(".theme-fix")
        preview = page.locator(".ov-state").evaluate("e => getComputedStyle(e).color")
        page.click("[data-save]")
        page.click("#home")
        page.wait_for_selector("#monitorList .powerState")
        colors = page.locator("#indicator, #monitorList .powerState").evaluate_all(
            "nodes => nodes.map(e => getComputedStyle(e).color)")
        self.assertEqual(preview, colors[0])
        self.assertGreater(len(set(colors)), 1)

        for color in colors:
            self.assert_readable(color, "rgb(128, 128, 128)")

    def test_dark_repair_and_history_surfaces(self):
        page = self.page
        self.new_theme()
        page.click("[data-start]")
        page.click('[data-source][title="Midnight"]')
        page.click('[data-role="card"]')
        page.fill("[data-hex]", "#808080")
        page.click(".theme-fix")
        page.click("[data-save]")
        self.assertEqual(page.get_attribute("body", "data-palette"), "dark")
        self.assertEqual(page.evaluate("getComputedStyle(document.documentElement).colorScheme"), "dark")
        page.click("#rules")
        field = page.locator(".numfield:has(:disabled)").first
        self.assert_readable(*field.evaluate("e => [getComputedStyle(e).color, getComputedStyle(e).backgroundColor]"))
        page.keyboard.press("Escape")
        page.click("#historyNav")
        page.wait_for_selector("#ruler text")
        self.assert_readable(*page.evaluate("""[
            getComputedStyle(document.querySelector('#ruler text')).fill,
            getComputedStyle(document.querySelector('#ruler .future')).fill]"""))
        frame = page.locator("#ruler .frame")
        self.assertEqual(frame.evaluate("e => getComputedStyle(e).backgroundClip"), "content-box")
        day = page.locator(".overDays div:not(.on)").first
        day.hover()
        self.assert_readable(*day.evaluate("e => [getComputedStyle(e).color, getComputedStyle(e).backgroundColor]"))
        scale = page.locator(".overScale span").first
        self.assert_readable(*scale.evaluate("e => [getComputedStyle(e).color, getComputedStyle(e).backgroundColor]"))
        page.click("#dayOpen")
        self.assertTrue(page.locator("wnc-reel span").evaluate_all(
            "items => items.length > 0 && items.every(e => getComputedStyle(e).opacity === '1')"))

    def test_saved_palette_with_unreadable_text(self):
        page = self.page
        self.new_theme()
        page.click("[data-save]")
        page.evaluate("""() => {
            const data = JSON.parse(localStorage['wnc.themes']);
            data.saved[0].ink = data.saved[0].bg;
            localStorage['wnc.themes'] = JSON.stringify(data);
        }""")
        page.reload()
        page.wait_for_selector("#home")
        self.assert_readable(*page.locator("#monitorList .monitorRole").first.evaluate(
            "e => [getComputedStyle(e).color, getComputedStyle(e).backgroundColor]"))

    def assert_readable(self, foreground, background):
        def luminance(css):
            def linear(value):
                c = value / 255
                return c / 12.92 if c <= .04045 else ((c + .055) / 1.055) ** 2.4

            rgb = map(int, re.findall(r"\d+", css))
            return sum(weight * linear(value) for weight, value in zip((.2126, .7152, .0722), rgb))

        dark, light = sorted([luminance(foreground), luminance(background)])
        self.assertGreaterEqual((light + .05) / (dark + .05), 4.5, (foreground, background))

    def test_background_contrast_and_event_colors(self):
        page = self.page
        self.new_theme()
        page.click("[data-start]")
        page.click('[data-source][title="Prism"]')
        for role, color in (("bg", "#777777"), ("ink", "#000")):
            page.click(f'[data-role="{role}"]')
            page.fill("[data-hex]", color)
        page.click("[data-save]")
        page.click("#home")
        self.assertEqual(page.evaluate("getComputedStyle(document.body).backgroundImage"), "none")
        pill = page.locator("#monitorList .monitorRole").first
        self.assert_readable(*pill.evaluate("e => [getComputedStyle(e).color, getComputedStyle(e).backgroundColor]"))
        alert = page.locator("#overview .entry .square.alert").first
        restored = page.locator("#overview .entry .square:not(.alert)").first
        self.assertNotEqual(alert.evaluate("e => getComputedStyle(e).color"),
                            restored.evaluate("e => getComputedStyle(e).color"))
        page.click("#deviceNav")
        page.click("#showConfig")
        value = page.locator("#preview strong").first
        self.assert_readable(*value.evaluate(
            "e => [getComputedStyle(e).color, getComputedStyle(e.closest('pre')).backgroundColor]"))

    def test_chart_lines_and_labels(self):
        page = self.page
        self.new_theme()
        page.click("[data-start]")
        page.click('[data-source][title="Prism"]')
        page.click('[data-role="line"]')
        page.fill("[data-hex]", "#ffffff")
        page.click("[data-save]")
        self.assertTrue(page.is_visible("#themeError"))
        # The line can use 3:1, but the small percentage beside it needs 4.5:1.
        page.fill("[data-hex]", "#949494")
        page.click("[data-save]")
        page.click("#home")
        label = page.locator("#plot text.battery")
        self.assert_readable(label.evaluate("e => getComputedStyle(e).fill"), "rgb(255, 255, 255)")
        self.assertEqual(page.evaluate("document.body.style.getPropertyValue('--line')"), "#949494")
        for key in ("line", "load"):
            trace = page.locator(f'#plot path[stroke="var(--{key})"]').first
            self.assertTrue(trace.evaluate("""e => {
                const edge = e.previousElementSibling;
                return edge.getAttribute("d") === e.getAttribute("d") &&
                    getComputedStyle(edge).stroke === "rgb(255, 255, 255)" &&
                    parseFloat(getComputedStyle(edge).strokeWidth) > parseFloat(getComputedStyle(e).strokeWidth);
            }"""))

    def test_equal_readings_keep_the_battery_visible_between_dashes(self):
        page = self.page
        page.click("#home")
        # At equal readings the wider edge beneath Load must not fill the dash gaps.
        gap = page.evaluate("""() => {
            const data = [0, 1].map(at => ({at, battery: 50, load: 50}));
            const svg = document.createElement("div");
            svg.innerHTML = chart(data, [], 0, 1, 904, String, "equalReadings");
            document.body.append(svg);
            const load = svg.querySelector('path[stroke="var(--load)"]');
            const battery = svg.querySelector('path[stroke="var(--line)"]');
            const gaps = [load, load.previousElementSibling].map(path => {
                const style = getComputedStyle(path);
                const space = parseFloat(style.strokeDasharray.split(",")[1]);
                return space - (style.strokeLinecap === "butt" ? 0 : parseFloat(style.strokeWidth));
            });
            svg.remove();
            return load.getAttribute("d") === battery.getAttribute("d") && Math.min(...gaps);
        }""")
        self.assertGreater(gap, 0)

    def test_preview_and_contrast_on_phone(self):
        page = self.page
        page.set_viewport_size({"width": 320, "height": 760})
        self.new_theme()
        for role in ("load", "line"):
            # Tap the line itself rather than the bounding box of its path.
            point = page.locator(f".tap[data-r={role}]").evaluate("""path => {
                const p = path.getPointAtLength(path.getTotalLength() * .45).matrixTransform(path.getScreenCTM());
                return [p.x, p.y];
            }""")
            page.touchscreen.tap(*point)
            self.assertEqual(page.get_attribute("[data-role][aria-pressed=true]", "data-role"), role)
        page.fill("[data-hex]", "#292f50")
        self.assertIn("Low contrast", page.inner_text("[data-verdict]"))
        page.tap(".theme-fix")
        self.assertIn("Good contrast", page.inner_text("[data-verdict]"))
        color = page.input_value("[data-hex]")
        page.press('[data-hsl="2"]', "ArrowRight")
        self.assertNotEqual(page.input_value("[data-hex]"), color)
        self.assertTrue(page.evaluate("themeEditor.scrollWidth <= themeEditor.clientWidth"))
        page.click("[data-start]")
        page.keyboard.press("Escape")
        self.assertTrue(page.is_hidden("#theme-bases"))
        page.keyboard.press("Escape")
        page.wait_for_selector("#themePicker")
        self.assertEqual(page.get_attribute("body", "data-palette"), "prism")
        self.assertIsNone(page.evaluate("localStorage.getItem('wnc.themes')"))

    def test_large_collection_keyboard_search_and_cancel(self):
        page = self.page
        for i in range(12):
            self.new_theme()
            page.fill("[data-name]", f"Palette {i}")
            page.click("[data-save]")
        page.click(".theme-trigger")
        self.assertEqual(page.locator("[data-theme-id]").count(), 16)
        search = page.get_by_role("searchbox")
        search.fill("missing")
        self.assertTrue(page.is_visible(".theme-empty"))
        search.fill("Palette 6")
        page.click("[data-edit]")
        page.click("[data-cancel]")
        page.wait_for_selector("[data-edit]:focus")
        self.assertEqual(search.input_value(), "Palette 6")
        search.press("Enter")
        self.assertEqual(page.inner_text(".theme-trigger"), "Palette 6")
        self.assertTrue(page.is_disabled("#prefssave"))


if __name__ == "__main__":
    unittest.main()
