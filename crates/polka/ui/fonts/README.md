# Шрифты окна

Все шрифты взяты из [Google Fonts](https://github.com/google/fonts) и
распространяются по SIL Open Font License 1.1. Текст лицензии лежит рядом,
отдельно для каждого семейства (`OFL-*.txt`).

| Файл | Семейство | Откуда | Изменения |
|---|---|---|---|
| `RobotoFlex.ttf` | Roboto Flex | `ofl/robotoflex` | срез ширины 100, вес переменный, урезан набор символов |
| `PolkaFlexWide.ttf` | Polka Flex Wide | `ofl/robotoflex` | срез ширины 151, вес переменный, урезан набор символов, другое имя |
| `Unbounded.ttf` | Unbounded | `ofl/unbounded` | урезан набор символов |
| `PTSerif-Regular.ttf`, `PTSerif-Bold.ttf`, `PTSerif-Italic.ttf` | PT Serif | `ofl/ptserif` | без изменений |
| `PTMono.ttf` | PT Mono | `ofl/ptmono` | без изменений |
| `OpenSans.ttf` | Open Sans | `ofl/opensans` | срез ширины 100, вес переменный, урезан набор символов |

Срезы делает `tools/fonts/make_fonts.py`. PT Serif и PT Mono не меняются: у
ParaType зарезервированы имена, и изменённый файл пришлось бы переименовать.
