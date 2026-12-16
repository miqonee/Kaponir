#!/usr/bin/env python3
"""Exercise conflict receipts through a stock Community binary and a loopback provider.

No external API, Docker, real user records or model downloads.
Usage: python3 scripts/validate_review_conflict_memory.py target/debug/kaponir
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from validate_console import choose_preference, free_port, wait_for

VALUE = "CedarFixtureReview97"
TEXT = f"Never publish internal project {VALUE}."
OTHER = f"Review a different internal project context containing {VALUE}."

def wait_for_review_ready(page):
    # The panel loads scripts in order. review.js defines setReviewFeedback
    # before workspace.js provides workButton, even after the HTML has loaded.
    # Wait for a real successful first Findings read, not a script's declaration.
    page.locator("#tab-review").wait_for(state="visible", timeout=15000)
    page.wait_for_function("""() =>
        typeof setReviewFeedback === "function" &&
        typeof workButton === "function" &&
        typeof ReviewUI !== "undefined" && !!ReviewUI.data && !ReviewUI.stale &&
        document.querySelector("#review-list")?.getAttribute("aria-busy") === "false"
    """, timeout=15000)


def visible_activity(result, view):
    # An ordinary finding with the same receipt removes the request-only
    # row. An async discovery can make that transition before GET returns
    # or afterwards. Assert the visible outcome across both, never twice.
    expected = "mask_confirmed" if view == "history" else "requires_review"
    state = "remembered_conflict" if view == "history" else "pending"
    flag = "same_mask" if view == "history" else "requires_review"
    request_only = result["conflict_activity"]
    assert VALUE not in json.dumps(request_only, ensure_ascii=False), request_only
    observed = []
    for row in request_only:
        assert row["state"] == expected, row
        observed.append(row["event_id"])
    for item in result["items"]:
        assert "review_evidence" not in item, "private proof metadata leaked"
        if item.get("repeat_review") == flag:
            assert item["state"] == state, item
            observed.append(item["event_id"])
    assert len(observed) == len(set(observed)), (view, observed)
    return sorted(observed, reverse=True)


def exercise(binary, output):
    from playwright.sync_api import expect, sync_playwright

    deliveries = []
    reject_next = threading.Event()
    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            self.send_json({"data":[{"id":"fixture"}]})

        def send_json(self, data, status=200):
            raw = json.dumps(data).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if self.path == "/analysis":
                payload = json.loads(body["messages"][-1]["content"])
                data = {"candidates":[{"value":VALUE,"kind":"PROJ","confidence":.86}]
                        if VALUE in payload.get("source","") else []}
                self.send_json({"choices":[{"finish_reason":"stop","message":{"content":json.dumps(data)}}]})
                return
            deliveries.append(body)
            if reject_next.is_set():
                reject_next.clear()
                self.send_json({"error":{"code":"fixture_unavailable"}},503)
                return
            self.send_json({"choices":[{"index":0,"finish_reason":"stop",
                             "message":{"role":"assistant","content":f"Fixture reply {len(deliveries)}."}}]})

    provider = ThreadingHTTPServer(("127.0.0.1",0), Provider)
    threading.Thread(target=provider.serve_forever, daemon=True).start()
    upstream = f"http://127.0.0.1:{provider.server_port}"
    env = {k:v for k,v in os.environ.items() if not k.startswith("KAPONIR_")}
    base = f"http://127.0.0.1:{free_port()}"
    with tempfile.TemporaryDirectory(prefix="kaponir-conflict-memory-") as directory:
        home = Path(directory)
        cli = [str(binary.resolve()), "--home", str(home)]
        subprocess.run(cli+["init"], check=True, env=env, capture_output=True)
        def start():
            return subprocess.Popen(cli+["serve","--listen",base.split("//")[1],"--openai-upstream",upstream],
                                    env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        proc = start()
        def api(path, body=None, method=None, headers=None, expected=200):
            data = json.dumps(body).encode() if body is not None else None
            req = Request(base+path, data=data, method=method,
                          headers={"Content-Type":"application/json",**(headers or {})})
            try:
                with urlopen(req, timeout=20) as response:
                    assert response.status == expected, (path, response.status)
                    return json.load(response)
            except HTTPError as err:
                assert err.code == expected, (path,err.code,err.read())
                return json.load(err)

        def gateway(session, text=TEXT, **extra):
            api("/v1/chat/completions", {"messages":[{"role":"user","content":text}],"model":"fixture",**extra},
                headers={"X-Kaponir-Session":session})
            return deliveries[-1]["messages"][-1]["content"]

        def rows():
            return api("/api/v1/ui/review?status=all")["items"]

        def activity(view):
            result = api(f"/api/v1/ui/review?status={view}&source=all&kind=&stable=true")
            return visible_activity(result, view)

        def fresh_activity(view, after):
            event = wait_for(lambda: next((event for event in activity(view) if event > after), None))
            assert event > after
            other = "pending" if view == "history" else "history"
            assert event not in activity(other), (event, view)
            return event

        def finding(excerpt):
            return wait_for(lambda: next((r for r in rows()
                if r["origin"] == "learning" and r["value"] == VALUE and excerpt in r["context"]), None))

        def path(item, action):
            return f"/api/v1/ui/review/{item['origin']}/{item['id']}/{action}"

        def attempt(item, action="mask", scope="team", expected=400, occurrences=()):
            return api(path(item, action), {"kind":"PROJ","scope":scope,
                       "expected_excerpt":item["excerpt_id"],"occurrences":list(occurrences)}, expected=expected)

        def resolve(item, data, choice, remember, expected=200):
            ticket = data["error"]["details"]["resolution"]
            return api(path(item,"resolve-conflict"),
                       {"ticket":ticket["ticket"],"attempt":ticket["attempt"],"choice":choice,"remember":remember},
                       expected=expected)

        def install_keep(rule_id, scope="personal"):
            api("/api/v1/rules",{"scope":scope,"rule":{"id":rule_id,"kind":"KEEP","value":VALUE,
                    "action":"keep","case_sensitive":True}})

        def remove(scope, rule_id):
            group = next(r for r in api("/api/v1/rules") if r["scope"] == scope)
            index = next(i for i,r in enumerate(group["file"]["rule"]) if r["id"] == rule_id)
            api(f"/api/v1/rules/{scope}/{index}?revision={group['revision']}",method="DELETE")

        def memory():
            result = api("/api/v1/ui/review/remembered")
            assert VALUE not in json.dumps(result, ensure_ascii=False)
            return result["items"]

        try:
            wait_for(lambda:api("/api/v1/ui/info"))
            settings = api("/api/v1/ui/analysis")["settings"]
            settings.update(provider="api",model="fixture",url=upstream+"/analysis",
                            enabled=True,background=True,auto_apply=False,auto_review=False)
            api("/api/v1/ui/analysis",{"settings":settings},"PUT")
            category = api("/api/v1/ui/categorization")["settings"]
            category.update(provider="none",scenario="standard")
            api("/api/v1/ui/categorization",{"settings":category},"PUT")

            # Seed the exact user occurrence under a real KEEP. That value
            # is synthetic and is sent only to the loopback provider.
            install_keep("fixture-personal-keep")
            assert gateway("fixture-warm") == TEXT
            first = finding(TEXT)
            assert first["event_id"] and first["document_rule"]["action"] == "keep"

            group = attempt(first, occurrences=(first["key"],"learning:independent"))
            assert group["error"]["message"] == "rule_action_conflict"
            assert "resolution" not in group["error"]["details"]
            denied = attempt(first,scope="personal")
            before = api("/api/v1/rules")
            denied_result = resolve(first,denied,"mask",True,expected=409)
            assert denied_result["error"]["message"] == "review_mask_edit_rule"
            assert api("/api/v1/rules") == before and memory() == []

            stale = attempt(first)
            install_keep("fixture-policy-revision")
            assert resolve(first,stale,"mask",True,expected=409)["error"]["message"] == "review_stale"
            remove("personal","fixture-policy-revision")
            assert memory() == []
            error = attempt(first)

            with sync_playwright() as pw:
                browser = pw.chromium.launch(executable_path=os.getenv("CHROMIUM_BIN") or shutil.which("chromium"),
                                            headless=True,args=["--no-sandbox"])
                page = browser.new_page(viewport={"width":390,"height":900},locale="ru-RU")
                errors = []
                page.on("pageerror",lambda e:errors.append(str(e)))
                page.goto(base+"/ui/#review")
                try:
                    wait_for_review_ready(page)
                except Exception:
                    raise AssertionError((page.url, errors, page.locator("body").inner_text()[:800]))
                # Show the real typed failure returned by the gateway for a stale
                # choice; the following keyboard click uses the normal UI handler.
                page.evaluate("""([row,payload]) => {
                    const e = new Error(payload.error.message);
                    e.messageKey = payload.error.message; e.status = 400;
                    e.details = payload.error.details;
                    setReviewFeedback('Fixture', [reviewFailure(row,e,'mask')]);
                }""",[first,error])
                page.get_by_role("button",name="Разобрать ошибки").click()
                dialog = page.locator("#review-errors")
                toggle = dialog.get_by_role("checkbox",name="Запомнить для таких же случаев")
                expect(toggle).to_be_visible()
                check = toggle.bounding_box()
                box = dialog.locator(".review-remember-check").bounding_box()
                assert check and box and 12 <= check["width"] <= 24 and 44 <= box["height"] < 82
                assert dialog.evaluate("el => el.scrollWidth <= el.clientWidth + 1")
                expect(dialog.get_by_text("Это не исключение.",exact=False)).to_be_visible()
                expect(toggle).not_to_be_checked()
                toggle.press("Space")
                expect(toggle).to_be_checked()
                if output:
                    page.screenshot(path=str(output/"conflict-ru-390.png"),full_page=True)
                with page.expect_response(lambda r:r.request.method=="POST" and r.url.endswith("/resolve-conflict")) as save:
                    dialog.get_by_role("button",name="Маскировать",exact=True).press("Enter")
                saved = save.value.json()
                assert saved["created_rule"] and saved["remembered"] and saved["scope"] == "team", saved
                expect(page.locator("#review-result")).to_contain_text("Решение запомнено.")
                assert len(memory()) == 1 and memory()[0]["protected_repeats"] == 0
                masks = [r for group in api("/api/v1/rules") for r in group["file"].get("rule",[])
                         if r.get("value") == VALUE and r["action"] == "mask"]
                assert len(masks) == 1 and masks[0]["case_sensitive"]
                rule_id = masks[0]["id"]

                # Same already warm proxy session, real bytes inspected only at
                # the loopback provider. Replacement, not response restoration.
                wire = gateway("fixture-warm")
                assert wire != TEXT and VALUE not in wire
                assert memory()[0]["protected_repeats"] == 1
                # Ordinary GET must show a NEW verified event before any further
                # operator action. The original raw occurrence is not upgraded.
                first_repeat = fresh_activity("history", first["event_id"])
                assert not activity("pending")
                assert first["event_id"] not in activity("history")
                assert VALUE not in gateway("fixture-warm")
                second_repeat = fresh_activity("history", first_repeat)
                assert memory()[0]["protected_repeats"] == 2
                assert VALUE not in gateway("fixture-context-change", OTHER)
                assert memory()[0]["protected_repeats"] == 2
                assert activity("history")[0] == second_repeat
                assert VALUE not in gateway("fixture-unsupported", user="fixture")
                unsupported = fresh_activity("pending", second_repeat)
                assert memory()[0]["protected_repeats"] == 2
                assert VALUE not in gateway("fixture-changed-model", model="fixture-other")
                changed_model = fresh_activity("pending", unsupported)
                assert memory()[0]["protected_repeats"] == 2
                reject_next.set()
                api("/v1/chat/completions", {"model":"fixture","messages":[{"role":"user","content":TEXT}]},
                    headers={"X-Kaponir-Session":"fixture-failed-delivery"},expected=503)
                assert VALUE not in deliveries[-1]["messages"][-1]["content"]
                failed = fresh_activity("pending", changed_model)
                assert len({first["event_id"], first_repeat, second_repeat, unsupported, changed_model, failed}) == 6
                assert not set((unsupported, changed_model, failed)).intersection(activity("history"))
                assert memory()[0]["protected_repeats"] == 2

                page.keyboard.press("Escape")
                expect(dialog).not_to_be_visible()
                page.locator("#review-refresh").click()
                checks = page.locator("#review-conflict-activity")
                expect(checks).to_contain_text("Повторы для проверки")
                checks.locator("summary").press("Enter")
                bad_event = checks.get_by_role("button",name=f"Открыть запрос {failed}",exact=True)
                expect(bad_event).to_be_visible()
                bad_event.press("Enter")
                expect(page.locator("#inspector-dialog")).to_be_visible()
                page.keyboard.press("Escape")
                expect(page.locator("#inspector-dialog")).not_to_be_visible()
                page.get_by_role("button",name="Разобранные",exact=True).click()
                expect(checks).to_contain_text("Подтверждённые повторы")
                expect(checks.get_by_role("button",name=f"Открыть запрос {second_repeat}")).to_be_visible()
                if output:
                    page.screenshot(path=str(output/"verified-repeats-ru-390.png"),full_page=True)
                page.get_by_role("button",name="Запомненные решения").click()
                ledger = page.locator("#review-remembered")
                expect(ledger).to_contain_text("Подтверждённых защищённых повторов: 2")
                if output:
                    page.screenshot(path=str(output/"remembered-ru-390.png"),full_page=True)
                ledger.get_by_role("button",name="Открыть находку",exact=True).click()
                expect(page.locator("#finding-detail [data-review-key]")).to_have_attribute("data-review-key",first["key"])
                page.get_by_role("button",name="Разобранные",exact=True).click()
                page.get_by_role("button",name="Запомненные решения").click()
                ledger.get_by_role("button",name="Снова спрашивать",exact=True).click()
                expect(ledger).to_contain_text("Запоминание отменено.")
                assert memory() == []
                before_activity = (activity("pending"), activity("history"))
                assert VALUE not in gateway("fixture-warm")
                assert (activity("pending"), activity("history")) == before_activity
                assert rule_id in json.dumps(api("/api/v1/rules"))

                # The old occurrence was never protected merely because a rule
                # was later created. A fresh attempt to KEEP on it is a conflict.
                page.keyboard.press("Escape")
                current = finding(TEXT)
                keep = attempt(current,"keep")
                assert keep["error"]["message"] == "rule_action_conflict"
                choose_preference(page,"language","en")
                choose_preference(page,"theme","dark")
                page.evaluate("""([row,payload]) => {
                    const e = new Error(payload.error.message);
                    e.messageKey=payload.error.message; e.status=400; e.details=payload.error.details;
                    setReviewFeedback('Fixture', [reviewFailure(row,e,'keep')]);
                }""",[current,keep])
                page.get_by_role("button",name="Review errors").click()
                expect(dialog.get_by_role("checkbox",name="Remember for matching conflicts")).not_to_be_checked()
                if output:
                    page.screenshot(path=str(output/"conflict-en-390-dark.png"),full_page=True)
                before = api("/api/v1/rules")
                dialog.get_by_role("checkbox",name="Remember for matching conflicts").check()
                with page.expect_response(lambda r:r.request.method=="POST" and r.url.endswith("/resolve-conflict")) as keep_save:
                    dialog.get_by_role("button",name="Keep current rule",exact=True).click()
                assert keep_save.value.json()["remembered"]
                assert api("/api/v1/rules") == before  # no duplicate mask or allow
                assert attempt(finding(TEXT),"keep")["error"]["message"] == "rule_action_conflict"
                assert VALUE not in gateway("fixture-warm")
                assert memory()[0]["protected_repeats"] == 1

                # One remembered conflict does not cover any member of a
                # mixed group; the raw historical occurrence still reports.
                group = attempt(finding(TEXT),"keep",occurrences=(first["key"],"detector:9223372036854775807"))
                assert "resolution" not in group["error"]["details"]
                page.keyboard.press("Escape")
                expect(ledger).not_to_be_visible()
                proc.terminate()
                proc.wait(timeout=15)
                proc = start()
                wait_for(lambda:api("/api/v1/ui/info"))
                assert memory()[0]["current"] is True
                assert VALUE not in gateway("fixture-restart-with-mask")
                assert memory()[0]["protected_repeats"] == 2

                remove("team",rule_id)
                assert memory()[0]["current"] is False
                assert gateway("fixture-no-mask") == TEXT
                # The original returns to the real provider after revocation.
                # This exact fresh event is shown under Needs review, never Verified.
                raw_event = fresh_activity("pending", failed)
                assert raw_event not in activity("history")
                assert memory()[0]["protected_repeats"] == 2
                api("/api/v1/rules",{"scope":"team","rule":{"id":"fixture-different-winner","kind":"CUSTOM",
                        "value":VALUE,"action":"mask","case_sensitive":True}})
                assert VALUE not in gateway("fixture-other-rule")
                other_rule = fresh_activity("pending", raw_event)
                assert other_rule not in activity("history")
                assert memory()[0]["protected_repeats"] == 2
                remove("team","fixture-different-winner")
                changed = attempt(finding(TEXT))
                assert changed["error"]["message"] == "rule_action_conflict"
                assert not errors, errors
                browser.close()

            # Forget changes the review ledger only; it survives restart, as
            # does the still active, explicit personal KEEP.
            proc.terminate()
            proc.wait(timeout=15)
            proc = start()
            wait_for(lambda:api("/api/v1/ui/info"))
            assert len(memory()) == 1 and not memory()[0]["current"]
            assert gateway("fixture-restart") == TEXT
            row = memory()[0]
            api(f"/api/v1/ui/review/remembered/{row['id']}/forget",{"version":row["version"]})
            assert memory() == [] and gateway("fixture-restart") == TEXT

            item = finding(TEXT)
            keep_allow = resolve(item,attempt(item),"keep_current",True)
            assert keep_allow["remembered"] and not keep_allow["created_rule"] and keep_allow["action"] == "keep"
            last_known = max(event for view in ("pending", "history") for event in activity(view))
            assert gateway("fixture-keep-still-visible") == TEXT
            kept_raw = fresh_activity("pending", last_known)
            assert kept_raw not in activity("history")
            assert memory()[0]["protected_repeats"] == 0
            assert attempt(finding(TEXT))["error"]["message"] == "rule_action_conflict"

        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=15)
            provider.shutdown()
            provider.server_close()
    print("Conflict memory: CLI and browser, exact fresh verification, real raw/unknown events visible, cache, revoke and reload passed.")

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary",type=Path)
    parser.add_argument("--output",type=Path)
    args = parser.parse_args()
    if args.output:
        args.output.mkdir(parents=True,exist_ok=True)
    exercise(args.binary,args.output)
