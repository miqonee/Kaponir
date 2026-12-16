"""Real Community review UI with synthetic HTTP fixtures and no external traffic."""
from pathlib import Path
from urllib.parse import urlparse, parse_qs
import os

ASSETS = Path(__file__).resolve().parents[1] / "crates/kaponir-proxy/assets"


def check(browser, lang, width, theme, split=False):
    from playwright.sync_api import expect
    page = browser.new_page(locale=lang, color_scheme=theme, viewport={"width": width, "height": 900})
    page.set_default_timeout(12000)
    errors, reads, writes, selections = [], [], [], []
    page.on("pageerror", lambda e: errors.append(str(e)))
    ids = [f"learning:learning:entry:{i}" for i in range(1, 13)]
    item = dict(key=ids[0], id="learning:entry:1", value="Synthetic-X", context="Test Synthetic-X",
                kind="PROJ", scope="team", origin="learning", state="pending", source="synthetic",
                model="test", extraction_confidence=0.6, categorization_state="not_run",
                excerpt_id="0"*64, occurrence_keys=ids, proposal_conflict=split)
    spare = dict(item, key="learning:learning:entry:spare", id="learning:entry:spare", value="Synthetic-Y")
    spare.pop("occurrence_keys")
    spare["proposal_conflict"] = False
    bad = {"stale": False, "unavailable": False}
    def respond(route):
        req = route.request
        u = urlparse(req.url)
        if u.hostname != "127.0.0.1":
            return route.abort()
        if u.path.startswith("/ui/"):
            asset = (ASSETS / (u.path[4:] or "index.html")).resolve()
            if asset.is_file() and ASSETS in asset.parents:
                return route.fulfill(path=asset)
            return route.fulfill(status=404)
        endpoint = u.path.removeprefix("/api/v1/ui/")
        if endpoint == "info":
            return route.fulfill(json=dict(owner="Fixture", editable=True, prefix="KPN", version="fixture"))
        if endpoint == "jobs":
            return route.fulfill(json=dict(jobs=[], preview=[], total=0, active=0, updated=0))
        if endpoint == "review":
            rows = [item, spare]
            params = parse_qs(u.query)
            if params.get("keys"):
                assert req.method == "GET" and params["keys"] == [ids[1]] and params.get("status") == ["all"]
                selections.append(params["keys"][0])
                one = dict(item, key=ids[1], id=ids[1].split(":",1)[1])
                one.pop("occurrence_keys")
                rows = [one]
            return route.fulfill(json=dict(total=len(rows), limit=100, offset=0, items=rows,
                                           pending=len(rows), editable=True, jobs=[], sources=[]))
        if endpoint == "review/compare":
            data = req.post_data_json
            assert req.method == "POST" and data["key"] == ids[0] and data["expected_excerpt"] == item["excerpt_id"]
            assert data["keys"] in (ids[:10], ids[10:])
            reads.append(data["keys"])
            if bad["stale"]:
                return route.fulfill(status=400, json={"error":{"message":"review_stale"}})
            if bad["unavailable"]:
                return route.fulfill(status=503, json={"error":{"message":"unavailable"}})
            values = []
            for key in data["keys"]:
                idx = ids.index(key)
                values.append(dict(state={4:"rejected", 8:"covered"}.get(idx,"pending"),
                                   review_state={5:"stale", 6:"failed", 7:"needs_review"}.get(idx,"succeeded"),
                                   detection=0.6, classification=None, review=[0.6,0.7,None,0.0][idx%4],
                                   rule=None if idx==8 else "keep", proposal=dict(action="keep" if split and idx else "mask",
                                                              kind="PROJ", scope="team")))
            return route.fulfill(json=dict(items=values))
        if endpoint == "review/selection":
            errors.append("unexpected selection write")
            return route.fulfill(status=400,json={})
        if endpoint.startswith("review/learning/"):
            writes.append(endpoint)
            if len(writes) == 1:
                return route.fulfill(status=400, json={"error":{"message":"rule_action_conflict","details":{
                    "active_rule":{"action":"keep","id":"fixture","index":1,"scope":"team"},
                    "requested_action":"mask"}}})
            return route.fulfill(json={"ok":True,"state":"masked"})
        return route.fulfill(json={})
    page.route("**/*", respond)
    try:
        page.goto("http://127.0.0.1/ui/#review")
        page.locator("#review-list .finding-value").first.click()
        detail = page.locator("#finding-detail")
        comparison = detail.locator(".review-comparison")
        assert not reads and not writes and not selections
        if split:
            expect(detail.locator("[data-decision]")).to_have_count(0)
            expect(detail).to_contain_text("Предложения ИИ различаются" if lang == "ru" else "AI")
        else:
            expect(detail.locator("#finding-close-effect")).to_be_visible()
            expect(detail.locator("[aria-describedby=finding-close-effect]")).to_be_visible()
        summary = comparison.locator("summary")
        summary.press("Enter")
        expect(comparison.locator("li")).to_have_count(10)
        expect(comparison.locator("li").nth(1)).to_contain_text("70.0%")
        assert ("Оценка пересмотра" if lang == "ru" else "Review score") not in comparison.locator("li").nth(2).inner_text()
        expect(comparison.locator("li").nth(3)).to_contain_text("· " + ("Оценка пересмотра" if lang=="ru" else "Review") )
        assert "0.0%" in comparison.locator("li").nth(3).inner_text().split("·")[-1]
        for i, messages in enumerate([
            ("Находка отклонена","Finding rejected"), ("Предложение устарело","Proposal is out of date"),
            ("Проверка не завершена","Review did not finish"), ("ИИ просит решить вручную","AI needs a human decision"),
            ("Учтено настройками","Covered by current settings"),
        ], start=4):
            row = comparison.locator("li").nth(i)
            expect(row).to_contain_text(messages[lang == "en"])
            expect(row).not_to_contain_text("Предложение ИИ" if lang=="ru" else "AI suggestion")
        assert "Synthetic-X" not in comparison.inner_text()
        assert comparison.evaluate("node=>node.scrollWidth<=node.clientWidth+1")
        comparison.locator("button").last.click()
        expect(comparison.locator("li")).to_have_count(2)
        assert reads == [ids[:10],ids[10:]]
        assert not selections and not writes
        summary.click()
        bad["unavailable"] = True
        summary.click()
        expect(comparison.locator("button")).to_have_count(1)
        bad.update(unavailable=False,stale=True)
        comparison.locator("button").click()
        expect(comparison.locator("li")).to_have_count(0)
        expect(comparison.locator("[role=status]")).to_contain_text("Состав группы" if lang=="ru" else "group has changed")
        bad.update(stale=False)
        summary.click()
        if not split:
            detail.locator("[data-decision=mask]").click()
            if page.locator("#review-confirm").is_visible():
                page.locator("#review-confirm-apply").click()
            page.locator("#review-open-errors").click()
            dialog = page.locator("#review-errors")
            count = len(reads)
            card = dialog.locator(".review-comparison")
            card.locator("summary").click()
            expect(card.locator("li")).to_have_count(10)
            assert len(reads) == count + 1 and len(writes) == 1 and not selections
            expect(card.locator("li").nth(4)).to_contain_text("Находка отклонена" if lang=="ru" else "Finding rejected")
            assert dialog.evaluate("node=>node.scrollWidth<=node.clientWidth+1")
            if os.environ.get("UI_OUT"):
                dialog.screenshot(path=f"{os.environ['UI_OUT']}/{lang}-{width}-comparison.png")
            card.locator("li button").nth(1).click()
            expect(dialog).to_be_hidden()
            expect(detail).to_be_visible()
            assert selections == [ids[1]]
            assert len(writes)==1
        assert not errors,errors
        print("PASS", lang,width,theme,"split",split,"reads",len(reads),"writes",len(writes))
    finally:
        if errors: print("browser failure",errors[:2])
        page.close()


if __name__ == "__main__":
    from playwright.sync_api import sync_playwright
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.environ.get("CHROMIUM_BIN"),headless=True)
        for args in [("ru",1280,"light"), ("en",390,"dark"), ("ru",360,"dark",True)]:
            check(browser,*args)
        browser.close()
