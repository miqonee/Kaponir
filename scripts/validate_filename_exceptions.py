#!/usr/bin/env python3
"""Exercise the saved filename exception card against a stock Community binary."""
import argparse
from pathlib import Path
import shutil

from playwright.sync_api import expect, sync_playwright
from test_ocr_proxy import TOKEN, free_port, proxy


def run(binary):
    with proxy(binary, f"http://127.0.0.1:{free_port()}") as app, sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=shutil.which("chromium"), args=["--no-sandbox"])
        page = browser.new_page(viewport={"width": 390, "height": 850})
        page.add_init_script(f'localStorage.setItem("kaponir-language", "ru");'
                             f'sessionStorage.setItem("kaponir-token", "{TOKEN}");')
        path = "/srv/zyxwidget.js"
        key = "public/filename-extensions-v1"
        card = page.locator(f'[data-key="{key}"]')

        def masked(text):
            result = app.call("/api/v1/ui/mask", {"text": text})
            assert result.status == 200, result.json()
            return result.json()["text"]

        def flip(control, value):
            with page.expect_response(lambda r: r.url.endswith("/rule-packs") and r.request.method == "PUT") as resp:
                control.press("Space")
            assert resp.value.ok
            expect(control).to_be_enabled()
            if control.get_attribute("role") == "switch":
                expect(control).to_have_attribute("aria-checked", str(value).lower())
            else:
                (expect(control).to_be_checked if value else expect(control).not_to_be_checked)()
            expect(control).to_be_focused()

        try:
            page.goto(app.url + "/ui/#rules")
            page.get_by_role("button", name="Пакеты правил").click()
            switch = card.get_by_role("switch", name="Расширения файлов")
            expect(switch).to_have_attribute("aria-checked", "false")
            assert masked(path) != path
            card.locator("summary").press("Enter")
            expect(card.get_by_role("group", name="Форматы файлов")).to_be_visible()
            total = card.get_by_role("checkbox").count()
            expect(card.locator(".pack-count")).to_have_text(f"{total} из {total}")
            for name in (".js", ".php", ".css", ".md", ".sh"):
                expect(card.get_by_role("checkbox", name=name, exact=True)).to_be_checked()
            js = card.get_by_role("checkbox", name=".js", exact=True)
            flip(switch, True)
            assert masked(path) == path
            flip(js, False)
            expect(card.locator(".pack-count")).to_have_text(f"{total - 1} из {total}")
            assert masked(path) != path
            expect(card.locator("details")).to_have_attribute("open", "")
            assert page.evaluate("document.documentElement.scrollWidth <= window.innerWidth")

            app.stop()
            app.start()
            page.reload()
            expect(switch).to_have_attribute("aria-checked", "true")
            expect(card.locator(".pack-count")).to_have_text(f"{total - 1} из {total}")
            card.locator("summary").press("Enter")
            expect(js).not_to_be_checked()
            assert masked(path) != path
            assert masked("/srv/zyxwidget.sh") == "/srv/zyxwidget.sh"
            flip(switch, False)
            assert masked("/srv/zyxwidget.sh") != "/srv/zyxwidget.sh"
        finally:
            browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    run(str(parser.parse_args().binary.resolve()))
    print("Filename exception controls, masking, and restart persistence passed.")
