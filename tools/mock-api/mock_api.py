"""Поддельный API lib.social из тестовых фикстур: для снимков окна без сети.

python3 mock_api.py PORT FIXTURES_DIR
"""
import http.server, json, re, sys, os, struct, zlib, random
from datetime import datetime, timedelta, timezone
from urllib.parse import urlsplit, parse_qsl

PORT = int(sys.argv[1])
FIX = sys.argv[2]
BASE = f"http://127.0.0.1:{PORT}"
LOG = open(os.environ.get("POLKA_MOCK_LOG", os.devnull), "a")


def png(w, h, seed):
    rnd = random.Random(seed)
    c1 = [rnd.randrange(40, 220) for _ in range(3)]
    c2 = [rnd.randrange(40, 220) for _ in range(3)]
    rows = []
    for y in range(h):
        t = y / max(1, h - 1)
        px = bytes(int(c1[i] * (1 - t) + c2[i] * t) for i in range(3))
        rows.append(b"\x00" + px * w)
    raw = b"".join(rows)
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")


def load(name):
    with open(os.path.join(FIX, name)) as f:
        text = f.read()
    # Картинки и серверы страниц ведут сюда же.
    text = re.sub(r'https://[a-z0-9.-]+\.(?:org|info|me|com|ru|io|net|link|club)', BASE + "/img", text)
    return text


ROUTES = [
    (r"^/api/manga/[^/]*ranobe[^/]*/chapters", "ranobe_chapters.json"),
    (r"^/api/manga/[^/]*ranobe[^/]*/chapter\b", "ranobe_chapter_html.json"),
    (r"^/api/constants", "constants.json"),
    (r"^/api/(manga|book|anime)/[^/]+/chapters", "chapters.json"),
    (r"^/api/(manga|book)/[^/]+/chapter\b", "pages.json"),
    (r"^/api/anime/episodes", "episodes.json"),
    (r"^/api/(manga|book|anime)/[^/?]+\?", "details_full.json"),
    (r"^/api/(manga|book|anime)/[^/?]+$", "details_full.json"),
    (r"^/api/(manga|book|anime)", "catalog_manga.json"),
]


def media(i, name, kind="Манга", site=1):
    return {"id": 500 + i, "name": name, "rus_name": name, "slug": f"t{i}", "slug_url": f"{500+i}--t{i}", "site": site,
            "cover": {"thumbnail": f"{BASE}/img/rel{i}.jpg", "default": f"{BASE}/img/rel{i}.jpg"},
            "type": {"id": 1, "label": kind}}


def relations():
    return [{"order": 1, "related_type": {"id": "sequel", "label": "Продолжение"}, "media": media(1, "Вторая часть")},
            {"order": 2, "related_type": {"id": "adaptation", "label": "Адаптация"}, "media": media(2, "Аниме-версия", "TV сериал", 5)},
            {"order": 3, "related_type": {"id": "spin_off", "label": "Спин-офф"}, "media": media(3, "Будни второстепенного героя")}]


def notification_data():
    rows = [n for n in json.loads(load("account_notifications.json"))["data"] if "id" in n]
    counts = json.loads(load("account_notification_count.json"))["data"]["unread"].copy()
    now = datetime.now(timezone.utc)
    for row, age in zip(rows, (2, 26, 72, 216)):
        row["created_at"] = (now - timedelta(hours=age)).strftime("%Y-%m-%dT%H:%M:%SZ")
    for row in rows:
        tab = row["category"]
        row["is_read"] = counts[tab] == 0
        if not row["is_read"]:
            counts[tab] -= 1
    return rows


def inbox_request(method, url, body, logged_in):
    parts = urlsplit(url)
    path = parts.path.rstrip("/")
    prefs = "/api/user/settings/notifications"
    if not (path == "/api/notifications" or path.startswith("/api/notifications/")
            or path in (prefs, "/api/messenger/threads")):
        return None
    if not logged_in:
        return 401, {}
    if method == "GET":
        if path == prefs:
            return 200, {"data": NOTIFICATION_SETTINGS.copy()}
        if path == "/api/messenger/threads":
            return 200, json.loads(load("account_threads.json"))
        if path == "/api/notifications/count":
            tabs = json.loads(load("account_notification_count.json"))["data"]["unread"]
            counts = {key: dict.fromkeys(tabs, 0) for key in ("unread", "read", "all")}
            for row in NOTIFICATIONS:
                for key in ("all", "read" if row["is_read"] else "unread"):
                    counts[key]["all"] += 1
                    counts[key][row["category"]] += 1
            return 200, {"data": counts}
        if path == "/api/notifications":
            query = dict(parse_qsl(parts.query))
            if not all(key in query for key in ("notification_type", "read_type", "sort_type")):
                return 422, {}
            rows = [dict(n) for n in NOTIFICATIONS
                    if query["notification_type"] in ("all", n["category"])
                    and query["read_type"] in ("all", "read" if n["is_read"] else "unread")]
            page = max(1, int(query.get("page", 1)))
            return 200, {"data": rows[(page - 1) * 2:page * 2],
                         "meta": {"current_page": page, "last_page": max(1, (len(rows) + 1) // 2)}}
    if method in ("PUT", "POST"):
        if path == prefs:
            NOTIFICATION_SETTINGS.update(body)
            return 200, {"data": None}
        if path == "/api/notifications/bulk":
            for n in NOTIFICATIONS:
                if body.get("notification_type") in ("all", n["category"]):
                    n["is_read"] = True
            return 200, {"data": None}
        for n in NOTIFICATIONS:
            if path == f"/api/notifications/{n['id']}":
                n["is_read"] = True
                return 200, {"data": None}
    return 404, {}


def news_items():
    return json.loads(load("feeds_news_list.json"))["data"]


def home_blocks(site):
    home = json.loads(load("feeds_home.json"))["data"]
    home["news"] = news_items()
    home["reviews"][0]["user"] = {"id": 101, "username": "tester"}
    if site == 5:
        anime = json.loads(load("feeds_latest_anime.json"))["data"]
        home["popular"] = home["latest_updates"] = anime
        home["currently_views"]["items"] = {
            str(21 + i): [{"views": 120 + i, "media": anime[0]}] for i in range(3)
        }
    else:
        home["popular"].extend(t for t in json.loads(load("catalog_manga.json"))["data"] if "id" in t)
        home["popular"].extend(media(20 + i, name) for i, name in enumerate(
            ("Лунный сад", "Остров", "После дождя", "Белая птица", "Первый снег")))
    # Относительные пути в сокращённых фикстурах заменяем адресами мока.
    for key in ("popular", "newest", "latest_updates"):
        for title in home[key]:
            title["cover"] = {"thumbnail": f"{BASE}/img/cover{title['id']}.png"}
    for group in home["currently_views"]["items"].values():
        for entry in group:
            title = entry["media"]
            title["cover"] = {"thumbnail": f"{BASE}/img/cover{title['id']}.png"}
    return home


def search_titles(site):
    if site in (1, 5):
        return json.loads(load("asearch.json" if site == 5 else "search.json"))["data"]
    kind = "Ранобэ" if site == 3 else "Манга"
    return [dict(media(80 + site, f"Берсерк. История {site}", kind, site), eng_name="Berserk")]


def entity_cards(path):
    title = json.loads(load("details_full.json"))["data"]
    if path == "people":
        items = json.loads(load("search_people.json"))["data"] + title["authors"]
    elif path == "character":
        items = json.loads(load("search_characters.json"))["data"] + extras_get("/api/character?media_id=7965")
    elif path == "teams":
        items = title["teams"]
    elif path == "publisher":
        items = title["publisher"]
    else:
        items = [{"id": 601, "name": "Берсерк", "slug_url": "601--berserk", "model": "franchise"}]
    for item in items:
        ident = item["id"]
        item["cover"] = {"default": f"{BASE}/img/entity-{ident}.png"}
        item.setdefault("titles_count_details", {"1": 4, "5": 2})
        item.setdefault("stats", [{"tag": "titles", "value": 6, "label": "Тайтлов"},
                                  {"tag": "subscribes", "value": 12, "label": "Подписчиков"}])
        item.pop("subscription", None)
        if path == "teams":
            item.update(website=BASE, vk=BASE + "/vk", discord=BASE + "/discord",
                        description="Переводим мангу и выпускаем главы по выходным.")
    return items


def search_page(items, query):
    needle = query.get("q", "").strip().casefold()
    fields = ("name", "rus_name", "eng_name", "alt_name", "slug_url", "username")
    items = [item for item in items if any(needle in (item.get(k) or "").casefold() for k in fields)]
    page = max(1, int(query.get("page", 1)))
    size = 4
    return {"data": items[(page - 1) * size:page * size],
            "meta": {"current_page": page, "last_page": max(1, (len(items) + size - 1) // size)}}


def search_get(url, site, logged_in):
    parts = urlsplit(url)
    path = parts.path.rstrip("/")
    query = dict(parse_qsl(parts.query))
    if path in ("/api/manga", "/api/anime") and ("q" in query or "target_id" in query):
        items = search_titles(site)
        if "target_id" in query:
            kind = query.get("target_model")
            cards = entity_cards("teams" if kind == "team" else kind)
            card = next((c for c in cards if c["model"] == kind and str(c["id"]) == query["target_id"]), {})
            items = items[:card.get("titles_count_details", {}).get(str(site), 0)]
        return 200, search_page(items, query)
    if path == "/api/user":
        return 200, search_page(json.loads(load("search_users_points.json"))["data"], query)
    if re.fullmatch(r"/api/teams/\d+/users", path):
        users = json.loads(load("search_users_points.json"))["data"]
        return 200, {"data": [{"user": u, "roles_string": role}
                              for u, role in zip(users, ("Переводчик", "Редактор"))]}
    match = re.fullmatch(r"/api/(people|character|teams|publisher|franchise)(?:/([^/]+))?", path)
    if not match or "media_id" in query:
        return None
    kind, slug = match.groups()
    items = entity_cards(kind)
    if slug is None:
        sort = query.get("sort_by", "name")
        tags = {"subscribes_count": "subscribes", "titles_count": "titles", "likes_count": "likes"}
        def key(card):
            if sort not in tags:
                return card["name"].casefold()
            return next((s["value"] for s in card["stats"] if s["tag"] == tags[sort]), 0)
        items.sort(key=key, reverse=query.get("sort_type") == "desc")
        return 200, search_page(items, query)
    for card in items:
        if logged_in and (card["slug_url"] == slug or (kind != "teams" and str(card["id"]) == slug)):
            key = (card["model"], card["id"])
            card["subscription"] = {"is_subscribed": key in STARS, "source_type": key[0], "source_id": key[1]}
            if kind == "teams" and query.get("fields[]") == "ignored_by_user":
                card["ignored_by_user"] = card["id"] in HIDDEN_TEAMS
            return 200, {"data": card}
    return 404, {}


def feed_get(url, site, logged_in):
    parts = urlsplit(url)
    path = parts.path.rstrip("/")
    query = dict(parse_qsl(parts.query))
    if path == "/api":
        home = home_blocks(site)
        home["visited_news"] = sorted(VISITED.get(site, ())) if logged_in else []
        return {"data": home}
    if path == "/api/news":
        items = news_items()
    elif path.startswith("/api/news/"):
        for item in news_items():
            if path.rsplit("/", 1)[1] == item["slug_url"]:
                article = json.loads(load("feeds_news_article.json"))["data"]
                article.update(item)
                return {"data": article}
        return None
    elif path in ("/api/latest-updates", "/api/user-latest-updates"):
        home = home_blocks(site)
        items = home["latest_updates"]
        if path == "/api/latest-updates":
            items = items + [t for t in home["popular"] if t.get("metadata", {}).get("last_item") and t["id"] != items[0]["id"]]
    elif path == "/api/media/hot-newest":
        items = home_blocks(site)["hot_newest"]
    elif path == "/api/media/top-views":
        groups = home_blocks(site)["currently_views"]
        if "popularity" not in query:
            return {"data": dict(groups, time_filter=query.get("time", "day"))}
        entries = groups["items"].get(query["popularity"], [])
        items = [dict(e["media"], **{"views_" + query.get("time", "day"): e["views"]}) for e in entries]
    elif re.fullmatch(r"/api/reviews/\d+", path):
        return next(({"data": r} for r in home_blocks(site)["reviews"]
                     if str(r["id"]) == path.rsplit("/", 1)[1]), None)
    else:
        return None
    page = max(1, int(query.get("page", "1")))
    # Одна запись на страницу, чтобы проверить подгрузку и конец списка.
    return {"data": items[page - 1:page], "meta": {"current_page": page, "last_page": max(len(items), 1)}}


def extras_get(path):
    """Разделы страницы тайтла, которых нет в фикстурах."""
    if re.search(r"^/api/(manga|anime)/[^/]+/covers", path):
        return [{"id": i, "info": f"Том {i}", "cover": {"thumbnail": f"{BASE}/img/cv{i}.jpg", "md": f"{BASE}/img/cv{i}.jpg", "orig": f"{BASE}/img/cv{i}page.jpg"}} for i in range(1, 6)]
    if re.search(r"^/api/(manga|anime)/[^/]+/stats", path):
        folders = [("Читаю", 5120, 41.0), ("В планах", 3900, 31.2), ("Брошено", 610, 4.9), ("Прочитано", 2240, 17.9), ("Любимые", 630, 5.0)]
        rates = [(str(10 - i), v, p) for i, (v, p) in enumerate([(4100, 52.0), (1900, 24.1), (900, 11.4), (400, 5.1), (200, 2.5), (150, 1.9), (80, 1.0), (60, 0.8), (40, 0.5), (55, 0.7)])]
        return {"bookmarks": {"count": 12500, "stats": [{"label": l, "value": v, "percent": p} for l, v, p in folders]},
                "rating": {"count": 7885, "stats": [{"label": l, "value": v, "percent": p} for l, v, p in rates]}}
    if re.search(r"^/api/(manga|anime)/[^/]+/relations", path):
        return relations()
    if re.search(r"^/api/(manga|anime)/[^/]+/similar", path):
        return [{"id": 70 + i, "similar": why, "media": media(10 + i, name), "votes": {"up": up, "down": down, "user": None}}
                for i, (name, why, up, down) in enumerate([("Похожая история", "по сюжету", 42, 3), ("Та же атмосфера", "по жанрам", 17, 1), ("Рисует тот же автор", "по рисовке", 9, 4), ("Ещё одна", "по жанрам", 2, 2)])]
    if re.search(r"^/api/(manga|anime)/[^/]+/subscriptions", path):
        return [{"team_id": 0}]
    if path.startswith("/api/character"):
        roles = [("Main", "Главный"), ("Supporting", "Второстепенный"), ("Background", "Фоновый")]
        out = []
        for i in range(8):
            r = roles[min(i // 3, 2)]
            out.append({"id": 900 + i, "slug": f"char{i}", "slug_url": f"{900+i}--char{i}", "model": "character",
                        "name": f"Character {i}", "rus_name": ["Сора", "Рику", "Кайри", "Микки", "Дональд", "Гуфи", "Акcель", "Наминэ"][i],
                        "cover": {"thumbnail": f"{BASE}/img/ch{i}.jpg", "default": f"{BASE}/img/ch{i}.jpg"},
                        "details": {"order": i, "position": {"id": r[0], "label": r[1]}}})
        return out
    if path.startswith("/api/reviews"):
        long = " ".join(["Сюжет развивается неторопливо, но каждая глава добавляет что-то важное к миру и героям."] * 14)
        def rv(i, title, ev, evl, score, text, user="reader", uid=200, kind=("short", "Отзыв")):
            return {"id": 300 + i, "title": title, "content": {"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": text}]}]},
                    "views": 100 + i, "comments_count": i * 2, "user": {"id": uid, "username": user},
                    "rating": [{"label": "Итоговая оценка", "value": score}], "type": {"id": kind[0], "label": kind[1]},
                    "evaluation": {"id": ev, "label": evl}, "status": {"id": "published", "label": "Опубликован"},
                    "votes": {"up": 10 - i, "down": i, "user": None}, "created_at": "2026-12-0%dT10:00:00.000000Z" % (i + 1)}
        return [rv(1, "Лучшее, что читал в этом году", "positive", "Положительный", 10, long, "mangafan", kind=("full", "Рецензия")),
                rv(2, "Неплохо, но затянуто", "neutral", "Нейтральный", 6, "Начало бодрое, середина провисает. Финал пока не понятен."),
                rv(3, "Мой отзыв", "negative", "Отрицательный", 4, "Не моё: слишком много флешбэков.", "tester", 101)]
    m = re.search(r"^/api/branches/(\d+)", path)
    if m:
        return json.loads(load("branches.json"))["data"]
    return None


class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send(self, code, body, ctype):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        LOG.write(self.path + "\n"); LOG.flush()
        if self.path.startswith(("/img", "/uploads/news/")):
            seed = self.path
            tall = "page" in self.path or re.search(r"/\d+\.(jpg|png|webp)", self.path)
            self.send(200, png(240, 340 if not tall else 600, seed), "image/png")
            return
        inbox = inbox_request("GET", self.path, {}, bool(self.headers.get("Authorization")))
        if inbox is not None:
            code, response = inbox
            self.send(code, json.dumps(response).encode(), "application/json")
            return
        if self.path.startswith("/api/auth/me"):
            self.send(200, json.dumps({"data": {"id": 101, "username": "tester", "avatar": None}}).encode(), "application/json")
            return
        if self.path.startswith("/api/bookmarks/folder/"):
            self.send(200, load("bookmark_folders.json").encode(), "application/json")
            return
        if self.path.startswith("/api/comments/subscription"):
            self.send(200, json.dumps({"data": {"notify": False}}).encode(), "application/json")
            return
        if self.path.startswith("/api/comments/sticky"):
            self.send(200, json.dumps({"data": []}).encode(), "application/json")
            return
        if urlsplit(self.path).path == "/api/comments/300000001":
            row = {"id": 300000001, "relation_type": "chapter", "relation_id": 4014248,
                   "comment": "<p>Спасибо за новую главу!</p>"}
            self.send(200, json.dumps({"data": {"root": [row], "replies": []}}).encode(), "application/json")
            return
        if self.path.startswith("/api/comments?") or self.path.startswith("/api/comments/?"):
            def c(i, parent=None, root=None, level=0, text="", up=3, down=0, user="reader"):
                return {"id": i, "root_id": root, "parent_comment": parent, "comment_level": level,
                        "comment": text, "created_at": "2026-12-03T10:%02d:00.000000Z" % (i % 60),
                        "updated_at": None, "relation_type": "manga", "relation_id": 7965,
                        "user": {"id": 100 + i, "username": user, "avatar": {"url": f"{BASE}/img/ava{i}.png"}},
                        "votes": {"up": up, "down": down, "user": None}}
            roots = [
                c(1, text="<p>Отличная глава! <strong>Наконец-то</strong> раскрыли прошлое героя.</p>", up=42, user="mangafan"),
                c(2, text="<p>Перевод местами кривой, но читать можно.</p><p>Спасибо команде!</p>", up=7, down=2, user="critic"),
                c(3, text="<p>Кто-нибудь знает, когда выйдет следующий том?</p>", up=1, user="newbie"),
            ]
            replies = [
                c(11, parent=1, root=1, level=1, text="<p>Согласен, ждал этого с первого тома.</p>", up=5, user="oldreader"),
                c(12, parent=11, root=1, level=2, text="<p>А я думал, это спойлер в аниме был.</p>", up=0, user="anime_only"),
                c(21, parent=2, root=2, level=1, text="<p>Где именно кривой? Напишите в теме перевода.</p>", up=3, user="translator"),
            ]
            self.send(200, json.dumps({"data": {"root": roots, "replies": replies}, "links": {"next": None}, "meta": {"current_page": 1, "last_page": 1}}).encode(), "application/json")
            return
        site = int(self.headers.get("Site-Id", 1))
        if self.path.startswith("/api/user-latest-updates") and not self.headers.get("Authorization"):
            self.send(401, b'{}', "application/json")
            return
        search = search_get(self.path, site, bool(self.headers.get("Authorization")))
        if search is not None:
            code, response = search
            self.send(code, json.dumps(response).encode(), "application/json")
            return
        feed = feed_get(self.path, site, bool(self.headers.get("Authorization")))
        if feed is not None:
            self.send(200, json.dumps(feed).encode(), "application/json")
            return
        if re.search(r"^/api/(manga|anime)/[^/]+/bookmark", self.path):
            # Тайтла нет в закладках.
            self.send(200, b'{"data": null}', "application/json")
            return
        data = extras_get(self.path)
        if data is not None:
            body = {"data": data}
            if self.path.startswith("/api/character") or self.path.startswith("/api/reviews"):
                body.update({"links": {"next": None}, "meta": {"current_page": 1, "last_page": 1, "has_next_page": False}})
            self.send(200, json.dumps(body).encode(), "application/json")
            return
        for pat, name in ROUTES:
            if re.search(pat, self.path):
                body = load(name)
                if name == "details_full.json":
                    slug = self.path.partition("?")[0].rsplit("/", 1)[-1]
                    home = home_blocks(site)
                    cards = [r["media"] for r in relations()] + search_titles(site)
                    for key in ("popular", "newest", "hot_newest", "latest_updates"):
                        cards.extend(home[key])
                    for group in home["currently_views"]["items"].values():
                        cards.extend(entry["media"] for entry in group)
                    for card in cards:
                        if slug == card["slug_url"]:
                            details = json.loads(body)["data"]
                            if slug != details["slug_url"]:
                                body = json.dumps({"data": dict(card, model="anime" if card["site"] == 5 else "manga")})
                            break
                if name == "catalog_manga.json":
                    data = json.loads(body)
                    items = data["data"]
                    out = []
                    for i in range(24):
                        it = json.loads(json.dumps(items[i % len(items)]))
                        pg = int((re.search(r"page=(\d+)", self.path) or [0, "1"])[1])
                        it["id"] = pg * 1000 + i
                        it["slug_url"] = f"{it['id']}--{it.get('slug', 'x')}"
                        it["rus_name"] = (it.get("rus_name") or it.get("name") or "Тайтл") + ("" if i < len(items) else f" {i}")
                        for k in ("thumbnail", "default", "md"):
                            if k in it.get("cover", {}):
                                it["cover"][k] = f"{BASE}/img/cover{i}.jpg"
                        out.append(it)
                    data["data"] = out
                    body = json.dumps(data)
                if name == "ranobe_chapter_html.json":
                    # Перевод в ответе должен совпасть с тем, что в списке глав.
                    import urllib.parse as up
                    q = dict(up.parse_qsl(up.urlparse(self.path).query))
                    chapters = json.loads(load("ranobe_chapters.json"))["data"]
                    data = json.loads(body)
                    for c in chapters:
                        if c["volume"] == q.get("volume") and str(float(c["number"])) == str(float(q.get("number", "0"))):
                            br = [b for b in c["branches"] if str(b.get("branch_id")) == q.get("branch_id")] or c["branches"]
                            data["data"]["id"] = br[0]["id"]
                    body = json.dumps(data)
                self.send(200, body.encode(), "application/json")
                return
        self.send(404, b'{"message":"not found"}', "application/json")


def _write(self):
    n = int(self.headers.get("Content-Length") or 0)
    raw = self.rfile.read(n) if n else b""
    LOG.write(f"{self.command} {self.path} {raw[:300]!r}\n"); LOG.flush()
    try:
        body = json.loads(raw or b"{}")
    except Exception:
        body = {}
    inbox = inbox_request(self.command, self.path, body, bool(self.headers.get("Authorization")))
    if inbox is not None:
        code, response = inbox
        self.send(code, json.dumps(response).encode(), "application/json")
        return
    ignore = re.fullmatch(r"/api/teams/(\d+)/ignore", self.path)
    if self.path == "/api/favorites" or ignore:
        if not self.headers.get("Authorization"):
            self.send(401, b'{}', "application/json")
            return
        if ignore:
            ident = int(ignore[1])
            if self.command == "POST":
                HIDDEN_TEAMS.add(ident)
            elif self.command == "DELETE":
                HIDDEN_TEAMS.discard(ident)
            else:
                self.send(405, b'{}', "application/json")
                return
            data = None
        elif self.command == "POST":
            key = (body["source_type"], body["source_id"])
            STARS.symmetric_difference_update({key})
            data = dict(body, is_subscribed=key in STARS)
        else:
            self.send(405, b'{}', "application/json")
            return
        self.send(200, json.dumps({"data": data}).encode(), "application/json")
        return
    visit = re.fullmatch(r"/api/news/(\d+)/visited", self.path)
    if visit and self.command == "PUT":
        if not self.headers.get("Authorization"):
            self.send(401, b'{}', "application/json")
            return
        item = next((i for i in news_items() if str(i["id"]) == visit[1]), None)
        if item is None:
            self.send(404, b'{}', "application/json")
            return
        site = int(self.headers.get("Site-Id", 1))
        VISITED.setdefault(site, set()).add(f"{item['id']}_{item['metadata']['contentVersion']}")
        self.send(200, b'{"data":null}', "application/json")
        return
    if self.path.startswith("/api/comments") and self.command == "POST" and "post_type" in body:
        def text(node):
            if isinstance(node, dict):
                return node.get("text", "") + "".join(text(c) for c in node.get("content", []))
            return ""
        paras = "".join(f"<p>{text(p)}</p>" for p in body["comment"].get("content", []))
        out = {"id": 900 + random.randrange(99), "root_id": body.get("root_id"), "parent_comment": body.get("parent_comment"),
               "comment_level": body.get("comment_level", 0), "comment": paras,
               "created_at": "2026-12-04T05:00:00.000000Z", "relation_type": body["post_type"], "relation_id": body["post_id"],
               "user": {"id": 101, "username": "tester"}, "votes": {"up": 0, "down": 0}}
        self.send(200, json.dumps({"data": out}).encode(), "application/json")
        return
    if re.search(r"^/api/(manga|anime)/rate", self.path):
        sc = body.get("score", 0)
        out = {"average": 8.9, "votes": 7886 if sc else 7885, "user": sc}
        self.send(200, json.dumps({"data": out}).encode(), "application/json")
        return
    m = re.search(r"^/api/branches/(\d+)/subscribe", self.path)
    if m:
        NOTIFY[m[1]] = not NOTIFY.get(m[1], False)
        self.send(200, json.dumps({"data": {"id": int(m[1]), "notify": NOTIFY[m[1]]}}).encode(), "application/json")
        return
    if re.search(r"^/api/(manga|anime)/\d+/subscriptions", self.path):
        self.send(200, json.dumps({"data": body.get("items", [])}).encode(), "application/json")
        return
    if self.path.startswith("/api/reviews") and self.command == "POST":
        self.send(200, json.dumps({"data": {"id": 777}}).encode(), "application/json")
        return
    self.send(200, json.dumps({"data": None}).encode(), "application/json")

NOTIFICATIONS = notification_data()
NOTIFICATION_SETTINGS = json.loads(load("account_notify_settings.json"))["data"]
STARS = set()
HIDDEN_TEAMS = set()
NOTIFY = {}
VISITED = {}

H.do_POST = _write
H.do_PUT = _write
H.do_DELETE = _write

if __name__ == "__main__":
    http.server.ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
