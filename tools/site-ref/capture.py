"""Снимает эталон сайта MangaLib для оформления «Сайт»: главная, каталог и
новости в светлой и тёмной схеме, 1280×840 и всю страницу.

    nice -n 19 python3 -I tools/site-ref/capture.py ~/.cache/polka-site-ref

Нужны Python Playwright и системный Chromium (/usr/bin/chromium). Снимки
кладутся вне репозитория: на них чужие обложки и логотип сайта. Зеркало
mangalib.org, потому что mangalib.me из части регионов отвечает ошибкой 1020.
Страницу тайтла гостю сайт закрывает предупреждением 18+, её размеры сняты
из разметки и записаны в docs/tasks/14-theme-site.md.
"""
import sys
from playwright.sync_api import sync_playwright

out = sys.argv[1]
HIDE = ".bu1_v, [class*=toast] {display:none!important}"
with sync_playwright() as pw:
    b = pw.chromium.launch(executable_path="/usr/bin/chromium", headless=True)
    for scheme in ("light", "dark"):
        ctx = b.new_context(viewport={"width": 1280, "height": 840}, color_scheme=scheme)
        p = ctx.new_page()
        for name, url in [
            ("home", "https://mangalib.org/ru"),
            ("catalog", "https://mangalib.org/ru/catalog"),
            ("news", "https://mangalib.org/ru/news"),
        ]:
            try:
                p.goto(url, wait_until="networkidle", timeout=60000)
            except Exception as e:
                print(name, "goto", str(e)[:60])
            p.add_style_tag(content=HIDE)
            p.wait_for_timeout(2000)
            p.screenshot(path=f"{out}/{scheme}-{name}.png")
            p.screenshot(path=f"{out}/{scheme}-{name}-full.png", full_page=True)
            print(scheme, name)
        ctx.close()
    b.close()
