#!/usr/bin/env python3
"""Готовит шрифты окна из файлов Google Fonts (github.com/google/fonts, OFL).

    python3 tools/fonts/make_fonts.py ПАПКА_С_ИСХОДНИКАМИ crates/polka/ui/fonts

В папке с исходниками ждёт RobotoFlex.ttf (вариативный, ofl/robotoflex),
Unbounded.ttf (вариативный, ofl/unbounded) и OpenSans.ttf (вариативный, ofl/opensans). PT Serif и PT Mono кладутся в
репозиторий как есть: у них зарезервированы имена, менять файлы нельзя.

Slint не умеет выбирать ширину шрифта, поэтому из Roboto Flex делаются два
среза с переменным только весом: обычная ширина под именем «Roboto Flex» и
ширина 151 под именем «Polka Flex Wide» для крупных заголовков. Набор символов
урезается до латиницы, кириллицы и знаков препинания. Нужен fontTools.
"""
import sys
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

UNICODES = "0000-024F,0300-036F,0400-04FF,2000-206F,20AC,20BD,2116,2190-2193,2212,2600-26FF"


def rename(font, family):
    names = font["name"]
    for rec in list(names.names):
        if rec.nameID in (1, 4, 16):
            names.setName(family, rec.nameID, rec.platformID, rec.platEncID, rec.langID)
        elif rec.nameID == 6:
            names.setName(family.replace(" ", ""), rec.nameID, rec.platformID, rec.platEncID, rec.langID)


def subset_file(src, dst):
    # Шрифт после instancer надо перечитать целиком, иначе subset падает на ленивых таблицах.
    font = TTFont(src, lazy=False)
    opts = subset.Options()
    opts.layout_features = ["*"]
    opts.name_IDs = ["*"]
    opts.name_languages = ["*"]
    opts.notdef_outline = True
    sub = subset.Subsetter(opts)
    sub.populate(unicodes=subset.parse_unicodes(UNICODES))
    sub.subset(font)
    font.save(dst)


def main():
    src, dst = Path(sys.argv[1]), Path(sys.argv[2])
    tmp = dst / "_tmp.ttf"
    for out, family, wdth, opsz in [("RobotoFlex.ttf", "Roboto Flex", 100, 14), ("PolkaFlexWide.ttf", "Polka Flex Wide", 151, 72)]:
        font = TTFont(src / "RobotoFlex.ttf", lazy=False)
        font = instancer.instantiateVariableFont(font, {"wdth": wdth, "opsz": opsz, "GRAD": 0, "slnt": 0})
        rename(font, family)
        font.save(tmp)
        subset_file(tmp, dst / out)
    tmp.unlink()
    subset_file(src / "Unbounded.ttf", dst / "Unbounded.ttf")
    # Open Sans (ofl/opensans) для оформления «Сайт»: обычная ширина, вес переменный.
    font = TTFont(src / "OpenSans.ttf", lazy=False)
    font = instancer.instantiateVariableFont(font, {"wdth": 100})
    font.save(tmp)
    subset_file(tmp, dst / "OpenSans.ttf")
    tmp.unlink()


if __name__ == "__main__":
    main()
