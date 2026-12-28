"""Local Chromium regressions for navigation with large pages and delayed reads."""
import argparse
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import shutil
import statistics
import threading

from playwright.sync_api import expect, sync_playwright

from benchmark_community_scaling import Fixture, LOOPBACK, Mock, OPEN, REVIEW, call, environment


def ready(page):
    expect(page.locator("#review-list")).to_have_attribute("aria-busy", "false")


def check_delayed(page, width):
    page.set_viewport_size({"width": width, "height": 900})
    network = page.context.new_cdp_session(page)
    network.send("Network.enable")
    network.send("Network.emulateNetworkConditions", {
        "offline": False, "latency": 450, "downloadThroughput": -1, "uploadThroughput": -1})
    history = page.locator("[data-review-view=history]")
    history.click()
    marker = page.locator("#review-list .skeleton")
    expect(marker).to_be_visible()
    top = page.locator("#review-list").bounding_box()["y"]
    expect(page.locator("#review-list .finding-value")).to_have_count(0)
    ready(page)
    assert abs(page.locator("#review-list").bounding_box()["y"] - top) < 1
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    page.locator("[data-review-view=pending]").click()
    expect(marker).to_be_visible()
    with page.expect_event("requestfailed", predicate=lambda req: REVIEW+"?" in req.url):
        page.evaluate("showTab('events')")
    network.detach()
    expect(page.locator("#review-list .finding-value")).to_have_count(0)
    page.evaluate("showTab('review')")
    ready(page)


def check_findings(page):
    page.evaluate("window.uiReady")
    for width in (390, 1440):
        check_delayed(page, width)
    size = page.locator("#review-size")
    size.select_option("1000")
    ready(page)
    assert 0 < page.locator("[data-review-row]").count() < 100
    expect(page.locator(".review-window")).to_have_count(0)
    page.locator("#review-select-page").check()
    assert page.evaluate("pickedCount()") == 1000
    page.evaluate("document.querySelector('#review-list').scrollIntoView({block:'end'})")
    end = page.locator('#review-list tr[aria-rowindex="1001"]')
    expect(end.locator("input")).to_be_checked()
    end.locator(".finding-value").click()
    next_button = page.locator("#finding-detail .next-finding")
    next_button.click()
    page.wait_for_function("() => ReviewUI.data && ReviewUI.offset === 1000 && ReviewUI.detailKey === ReviewUI.data.items[0]?.key")
    page.locator("#finding-detail .previous-finding").click()
    page.wait_for_function("() => ReviewUI.data && ReviewUI.offset === 0 && ReviewUI.detailKey === ReviewUI.data?.items[999]?.key")
    page.locator("#finding-detail .back-to-findings").click()
    expect(end.locator(".finding-value")).to_be_focused()
    page.evaluate("scrollTo(0,0)")
    first = page.locator('#review-list tr[aria-rowindex="2"] input')
    expect(first).to_be_checked()
    first.focus()
    page.evaluate("loadReview({background:true})")
    expect(first).to_be_focused()
    page.locator("#review-groups").click()
    group = page.locator("#review-list .review-group").first
    group.locator("summary").click()
    page.evaluate("loadReview({background:true})")
    expect(group).not_to_have_attribute("open", "")
    page.locator("#review-groups").click()
    first.focus()
    page.evaluate("rememberFindings('navigation-fixture')")
    page.evaluate("showTab('jobs')")
    requests = []
    page.on("request", lambda r: requests.append(r.url) if REVIEW+"?" in r.url else None)
    page.evaluate("returnFindings('navigation-fixture')")
    ready(page)
    assert len(requests) == 1, len(requests)
    assert page.evaluate("pickedCount()") == 1000
    page.locator("#review-select-page").uncheck()
    size.select_option("100")
    ready(page)
    expect(page.locator("[data-review-row]")).to_have_count(100)
    assert page.evaluate("pickedCount()") == 0


def check_settings(page):
    page.evaluate("showTab('ocr')")
    options = page.locator("#ocr-options")
    options.locator("summary").click()
    limit = options.locator("input[name=max_mib]")
    original = limit.input_value()
    trial = "17" if original != "17" else "16"
    limit.fill(trial)
    page.evaluate("showTab('events')")
    page.evaluate("showTab('ocr')")
    expect(limit).to_have_value(trial)
    expect(options).to_have_attribute("open", "")
    limit.fill(original)


def check_rules(page, port):
    bundle, _ = call(port, "/api/v1/ui/config/export", {"include_secrets": False})
    bundle["rules"]["personal"]["rule"] = [
        {"id": f"fixture-{i}", "value": f"Fixture-{i}", "kind": "PROJ", "action": "mask",
         "note": "Long note " * (1 if i % 3 else 14)} for i in range(3000)]
    call(port, "/api/v1/ui/config/import", bundle)
    timings = []
    for _ in range(6):
        timings.append(page.evaluate("""async () => {
          const start = performance.now();
          await showTab("rules");
          await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
          return performance.now() - start;
        }"""))
        expect(page.locator("#rules-list [data-rule-index]")).to_have_count(100)
        page.evaluate("showTab('events')")
    page.evaluate("showTab('rules')")
    page.locator("#rules-size").select_option("1000")
    assert 0 < page.locator("#rules-list [data-rule-index]").count() < 100
    page.evaluate("document.querySelector('#rules-list table').scrollIntoView({block:'end'})")
    expect(page.locator('#rules-list [data-rule-index="999"]')).to_be_visible()
    page.locator("#rules-next").click()
    expect(page.locator('#rules-list [data-rule-index="1000"] .rule-edit')).to_be_focused()
    page.locator("#rules-query").fill("Fixture-2999")
    expect(page.locator("#rules-list [data-rule-index]")).to_have_count(1)
    page.locator("#rules-query").fill("")
    page.locator("#rules-sort").click()
    expect(page.locator("#rules-list [data-rule-index]").first).to_have_attribute("data-rule-index", "2999")
    page.evaluate("showTab('review')")
    page.evaluate("""openFindingRule({document_rule:{id:'fixture-100', scope:'personal', index:100}})""")
    expect(page.locator("#rule-editor")).to_be_visible()
    expect(page.locator("#rules-range")).to_contain_text("2001")
    return {"rules_first_ms": timings[0], "rules_return_median_ms": statistics.median(timings[1:])}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    with ThreadingHTTPServer((LOOPBACK, 0), Mock) as mock, environment(args.binary.resolve(), mock.server_port) as (port, _):
        mock.lock, mock.mock_calls = threading.Lock(), 0
        worker = threading.Thread(target=mock.serve_forever, daemon=True)
        worker.start()
        try:
            fixture = Fixture(port)
            fixture.prepare(0, 250)
            fixture.seed(1250, OPEN)
            with sync_playwright() as pw:
                browser = pw.chromium.launch(executable_path=shutil.which("chromium"), args=["--disable-background-networking"])
                page = browser.new_page(locale="ru-RU", reduced_motion="reduce")
                errors = []
                page.on("pageerror", lambda e: errors.append(str(e)))
                page.set_default_timeout(10000)
                page.goto(f"http://{LOOPBACK}:{port}/ui/#review")
                check_findings(page)
                check_settings(page)
                timings = check_rules(page, port)
                assert not errors, errors
                print(json.dumps(timings))
                browser.close()
        finally:
            mock.shutdown()
            worker.join()


if __name__ == "__main__":
    main()
