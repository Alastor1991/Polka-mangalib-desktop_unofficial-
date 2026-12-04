# Поддельный API для проверки окна

`mock_api.py` отвечает на запросы Полки данными из `crates/libsocial/tests/fixtures`
и придуманными ответами для разделов, у которых фикстур нет (обложки, статистика,
связанные, похожие, персонажи, отзывы, подписки). Картинки он рисует сам: цветные
градиенты нужного размера. Пишущие запросы (POST, PUT, DELETE) ничего не меняют и
отвечают правдоподобно: так можно проверить, что кнопка шлёт нужный запрос, не трогая
настоящий сайт и настоящий аккаунт.

```sh
python3 tools/mock-api/mock_api.py 8765 crates/libsocial/tests/fixtures &
POLKA_MOCK_LOG=/tmp/mock.log python3 tools/mock-api/mock_api.py 8765 crates/libsocial/tests/fixtures &  # с журналом запросов
cargo build -p polka
tools/mock-api/shot.sh catalog ""                                  # каталог гостем
tools/mock-api/shot.sh title "click:733:35" auth POLKA_DEV_OPEN=mangalib:7965--x  # тайтл, вкладка «О тайтле», с входом
```

`shot.sh` запускает окно в `xvfb-run`, выполняет действия (`click:X:Y`, `type:text`,
имена клавиш) и сохраняет снимок в `target/shots/`. Режим `auth` подкладывает
поддельный токен: мок считает пользователя вошедшим (`tester`, id 101).

Отладочные переменные окна: `POLKA_DEV_TAB=library|downloads|settings` открывает
раздел, `POLKA_DEV_OPEN=сайт:slug[:N]` открывает тайтл и, если задан номер, N-ю главу.

Новый экран проверяется так же: добавьте в `mock_api.py` ответ для его запросов
(лучше из фикстуры, если она есть), запустите окно и посмотрите снимок.
