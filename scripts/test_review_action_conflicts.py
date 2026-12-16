"""Synthetic UI regression: real static panel, no proxy, no real credentials or network."""
from pathlib import Path
from urllib.parse import urlparse,parse_qs
import os

ASSETS=Path(__file__).resolve().parent.parent/"crates/kaponir-proxy/assets"

def run(browser, language, width, mode):
    from playwright.sync_api import expect
    page=browser.new_page(viewport={"width":width,"height":860},locale=language)
    page.set_default_timeout(4000)
    errors=[]
    page.on("pageerror",lambda error:errors.append(str(error)))
    writes=[]
    selected=[]
    totals=217 if mode=="batch" else 4 if mode=="siblings" else 3
    items=[dict(key=f"detector:{i}",id=str(i),origin="detector",kind="PERSON",scope="team",state="open",source="Demo",
               value=f"Synthetic {i}",excerpt_id=f"example-{i}",context=f"Demo Synthetic {i}.")
           for i in range(1,totals+1)]
    f=items[-1]
    f["value"]='<b>Demo</b> '+"a"*75
    rule=dict(id="example",action="keep",kind="PERSON",value=f["value"])
    def mock(route):
        u=urlparse(route.request.url)
        if u.hostname!="127.0.0.1":
            return route.abort()
        path=u.path
        if path.startswith("/ui/"):
            asset=ASSETS/(path[4:] or "index.html")
            if asset.is_file() and ASSETS in asset.resolve().parents:
                return route.fulfill(path=asset)
            return route.fulfill(status=404,body="")
        endpoint=path.removeprefix("/api/v1/ui/")
        if endpoint=="info":
            return route.fulfill(json=dict(owner="Demo",prefix="KPN",editable=True,version="fixture",official=False))
        if endpoint=="review":
            data=items
            params=parse_qs(u.query)
            if params.get("keys"):
                if params.get("status")==["all"] and params["keys"]==[f["key"]]:
                    data=[f]
                    selected.append(f["key"])
                else:
                    data=[]
            return route.fulfill(json=dict(total=len(data),limit=250,offset=0,jobs=[],sources=[],items=data,
                                          editable=True,pending=len(data),capture_review=True))
        if endpoint=="jobs":
            return route.fulfill(json=dict(jobs=[],preview=[],total=0,active=0,updated=0))
        if endpoint=="review/selection":
            errors.append("unexpected selection write")
            return route.fulfill(status=400,json={})
        if endpoint=="rules":
            return route.fulfill(json=[{"scope":"team","file":{"rule":[rule],"corp":{"domains":[]}},
                                        "rule_indices":[4],"domain_indices":[],"domain_hosts":[],"revision":"demo"}])
        if endpoint.startswith("review/detector/"):
            writes.append(endpoint)
            index=int(path.split("/")[-2])
            if (index==totals and len(writes)<=totals) or (mode=="siblings" and index==totals-1):
                if mode=="unconfirmed":
                    return route.fulfill(status=503,json={"error":{"message":"internal_error"}})
                error=dict(message="rule_action_conflict")
                if mode!="legacy":
                    error["details"]=dict(active_rule=dict(id="example",index=4,scope="team",action="keep"),
                                          requested_action="mask")
                return route.fulfill(status=400,json={"error":error})
            return route.fulfill(json={"ok":True,"state":"masked","dataset":{"drafts":int(index<=207)}})
        return route.fulfill(json={})
    page.route("**/*",mock)
    page.goto("http://127.0.0.1/ui/#review")
    try:
        page.locator("#review-select-page").check()
        page.locator("#review-selection .primary").first.click()
        page.locator("#review-confirm-apply").click()
        page.locator("#review-open-errors").wait_for(timeout=20000)
        page.locator("#review-open-errors").click()
        dialog=page.locator("#review-errors")
        expect(dialog).to_be_visible()
        expect(page.locator("#review-close-errors")).to_be_focused()
        assert len(writes)==totals
        if mode=="unconfirmed":
            expect(dialog).to_contain_text("Результат не подтверждён")
            expect(dialog.get_by_text("Открыть находку")).to_be_visible()
            assert len(writes)==totals and not errors
            print("PASS",language,width,mode,"requests",len(writes))
            return
        if totals==217:
            expect(dialog).to_contain_text("Применено: 216")
            expect(dialog).to_contain_text("черновиков 207")
        cards=dialog.locator(".review-action-conflict")
        expect(cards).to_have_count(2 if mode=="siblings" else 1)
        card=cards.last
        expected="Маскировать" if language=="ru" else "Mask"
        expect(card.locator("dd").first).to_have_text(expected)
        expect(card.locator("dd").last).to_have_text(("Нет данных" if language=="ru" else "No data") if mode=="legacy" else ("Оставлять открытым" if language=="ru" else "Keep open"))
        assert card.evaluate("el=>el.scrollWidth<=el.clientWidth+1")
        assert dialog.evaluate("el=>el.scrollWidth<=el.clientWidth+1")
        assert "Synthetic" not in dialog.inner_text() and "<b>" not in dialog.inner_text()
        if os.environ.get("UI_OUT"):
            dialog.screenshot(path=f"{os.environ['UI_OUT']}/{language}-{width}-{mode}.png")
        card.locator('summary').first.click()
        expect(card.locator("code").first).to_have_text(f['value'])
        expect(card.locator("code b")).to_have_count(0)
        assert card.evaluate("el=>el.scrollWidth<=el.clientWidth+1")
        if mode=="single" or mode=="batch":
            card.locator(".rule-conflict button").first.click()
            expect(page.locator("#rule-editor")).to_be_visible()
            expect(page.locator("#rf-action")).to_have_value("keep")
            expect(page.locator("#rf-pattern")).to_have_value(f["value"])
            page.keyboard.press("Escape")
            page.go_back()
            page.locator("#review-open-errors").click()
            page.locator("#review-close-errors").press("Escape")
            expect(page.locator("#review-open-errors")).to_be_focused()
        if mode=="legacy":
            expect(card.locator(".rule-conflict button")).to_have_count(2)
            card.locator(".rule-conflict button").last.click()
            expect(dialog).to_be_hidden()
            expect(page.locator("#review-open-errors")).to_be_hidden()
        if mode=="siblings":
            card.locator(".rule-conflict button").nth(1).click()
            expect(page.locator("#finding-detail")).to_be_visible()
            assert selected==[f["key"]],selected
            assert len(writes)==totals
            page.locator("#finding-detail [data-decision=mask]").click()
            if page.locator("#review-confirm").is_visible():
                page.locator("#review-confirm-apply").click()
            expect(page.locator("#review-open-errors")).to_be_visible()
            page.locator("#review-open-errors").click()
            expect(cards).to_have_count(1)
            expect(dialog.locator("#review-errors-summary")).to_contain_text("Применено: 2")
            expect(dialog.locator("#review-error-note")).to_contain_text("Применено: 1")
            card.get_by_role("button",name="Оставить правило",exact=True).click()
            expect(dialog).to_be_hidden()
            assert writes==[f"review/detector/{i}/mask" for i in range(1,totals+1)]+[f"review/detector/{totals}/mask"]
        else:
            assert len(writes)==totals
        assert not errors,errors
        print("PASS",language,width,mode,"requests",len(writes))
    finally:
        if errors: print("browser exception",errors[:2])
        page.close()

if __name__=="__main__":
    from playwright.sync_api import sync_playwright
    with sync_playwright() as pw:
        chromium=pw.chromium.launch(executable_path=os.environ.get("CHROMIUM_BIN"),headless=True)
        for args in [("ru",1280,"batch"),("en",390,"single"),("ru",390,"siblings"),("en",360,"legacy"),("ru",390,"unconfirmed")]:
            run(chromium,*args)
        chromium.close()
