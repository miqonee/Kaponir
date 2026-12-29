"""Chromium regression for the overview using shipped assets and a local Playwright fixture.

Run: python scripts/validate_overview_performance.py /path/to/chromium
No server, provider, account or external network is used.
"""
import argparse
from datetime import datetime, timezone
from pathlib import Path
import re
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

ASSETS = Path(__file__).resolve().parent.parent / "crates/kaponir-proxy/assets"
NOW = datetime(2027, 1, 2, 1, tzinfo=timezone.utc)
DEC_31 = int(datetime(2026, 12, 31, 23, tzinfo=timezone.utc).timestamp() / 3600)
JAN_1 = DEC_31 + 1
CURRENT_HOUR = int(NOW.timestamp() / 3600)
HOUR_MS = 3_600_000
USAGE = {"categories": [0] * 6, "cached_replacements": 199}


def event(id_, hour, timings=None, outcome="ok"):
    return {"id": id_, "time_ms": hour * HOUR_MS, "latency_ms": 700,
            "provider": "fixture", "model": "demo", "outcome": outcome,
            "timings": timings, "duration_ms": 700, "usage": USAGE, "status": 200}


def sample_traffic():
    """Synthetic 24-hour history with a gap and a known mix of failures."""
    hours, events = [], []
    volumes = [4, 3, 1, 0, 0, 2, 4, 7, 10, 11, 8, 13, 12, 9, 14, 11, 6, 8, 10, 13, 14, 8, 7, 5]
    for i, volume in enumerate(volumes):
        if not volume:
            continue
        hour = CURRENT_HOUR - 23 + i
        errors = {8: 1, 12: 2, 17: 1, 20: 2}.get(i, 0)
        categories = [0] * 6
        for j in range(volume):
            idx = len(events) + 1
            duration = 2400 + (i * 730 % 3100) + j * 480 + (3500 if j == 8 else 0)
            row = event(idx, hour, {"mask_us": duration, "classifier_us": 600},
                        "error" if j < errors else "ok")
            row.update(session_id=f"demo-{i:02d}", time_ms=hour * HOUR_MS + (j + 1) * 120_000,
                       status=502 if j < errors else 200, model="demo-chat")
            counts = [1, int(idx % 2 == 0), int(idx % 3 == 0), int(idx % 5 == 0),
                      int(idx % 7 == 0), int(idx % 11 == 0)]
            categories = [a + b for a, b in zip(categories, counts)]
            row["usage"] = {"categories": counts, "replacements": sum(counts)}
            events.append(row)
        hits = volume * (5 + i % 4)
        usage = {"categories": categories, "replacements": sum(categories),
                 "cached_replacements": volume * 2, "prompt_tokens": volume * 785,
                 "completion_tokens": (volume - errors) * 172,
                 "total_tokens": volume * 785 + (volume - errors) * 172,
                 "mask_cache": {"measured_requests": volume, "hits": hits,
                                "misses": volume * 10 - hits, "bypassed": 0}}
        hours.append({"hour": hour, "usage": usage, "requests": volume, "errors": errors})
    return {"hours": hours, "events": events[::-1], "active": [], "in_flight": 0}


def serve_assets(route, with_cache, traffic):
    path = urlsplit(route.request.url).path
    if path == "/api/v1/ui/info":
        return route.fulfill(json={"editable": True, "owner": "fixture", "prefix": "ANON",
                                   "stats": {"journal_open": 3}, "provider_configured": True})
    if path == "/api/v1/ui/metrics":
        if traffic is not None:
            return route.fulfill(json={"traffic": traffic})
        timings = {"mask_us": 17_000, "classifier_us": 3_000, "restore_us": 100_000, "upstream_us": 700_000}
        def hour(timestamp, requests, counters=None):
            usage = {**USAGE}
            if with_cache and counters is not None:
                usage["mask_cache"] = dict(zip(("hits", "misses", "bypassed", "measured_requests"), counters))
            return {"hour": timestamp, "requests": requests, "usage": usage}

        return route.fulfill(json={"traffic": {"in_flight": 1,
            "hours": [hour(DEC_31 - 48, 2, (0, 0, 4, 1)),
                      hour(DEC_31, 5, (1, 2, 1, 1)), hour(JAN_1, 3),
                      hour(CURRENT_HOUR, 1, (0, 2, 6, 1))],
            "events": [event(5, JAN_1, {"mask_us": 1}), event(4, DEC_31),
                       event(3, DEC_31, {"mask_us": 0, "classifier_us": 0}),
                       event(2, DEC_31, {"mask_us": 70_000, "classifier_us": 3_000}), event(1, DEC_31, timings)],
            "active": [event(6, JAN_1, {"mask_us": 800_000}, "in_progress")]}})
    if path == "/api/v1/ui/jobs":
        return route.fulfill(json={"jobs": [], "active": 0})
    if path.startswith("/api/"):
        return route.fulfill(json={})
    fallback = path.removeprefix("/ui/") or "index.html"
    file = (ASSETS / fallback).resolve()
    if file.is_file() and ASSETS in file.parents:
        return route.fulfill(path=file)
    return route.fulfill(status=404, body="Unknown fixture route")


def dashboard(browser, lang, width, with_cache=True, *, traffic=None, theme="light", touch=False):
    page = browser.new_page(locale=lang, timezone_id="UTC", reduced_motion="reduce", color_scheme=theme,
                            viewport={"width": width, "height": 900}, has_touch=touch)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.route("**/*", lambda route: serve_assets(route, with_cache, traffic))
    page.clock.set_fixed_time(NOW.replace(minute=45))
    page.goto("https://overview-fixture.test/ui/#overview")
    expect(page.locator("#performance-cards article")).to_have_count(3)
    assert not errors, errors
    return page


def check_week(browser):
    page = dashboard(browser, "en-US", 320)
    try:
        # Screens expose their actions, while mutable selections, request
        # generations and the setup draft remain local to each screen.
        assert page.evaluate("""() => {
            const screens = [Discovery, RuleCatalog, RuleAudit, SetupWizard];
            return screens.every(Object.isFrozen) && typeof window.openInspector === 'function'
                && typeof Discovery.showDiscoverView === 'function'
                && typeof RuleCatalog.openRuleEditor === 'function'
                && typeof RuleAudit.loadAudit === 'function'
                && typeof SetupWizard.openWizard === 'function'
                && [typeof D, typeof catalogSets, typeof auditSelection, typeof wizard,
                    typeof inspectorGeneration].every(type => type === 'undefined');
        }""")
        period = page.locator("#period")
        period.select_option("1")
        expect(page.locator("#traffic-view")).to_be_hidden()
        expect(page.locator(".chart-columns > svg")).to_have_count(0)
        expect(page.locator(".performance-percentiles strong")).to_have_text(["—", "—"])
        expect(page.get_by_text("No timing samples in this period", exact=True)).to_be_visible()
        expect(page.locator(".performance-card").nth(1).locator("strong")).to_have_text("0")
        cache = page.locator(".performance-card").last
        expect(cache.locator("strong")).to_have_text("0%")
        expect(cache.get_by_text("Bypassed: 6", exact=True)).to_be_visible()
        expect(cache.locator(".chart-track > span")).to_have_css("width", "0px")
        period.select_option("168")
        expect(page.locator(".performance-percentiles strong")).to_have_text(["20 ms", "73 ms"])
        expect(page.locator(".timing-sample")).to_contain_text("of 11 completed")
        expect(page.locator(".performance-card").nth(1).locator("strong")).to_have_text("3")
        expect(cache.locator("strong")).to_have_text("20%")
        expect(cache.get_by_text("Measured requests: 3 of 11", exact=True)).to_be_visible()
        expect(cache.get_by_text("Bypassed: 11", exact=True)).to_be_visible()
        expect(cache.get_by_text("Hits: 1 · misses: 4", exact=True)).to_be_visible()
        expect(cache.locator(".chart-track")).to_have_attribute("aria-hidden", "true")
        assert cache.locator(".chart-track span").evaluate("el => el.style.getPropertyValue('--share')") == "20%"
        expect(page.locator(".performance-panel svg")).to_have_count(0)
        expect(page.locator(".timing-comparison .chart-track")).to_have_count(2)
        # Mouse-free opening. Visibility is distinct from a node in closed details.
        summary = page.locator("#traffic-table-label")
        summary.focus()
        expect(summary).to_be_focused()
        page.keyboard.press("Enter")
        expect(page.locator(".chart-data[open]")).to_have_count(1)
        region = page.get_by_role("region", name="Data table")
        expect(region).to_be_visible()
        row = region.get_by_role("row").filter(has_text=re.compile(r"Dec 31, 2026.+Jan 1, 2027"))
        expect(row.get_by_role("cell").nth(0)).to_have_text("5")
        expect(row.get_by_role("cell").nth(1)).to_have_text("0")
        expect(row.get_by_role("cell").nth(2)).to_have_text("2")
        expect(row.get_by_role("cell").nth(3)).to_have_text("20 ms")
        expect(row.get_by_role("cell").nth(4)).to_have_text("73 ms")
        expect(region.get_by_role("cell", name="0.001 ms", exact=True)).to_have_count(2)
        cache_status = lambda day: region.locator("tr").filter(has=page.locator("#traffic-table-day-" + day)).locator(".traffic-cache-cell")
        expect(cache_status("2026-12-31").locator(".cache-rate")).to_have_text("33.3%")
        expect(cache_status("2026-12-31").get_by_text("Bypassed: 1")).to_have_count(1)
        expect(cache_status("2027-1-2").locator(".cache-rate")).to_have_text("0%")
        expect(cache_status("2027-1-1").locator(".cache-rate")).to_have_text("—")
        expect(cache_status("2027-1-1").get_by_text("No data")).to_have_count(1)
        expect(cache_status("2026-12-29").locator(".cache-rate")).to_have_text("—")
        expect(cache_status("2026-12-29").get_by_text("Measured: 1")).to_have_count(1)
        expect(cache_status("2026-12-29").get_by_text("Bypassed: 4")).to_have_count(1)
        rightmost = row.locator(".cache-rate")
        for viewport, container in [(320, None), (346, None), (353, None), (360, None),
                                    (390, None), (1440, 280), (1440, None)]:
            page.set_viewport_size({"width": viewport, "height": 900})
            region.evaluate('(el, width) => el.style.inlineSize = width === null ? "" : width + "px"', container)
            rightmost.scroll_into_view_if_needed()
            geometry = rightmost.evaluate("""cell => {
                const region = cell.closest('#traffic-table');
                region.scrollLeft = region.scrollWidth;
                const r = document.createRange();
                r.selectNodeContents(cell);
                const text = r.getBoundingClientRect();
                const y = (text.top + text.bottom) / 2;
                const hit = x => document.elementFromPoint(x, y);
                const left = hit(text.left + 1), right = hit(text.right - 1);
                return { readable: cell.contains(left) && cell.contains(right),
                  row_header_position: getComputedStyle(cell.closest('tr').firstElementChild).position,
                  text: text.toJSON(), region: region.getBoundingClientRect().toJSON(),
                  left: left?.outerHTML.slice(0, 160), right: right?.outerHTML.slice(0, 160),
                  scroll: [region.scrollTop, region.scrollLeft] };
            }""")
            assert geometry["readable"] and geometry["row_header_position"] != "sticky", (viewport, container, geometry)
            assert region.evaluate("""el => {
                 el.scrollTop = 0;
                 const header = el.querySelector('thead th');
                 const before = header.getBoundingClientRect().top;
                 el.scrollTop = 40;
                 return el.scrollTop > 0 && Math.abs(header.getBoundingClientRect().top - before) < 1;
            }"""), (viewport, container)
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        page.set_viewport_size({"width": 353, "height": 900})
        region.evaluate("(el) => el.scrollLeft = 0")
        summary.focus()
        page.keyboard.press("Tab")
        expect(region).to_be_focused()
        page.keyboard.press("ArrowRight")
        page.wait_for_function("document.getElementById('traffic-table').scrollLeft > 0")
        date = row.get_by_role("button")
        date.focus()
        expect(date).to_be_focused()
        page.keyboard.press("Enter")
        expect(region).not_to_be_visible()
        expect(page.locator("#traffic-bar-day-2026-12-31")).to_have_attribute("aria-pressed", "true")
    finally:
        page.close()


def check_theme(browser):
    def serve(route):
        path = urlsplit(route.request.url).path
        if path == "/scripts/test_theme.html":
            return route.fulfill(path=Path(__file__).with_name("test_theme.html"))
        if path.startswith("/crates/kaponir-proxy/assets/"):
            return route.fulfill(path=ASSETS / Path(path).name)
        return route.abort()

    page = browser.new_page()
    page.route("**/*", serve)
    page.goto("https://theme-fixture.test/scripts/test_theme.html")
    page.wait_for_function("document.querySelector('#status').className")
    assert page.title().startswith("PASS"), page.locator("#results").inner_text()
    page.close()


def check_curves(page):
    # Flat sections, sudden drops and coincident percentiles stress the
    # interpolation more than the sample dashboard. Use a 100-unit axis so
    # each SVG y coordinate corresponds directly to 100 minus the sample.
    series = {"p50": [0, 4, 4, 4, 60, 92, 0, 40, 98, 100, 0],
              "p95": [0, 4, 5, 58, 62, 92, 0, 40, 99, 100, 100]}
    paths = page.evaluate("""series => {
        const intervals = series.p50.map((_, i) => ({start: i, end: i + 1}));
        const trend = Charts.trend(intervals, series, {top: 100, steps: 4}, String, 'test');
        return Object.fromEntries([...trend.querySelectorAll('path')].map(path =>
            [path.dataset.series, path.getAttribute('d')]));
    }""", series)
    controls = {}
    for key, values in series.items():
        start, *segments = paths[key].split("C")
        assert start == "M0,100" and len(segments) == len(values) - 1
        controls[key] = []
        previous = None
        for i, segment in enumerate(segments):
            x1, y1, x2, y2, x, y = map(float, re.split(r"[ ,]", segment))
            lo, hi = sorted(values[i:i+2])
            assert i * 40 < x1 < x2 < x == (i + 1) * 40
            assert abs(y - (100 - values[i + 1])) < 1e-8
            assert all(lo - 1e-8 <= 100 - c <= hi + 1e-8 for c in (y1, y2))
            if previous is not None:
                # The adjoining Bézier segments share a tangent.
                assert abs((previous + y1) / 2 - (100 - values[i])) < 1e-8
            controls[key].extend((y1, y2))
            previous = y2
    assert all(a >= b - 1e-8 for a, b in zip(controls["p50"], controls["p95"]))


def check_traffic(browser, lang, theme, screenshots):
    data = sample_traffic()
    page = dashboard(browser, lang, 1440, traffic=data, theme=theme)
    try:
        expect(page.locator("html")).to_have_attribute("data-theme", theme)
        expect(page.locator(".metric-value").first).to_have_text(str(len(data["events"])))
        expect(page.locator("#overview-error-filter .metric-value")).to_have_text("6")
        expect(page.locator(".chart-bar")).to_have_count(24)
        expect(page.locator(".chart-errors")).to_have_count(4)
        expect(page.locator(".category-share")).to_have_count(6)
        portions = page.locator(".category-row .chart-track").evaluate_all(
            "els => els.map(el => el.firstChild.getBoundingClientRect().width / el.getBoundingClientRect().width)")
        assert abs(sum(portions) - 1) < .001, portions
        for series in ["p50", "p95", "cache"]:
            path = page.locator(f".trend-plot path[data-series={series}]")
            assert path.get_attribute("d").count("M") == 2  # no line across the two missing hours
            assert path.get_attribute("d").count("C") == 20
            assert path.evaluate("el => getComputedStyle(el).stroke !== 'none'")
        lines = page.locator('#traffic-view [data-view="line"]')
        columns = page.locator('#traffic-view [data-view="bars"]')
        activity = page.locator(".chart-columns path[data-series=activity]")
        expect(lines).to_have_attribute("aria-pressed", "true")
        assert activity.get_attribute("d").count("C") == 23
        expect(page.locator(".chart-columns path[data-series=errors]")).to_be_visible()
        if screenshots:
            suffix = "-en" if lang.startswith("en") else ""
            page.screenshot(path=screenshots / f"console-dashboard-{theme}{suffix}.png",
                            full_page=True, animations="disabled")
        for width in [1440, 1024, 768, 390, 320]:
            page.set_viewport_size({"width": width, "height": 900})
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth"), (lang, width)
            assert page.locator(".chart-bar").last.evaluate("""el =>
                el.getBoundingClientRect().right <= el.closest('.chart-timeline').getBoundingClientRect().right + 1""")
            assert page.locator(".chart-bars").bounding_box()["height"] >= 150
            assert activity.evaluate("""path => {
                const svg = path.ownerSVGElement.getBoundingClientRect();
                const cells = document.querySelectorAll('.chart-bar');
                return [...cells].every((cell, i) => {
                    const rect = cell.getBoundingClientRect();
                    return Math.abs(rect.left + rect.width / 2 - svg.left - svg.width * i / (cells.length - 1)) < 1;
                });
            }""")
            columns.click()
            expect(columns).to_have_attribute("aria-pressed", "true")
            expect(activity).to_have_count(0)
            assert page.locator(".chart-errors").first.evaluate("""el =>
                Math.abs(el.getBoundingClientRect().height / el.parentElement.getBoundingClientRect().height - 0.1) < 0.001""")
            lines.click()
            expect(activity).to_be_visible()
        bars = page.locator(".chart-bar")
        expect(page.locator('.chart-bar[tabindex="0"]')).to_have_count(1)
        page.locator("#traffic-scroll button").first.click()
        expect(page.locator("#traffic-scroll button").last).to_be_enabled()
        slider = page.locator("#trend-p50")
        slider.focus()
        page.keyboard.press("ArrowLeft")
        expect(slider).to_have_value("22")
        expect(page.locator(".masking-times .trend-readout")).to_contain_text("p95")
        previous = slider.element_handle()
        # A poll with identical traffic preserves the actual focused element.
        page.evaluate("loadDashboard()")
        assert previous.evaluate("el => el === document.activeElement")
        # A changed response still exercises focus restoration after a rebuild.
        data["in_flight"] += 1
        page.locator("#overview-refresh").evaluate("el => el.click()")
        page.wait_for_function("el => !el.isConnected", arg=previous)
        expect(slider).to_be_focused()
        expect(slider).to_have_value("22")
        assert page.locator(".chart-timeline").evaluate("el => el.scrollLeft < 0")
        bars.first.focus()
        page.keyboard.press("End")
        expect(bars.last).to_be_focused()
        page.keyboard.press("ArrowLeft")
        expect(bars.nth(22)).to_be_focused()
        expect(bars.nth(22)).to_have_attribute("tabindex", "0")
        expect(page.locator(".chart-readout strong")).to_be_visible()
        page.keyboard.press("Enter")
        expect(page.locator("#recent-events-title")).to_be_focused()
        expect(bars.nth(22)).to_have_attribute("aria-pressed", "true")
        expect(page.locator("#recent-events .session-row .traffic-count")).to_have_text("7")
        expect(page.locator("#recent-events [id^=recent-request-]")).to_have_count(7)
        columns.click()
        expect(bars.nth(22)).to_have_attribute("aria-pressed", "true")
        expect(page.locator("#recent-events [id^=recent-request-]")).to_have_count(7)
        lines.click()
        expect(bars.nth(22)).to_have_attribute("aria-pressed", "true")
        page.locator("#overview-filter-reset").click()
        page.locator("#overview-error-filter").click()
        expect(page.locator("#recent-events .session-row")).to_have_count(4)
    finally:
        page.close()


def check_session_models(browser):
    traffic = sample_traffic()
    long_name = "provider/" + "long-model-" * 12
    # Newest first. Repeated names affect rank, but only distinct names count as more.
    names = ["recent", long_name, "other", long_name, "recent", long_name] + [f"model-{i}" for i in range(15)]
    events = []
    for session, models in [("many", names), ("pair", ["first", "second"]), ("single", ["", ""])]:
        for name in models:
            row = event(100 - len(events), CURRENT_HOUR)
            row.update(session_id=session, model=name)
            events.append(row)
    traffic["events"] = events
    page = dashboard(browser, "ru-RU", 1440, traffic=traffic, touch=True)
    try:
        rows = page.locator("#recent-events .session-row")
        expect(rows.nth(1).locator(".session-model-name")).to_have_text(["first", "second"])
        expect(rows.nth(2).locator(".traffic-model")).to_have_text("fixture")
        expect(rows.nth(2).locator("[data-session-models]")).to_have_count(0)
        main = rows.first.locator(".session-model-name")
        expect(main).to_have_text(long_name)
        assert main.evaluate("el => el.scrollWidth > el.clientWidth")
        height = rows.first.bounding_box()["height"]
        assert height <= rows.nth(1).bounding_box()["height"] + 4
        toggle = rows.first.locator("[data-session-models]:visible")
        expect(toggle).to_contain_text("и ещё 17")
        toggle.press("Enter")
        popup = page.get_by_role("dialog", name="Модели · 18")
        expect(popup.locator("li")).to_have_count(18)
        expect(popup.locator("li span:first-child")).to_have_text([long_name, "recent", "other", *names[6:]])
        expect(popup.locator("li .num").first).to_have_text("3")
        assert rows.first.bounding_box()["height"] == height
        popup.locator("ol").evaluate("el => el.scrollTop = 100")
        page.evaluate("loadDashboard()")
        assert popup.locator("ol").evaluate("el => el.scrollTop") == 100
        page.keyboard.press("Escape")
        expect(popup).to_be_hidden()
        expect(toggle).to_be_focused()
        page.evaluate("loadDashboard()")
        expect(toggle).to_be_focused()

        page.evaluate('showTab("events")')
        page.set_viewport_size({"width": 320, "height": 700})
        table = page.locator("#events-table")
        mobile = table.locator('[data-session-models="many"]:visible')
        expect(mobile).to_have_text("Модели · 18")
        mobile.tap()
        expect(popup).to_be_visible()
        assert popup.evaluate("el => el.getBoundingClientRect().right <= innerWidth")
        page.touchscreen.tap(5, 5)
        expect(popup).to_be_hidden()
        page.set_viewport_size({"width": 1440, "height": 900})
        page.locator("#events-search").fill("model-14")
        expect(table.locator(".session-row .traffic-model")).to_have_text("model-14")
        table.locator(".session-toggle").click()
        expect(table.locator(".session-children .traffic-model")).to_have_text("model-14")
    finally:
        page.close()


def check_touch(browser):
    page = dashboard(browser, "ru-RU", 320, traffic=sample_traffic(), theme="dark", touch=True)
    try:
        controls = page.locator(".chart-tools button, .chart-data summary, .chart-bar, #traffic-scroll button")
        assert controls.evaluate_all("""els => els.every(el => {
            const box = el.getBoundingClientRect();
            return box.width >= 44 && box.height >= 44;
        })""")
        page.locator('#traffic-view [data-view=bars]').tap()
        expect(page.locator(".chart-bar-fill").last).to_be_visible()
        page.locator('#traffic-view [data-view=line]').tap()
        expect(page.locator(".chart-columns path[data-series=activity]")).to_be_visible()
        page.locator(".chart-bar").nth(22).tap()
        expect(page.locator("#recent-events .session-row .traffic-count")).to_have_text("7")
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    finally:
        page.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("chromium", type=Path, nargs="?")
    parser.add_argument("--screenshots", type=Path, help="Save README dashboard captures in this directory")
    args = parser.parse_args()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=args.chromium, args=["--no-sandbox"])
        for lang in ("ru-RU", "en-US"):
            for theme in ("light", "dark"):
                check_traffic(browser, lang, theme, args.screenshots)
        check_theme(browser)
        check_week(browser)
        check_touch(browser)
        check_session_models(browser)
        page = dashboard(browser, "ru-RU", 1440)
        check_curves(page)
        expect(page.get_by_role("heading", name="Производительность")).to_be_visible()
        expect(page.get_by_role("heading", name="Проверка находок")).to_have_count(0)
        expect(page.locator("#review-badge")).to_have_text("3")
        page.locator("#period").select_option("168")
        cache = page.locator(".performance-card").last
        expect(cache.locator("strong")).to_have_text(re.compile(r"^20\s*%$"))
        page.locator("#traffic-table-label").click()
        region = page.locator("#traffic-table")
        expect(region).to_be_visible()
        expect(region.locator("tr").filter(has=page.locator("#traffic-table-day-2026-12-31")).locator(".cache-rate")).to_have_text(re.compile(r"^33,3\s*%$"))
        expect(region.locator("tr").filter(has=page.locator("#traffic-table-day-2027-1-2")).locator(".cache-rate")).to_have_text(re.compile(r"^0\s*%$"))
        expect(region.locator("tr").filter(has=page.locator("#traffic-table-day-2027-1-1")).get_by_text("Нет данных")).to_have_count(1)
        page.close()
        legacy = dashboard(browser, "en-US", 390, with_cache=False)
        legacy.locator("#period").select_option("168")
        cache = legacy.locator(".performance-card").last
        expect(cache.locator("strong")).to_have_text("—")
        expect(cache.get_by_text("No data", exact=True)).to_be_visible()
        expect(cache.locator("svg")).to_have_count(0)
        legacy.close()
        browser.close()
    print("PASS: RU/EN overview, light/dark/auto, 320–1440px, curves, sparse/empty/cache states, keyboard, touch and sessions")


if __name__ == "__main__":
    main()
