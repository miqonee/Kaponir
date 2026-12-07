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


def serve_assets(route, with_cache):
    path = urlsplit(route.request.url).path
    if path == "/api/v1/ui/info":
        return route.fulfill(json={"editable": True, "owner": "fixture", "prefix": "ANON",
                                   "stats": {"journal_open": 3}, "provider_configured": True})
    if path == "/api/v1/ui/metrics":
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


def dashboard(browser, lang, width, with_cache=True):
    page = browser.new_page(locale=lang, timezone_id="UTC", reduced_motion="reduce",
                            viewport={"width": width, "height": 900})
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.route("**/*", lambda route: serve_assets(route, with_cache))
    page.clock.set_fixed_time(NOW)
    page.goto("https://overview-fixture.test/ui/#overview")
    expect(page.locator("#performance-cards article")).to_have_count(3)
    assert not errors, errors
    return page


def check_week(browser):
    page = dashboard(browser, "en-US", 320)
    try:
        period = page.locator("#period")
        period.select_option("1")
        expect(page.locator(".performance-percentiles strong")).to_have_text(["—", "—"])
        expect(page.get_by_text("No timing samples in this period", exact=True)).to_be_visible()
        expect(page.locator(".performance-card").nth(1).locator("strong")).to_have_text("0")
        cache = page.locator(".performance-card").last
        expect(cache.locator("strong")).to_have_text("0%")
        expect(cache.get_by_text("Bypassed: 6", exact=True)).to_be_visible()
        expect(cache.locator("circle")).to_have_count(1)
        period.select_option("168")
        expect(page.locator(".performance-percentiles strong")).to_have_text(["20 ms", "73 ms"])
        expect(page.get_by_text("Out of 11 finished requests")).to_be_visible()
        expect(page.locator(".performance-card").nth(1).locator("strong")).to_have_text("3")
        expect(cache.locator("strong")).to_have_text("20%")
        expect(cache.get_by_text("Measured requests: 3 of 11", exact=True)).to_be_visible()
        expect(cache.get_by_text("Bypassed: 11", exact=True)).to_be_visible()
        expect(cache.get_by_text("Hits: 1 · misses: 4", exact=True)).to_be_visible()
        expect(cache.locator("svg")).to_have_attribute("aria-hidden", "true")
        expect(cache.locator("circle")).to_have_count(2)
        expect(cache.locator("path")).to_have_count(0)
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
        expect(row.get_by_role("cell").nth(1)).to_have_text("2")
        expect(row.get_by_role("cell").nth(2)).to_have_text("20 ms")
        expect(row.get_by_role("cell").nth(3)).to_have_text("73 ms")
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("chromium", type=Path)
    args = parser.parse_args()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=str(args.chromium.resolve()), args=["--no-sandbox"])
        check_week(browser)
        page = dashboard(browser, "ru-RU", 1440)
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
    print("PASS: synthetic Chromium overview, timing sample/empty/cache states, year transition and keyboard/320–390px/280px container")


if __name__ == "__main__":
    main()
