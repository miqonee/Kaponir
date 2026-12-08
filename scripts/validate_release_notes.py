#!/usr/bin/env python3
"""Check the Community update panel in Chromium against a stock local binary.

Exercises the actual persisted snapshot, then varies browser responses for
deterministic installed, available, no-notes and disconnected states.
"""
import argparse
import json
from pathlib import Path
import shutil
import tempfile
import time

from playwright.sync_api import expect, sync_playwright

from test_ocr_proxy import free_port, Proxy, TOKEN


UPDATES = "/api/v1/ui/updates"
GITHUB = "https://github.com/miqonee/Kaponir"
CURRENT = "1.0.7"
NEW = "21.3.4"  # Higher than the version of the binary running this fixture.
NOTES = f"""## Fixture changes

- **One-click update** now reports \x60ready\x60.
- Review https://github.com/miqonee/Kaponir/pull/23.
- <em>This tag stays plain text</em>.
- [External note](https://example.invalid/docs)

<!-- kaponir-community {'a' * 40} -->
"""


def verify_browser(app, browser, output):
    context = browser.new_context(viewport={"width": 1366, "height": 900}, locale="ru-RU")
    page = context.new_page()
    errors, offsite = [], []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.on("request", lambda req: offsite.append(req.url) if not req.url.startswith(app.url + "/") else None)
    page.add_init_script('localStorage.setItem("kaponir-theme","light");')
    page.goto(app.url + "/ui/#admin")
    page.locator("#auth-token").fill(TOKEN)
    page.locator("#auth-form button[type=submit]").click()
    notes = page.locator("#update-notes-body")
    note_status = page.locator("#update-notes-status")
    note_version = page.locator("#update-notes-version")
    note_link = page.locator("#update-notes-link")
    button = page.locator("#update-check")

    # No HTTP interception yet: the server loaded the existing local cache.
    expect(note_version).to_have_text(f"Доступный релиз · v{NEW}")
    expect(note_status).to_have_text("Показана сохранённая копия заметок.")
    expect(notes.get_by_role("heading", name="Fixture changes")).to_be_visible()
    expect(notes.locator("strong")).to_have_text("One-click update")
    expect(notes.locator("code")).to_have_text("ready")
    expect(notes).to_contain_text("<em>This tag stays plain text</em>")
    assert notes.locator("em, img, iframe").count() == 0
    assert notes.get_by_role("link", name="External note").count() == 0
    assert notes.get_by_role("link", name="#23").count() == 1
    expect(notes).not_to_contain_text("kaponir-community")
    expect(note_link).to_have_attribute("href", f"{GITHUB}/releases/tag/v{NEW}")
    expect(note_link).to_have_attribute("rel", "noopener noreferrer")

    # Representative snapshots for the installed and available phases. Signing
    # and update eligibility are exercised by community_web_update_test.py.
    state = {
        "installed": CURRENT, "official": True, "enabled": True,
        "mode": "manual", "latest": None, "last_success": 1796680000,
        "checking": False, "reason": "current", "error": None,
        "operation": None, "can_install": False,
        "changelog": {"version": CURRENT, "body": NOTES, "cached": False},
    }
    disconnected = False

    def intercept(route):
        if disconnected:
            route.abort("internetdisconnected")
        else:
            route.fulfill(json=state)

    page.route("**" + UPDATES + "**", intercept)
    page.reload()
    expect(note_version).to_have_text(f"Установленный релиз · v{CURRENT}")
    expect(note_link).to_have_attribute("href", f"{GITHUB}/releases/tag/v{CURRENT}")
    assert notes.locator("li").count() == 4

    def geometry():
        panels = [page.locator(selector).bounding_box()
                  for selector in (".update-controls", ".update-notes", "#update-enabled",
                                   "#update-installed", "#update-mode", "#update-check", "#update-last")]
        left, right, *controls = panels
        assert all(abs(rect["x"] - left["x"]) <= 1 for rect in controls), panels
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        return left, right

    left, right = geometry()
    assert left["x"] + left["width"] < right["x"] and abs(left["y"] - right["y"]) <= 1
    light = page.locator(".update-notes").evaluate("el => getComputedStyle(el).backgroundColor")
    if output:
        page.locator(".update-card").screenshot(path=output / "updates-desktop-light.png")

    state["changelog"]["body"] = ""
    button.press("Enter")
    expect(note_status).to_have_text("К этому релизу нет заметок.")
    assert notes.locator("li").count() == 0

    # Failed notes alone must not hide a verified update; stale text for
    # a different tag must not leak into the current panel.
    state.update(latest=NEW, reason="ready", can_install=True)
    state["changelog"]["body"] = NOTES  # URL/version still points to CURRENT.
    button.click()
    expect(note_version).to_have_text(f"Доступный релиз · v{NEW}")
    expect(note_status).to_contain_text("Не удалось загрузить заметки")
    expect(page.locator("#update-install")).to_be_visible()
    assert notes.locator("li").count() == 0

    checkbox = page.locator("#update-enabled")
    state.update(enabled=False, latest=None, reason="disabled", can_install=False, changelog=None)
    checkbox.uncheck()
    expect(note_status).to_have_text("Чтобы загрузить заметки, включите проверки релизов.")
    expect(button).to_be_disabled()
    state.update(enabled=True, latest=NEW, reason="check_failed",
                 error="GitHub fixture unavailable", can_install=False)
    state["changelog"] = {"version": NEW, "body": NOTES, "cached": True}
    checkbox.check()
    expect(note_status).to_have_text("Показана сохранённая копия заметок.")
    expect(page.locator("#update-install")).to_be_hidden()
    expect(notes.get_by_role("heading", name="Fixture changes")).to_be_visible()

    # A browser disconnect likewise keeps the already rendered copy.
    disconnected = True
    page.evaluate("window.dispatchEvent(new HashChangeEvent('hashchange'))")
    expect(page.locator("#update-message")).to_contain_text("Ожидаем подключения к сервису.")
    expect(notes.get_by_role("heading", name="Fixture changes")).to_be_visible()
    expect(note_status).to_have_text("Показана сохранённая копия заметок.")

    # Switch language (without a reload), dark theme, and to a narrow screen.
    page.locator('#language-switch label[lang="en"]').click()
    expect(note_status).to_have_text("Showing saved release notes.")
    expect(note_link).to_have_text("GitHub release")
    expect(note_version).to_have_text(f"Available release · v{NEW}")
    page.locator('#theme-switch label:has(input[value=dark])').click()
    expect(page.locator("html")).to_have_attribute("data-theme", "dark")
    assert page.locator(".update-notes").evaluate("el => getComputedStyle(el).backgroundColor") != light
    page.set_viewport_size({"width": 390, "height": 844})
    sidebar = page.locator("#sidebar")
    deadline = time.monotonic() + 3
    while sidebar.evaluate("el => el.getBoundingClientRect().right") > 1:
        assert time.monotonic() < deadline, "mobile sidebar did not close"
        time.sleep(.025)
    for selector in ("#update-heading", "#update-enabled"):
        assert page.locator(selector).evaluate("""el => {
            el.scrollIntoView({block: 'center'});
            const r = el.getBoundingClientRect();
            return el.contains(document.elementFromPoint(r.x + 2, r.y + r.height / 2));
        }"""), f"mobile sidebar obstructs {selector}"
    left, right = geometry()
    assert abs(left["x"] - right["x"]) <= 1 and right["y"] > left["y"] + left["height"]
    if output:
        page.locator(".update-card").screenshot(path=output / "updates-mobile-dark.png")
    assert not errors, errors
    assert not offsite, offsite
    context.close()


def run(binary, output):
    with tempfile.TemporaryDirectory(prefix="kaponir-release-notes-") as home:
        app = Proxy(str(binary), home, f"http://127.0.0.1:{free_port()}")
        (Path(home) / "community-update-settings.json").write_text(json.dumps({
            "mode": "manual", "latest": NEW, "last_success": 1796680000,
            "changelog": {"version": NEW, "body": NOTES},
        }))
        try:
            app.start()
            snapshot = app.call(UPDATES).json()
            assert snapshot["changelog"] == {"version": NEW, "body": NOTES, "cached": True}
            assert not snapshot["can_install"], snapshot
            if output:
                output.mkdir(parents=True, exist_ok=True)
            with sync_playwright() as pw:
                browser = pw.chromium.launch(executable_path=shutil.which("chromium"), args=["--no-sandbox"])
                try:
                    verify_browser(app, browser, output)
                finally:
                    browser.close()
        finally:
            app.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    run(args.binary.resolve(), args.output)
    print("Community release notes: passed cached/current/available/empty/offline and light/desktop + dark/mobile.")
