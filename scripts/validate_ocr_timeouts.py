#!/usr/bin/env python3
"""Exercise fresh and upgraded OCR settings in a real browser against the stock binary."""
import argparse
from pathlib import Path
import shutil

from playwright.sync_api import expect, sync_playwright
from test_ocr_proxy import free_port, proxy, TOKEN


def run(binary):
    with proxy(binary, f"http://127.0.0.1:{free_port()}",
               env={"KAPONIR_OCR_PYTHON": "/nonexistent-fixture-ocr"}) as app, sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=shutil.which("chromium"), args=["--no-sandbox"])
        try:
            # Independent server state per phase: the second is an actual v1 settings payload.
            for lang, width, legacy in [("en", 390, False), ("ru", 1366, True)]:
                if legacy:
                    old = app.settings()["settings"]
                    del old["photo_timeout_ms"], old["pdf_timeout_ms"]
                    old["timeout_ms"] = 31_500
                    assert app.call("/api/v1/ui/ocr/settings", old, "PUT").status == 200
                context = browser.new_context(viewport={"width":width, "height":850})
                try:
                    page = context.new_page()
                    errors = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    page.add_init_script(f'localStorage.setItem("kaponir-language","{lang}");')
                    page.goto(app.url + "/ui/#ocr")
                    auth = page.locator("#auth-form")
                    help_label = "Забыли токен?" if legacy else "Forgot the token?"
                    help_toggle = auth.locator("summary").filter(has_text=help_label)
                    expect(help_toggle).to_be_visible()
                    help_toggle.press("Enter")
                    expect(auth.locator(".auth-help")).to_have_attribute("open", "")
                    expect(auth.locator(".auth-help")).to_contain_text(
                        "docker compose exec kaponir cat /data/compose-api-token"
                    )
                    expect(auth.locator(".auth-help")).to_contain_text(
                        "~/.local/share/kaponir-community/.env"
                    )
                    expect(auth.locator(".auth-help")).to_contain_text(
                        "токен создан автоматически" if legacy else "automatically generated token"
                    )
                    expect(auth.locator(".auth-help")).not_to_contain_text(TOKEN)
                    assert page.evaluate("(el) => el.scrollWidth <= el.clientWidth", auth.element_handle())
                    auth.locator("#auth-token").fill(TOKEN)
                    auth.locator("button[type=submit]").click()
                    expect(auth).to_be_hidden()
                    opts = page.locator("#ocr-options summary")
                    expect(page.locator("#ocr-photo-seconds")).not_to_have_value("")
                    expect(opts).to_be_visible()
                    opts.press("Enter")
                    expect(page.locator("#ocr-options")).to_have_attribute("open", "")
                    photo = page.get_by_role("spinbutton", name="На одно фото, с" if legacy else "Per photo, s")
                    pdf = page.get_by_role("spinbutton", name="На весь PDF, с" if legacy else "Per complete PDF, s")
                    save = page.locator("#ocr-save")
                    migrate = page.locator("#ocr-use-file-timeouts")
                    if legacy:
                        expect(photo).to_have_value("31.5")
                        expect(pdf).to_have_value("60")
                        expect(photo).to_be_disabled()
                        expect(migrate).to_be_visible()
                        # Saving another field must not silently opt the owner into longer batch budgets.
                        page.locator("#ocr-settings input[name=max_mib]").fill("17")
                        with page.expect_response(lambda r: r.url.endswith("/ocr/settings") and r.request.method == "PUT") as result:
                            save.click()
                        assert result.value.json()["settings"]["timeout_ms"] == 31_500
                        migrate.press("Space")
                    else:
                        expect(photo).to_have_value("20")
                        expect(pdf).to_have_value("40")
                        expect(migrate).to_be_hidden()
                    expect(photo).to_be_enabled()
                    photo.fill("0.1")
                    expect(save).to_be_disabled()
                    photo.fill("2.75")
                    pdf.fill("80")
                    with page.expect_response(lambda r: r.url.endswith("/ocr/settings") and r.request.method == "PUT") as result:
                        save.press("Enter")
                    settings = result.value.json()["settings"]
                    assert settings["photo_timeout_ms"] == 2750 and settings["pdf_timeout_ms"] == 80_000
                    assert "timeout_ms" not in settings
                    page.reload()
                    expect(page.locator("#ocr-photo-seconds")).not_to_have_value("")
                    expect(opts).to_be_visible()
                    if page.locator("#ocr-options").get_attribute("open") is None:
                        opts.press("Enter")
                    expect(photo).to_have_value("2.75")
                    expect(pdf).to_have_value("80")
                    expect(migrate).to_be_hidden()
                    assert page.evaluate("document.documentElement.scrollWidth <= window.innerWidth")
                    assert not errors, errors
                finally:
                    context.close()
        finally:
            browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    run(str(parser.parse_args().binary.resolve()))
    print("Browser OCR timeout settings: passed in English/mobile and Russian/desktop.")
