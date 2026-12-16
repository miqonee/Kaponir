"""Check the shared routing editor against a real Community proxy and loopback models."""

import os
import shutil
import unittest
from pathlib import Path

import test_proxy


@unittest.skipUnless(os.getenv("KAPONIR_TEST_BINARY"), "requires a Community binary")
class DocumentEditor(unittest.TestCase):
    def test_model_scope(self):
        from playwright.sync_api import expect, sync_playwright

        gateway = test_proxy.Gateway("test_capacity")
        self.addCleanup(gateway.doCleanups)
        gateway.setUp()
        gateway.p.stop()
        gateway.p.env.pop("KAPONIR_DOCUMENT_POLICY")
        gateway.p.env.pop("KAPONIR_DOCUMENT_JOBS")
        gateway.p.start()
        gateway.server.probe = True
        errors = []
        with sync_playwright() as pw:
            browser = pw.chromium.launch(
                executable_path=os.getenv("CHROMIUM", shutil.which("chromium"))
            )
            page = browser.new_page(
                locale="ru", viewport={"width": 1370, "height": 1180}
            )
            page.on("pageerror", lambda err: errors.append(str(err)))
            page.goto(gateway.p.url + "/ui/#documents")
            page.locator("#auth-token").fill(test_proxy.fixture.TOKEN)
            page.locator("#auth-form button[type=submit]").click()
            editor = page.locator(".kd-editor")
            expect(editor).to_be_visible()
            editor.get_by_text("Как Auto выбирает способ").click()
            expect(editor.locator("details")).to_contain_text("Excel с формулами")
            editor.get_by_role("combobox", name="Режим").select_option("auto")
            split = editor.get_by_label("Обрабатывать по частям")
            expect(split).not_to_be_checked()
            split.check()
            expect(editor.get_by_label("Размер файла")).to_have_value("25")
            editor.get_by_label("Запросов на файл").fill("256")
            editor.get_by_text("Добавить маршрут").click()
            editor.get_by_label("Модель", exact=True).fill("fixture-chat")
            scope = editor.get_by_label("Все модели подключения")
            scope.check()
            editor.get_by_text("Загрузить модели").click()
            batch = editor.get_by_role("button", name="Проверить все модели (2)")
            expect(batch).to_be_disabled()
            save = editor.get_by_text("Сохранить настройки")
            save.click()
            expect(batch).to_be_enabled()
            self.assertFalse(gateway.server.received)
            self.assertNotIn(
                test_proxy.fixture.TOKEN, str(gateway.server.catalog_headers)
            )
            dialogs = []

            def confirm(dialog):
                dialogs.append(dialog.message)
                if len(dialogs) == 1:
                    dialog.dismiss()
                else:
                    dialog.accept()

            page.on("dialog", confirm)
            batch.click()
            expect(batch).to_be_enabled()
            self.assertIn("до 8", dialogs[0])
            self.assertFalse(gateway.server.received)
            batch.click()
            expect(editor.get_by_text("Подтверждено 4 / 4")).to_be_visible(
                timeout=60000
            )
            self.assertEqual(
                [body["model"] for body, _ in gateway.server.received],
                ["fixture-chat"] * 4 + ["second"] * 4,
            )
            picker = editor.get_by_label("Результаты по модели")
            picker.select_option("second")
            expect(editor.locator(".kd-proof.kd-ok")).to_have_count(2)
            expect(save).to_be_disabled()
            picker.select_option("")
            manual = editor.get_by_label("ID модели для проверки", exact=True)
            manual.fill("just-added")
            expect(editor.locator(".kd-proof.kd-ok")).to_have_count(0)
            expect(save).to_be_disabled()
            picker.select_option("fixture-chat")
            page.reload()
            expect(scope).to_be_checked()
            expect(split).to_be_checked()
            expect(editor.get_by_label("Запросов на файл")).to_have_value("256")
            expect(editor.locator(".kd-proof.kd-ok")).to_have_count(2)
            picker.select_option("second")
            editor.get_by_text("Загрузить модели").click()
            expect(batch).to_be_enabled()
            editor.get_by_text("Как Auto выбирает способ").click()
            for width in (1370, 768, 390, 320):
                page.set_viewport_size(
                    {"width": width, "height": 1640 if width >= 1000 else 1000}
                )
                self.assertTrue(
                    page.evaluate("document.body.scrollWidth <= innerWidth"), width
                )
                if folder := os.getenv("KAPONIR_DOCUMENT_SCREENSHOTS"):
                    page.evaluate("window.scrollTo(0,0)")
                    page.screenshot(
                        path=Path(folder) / f"community-{width}.png", full_page=True
                    )
            scope.uncheck()
            expect(editor.get_by_label("Модель", exact=True)).to_have_value("second")
            save.click()
            expect(editor.get_by_text("Настройки сохранены")).to_be_visible()
            expect(editor.locator(".kd-proof.kd-ok")).to_have_count(2)
            self.assertFalse(errors)
            browser.close()


if __name__ == "__main__":
    unittest.main()
