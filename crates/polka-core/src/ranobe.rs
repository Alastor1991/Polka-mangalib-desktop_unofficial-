//! Чтение ранобэ из библиотеки и с сайта. Позиция хранится в абзацах, с единицы.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use libsocial::Site;
use libsocial::comments::Target;
use libsocial::models::Chapter;
use libsocial::ranobe::RanobeChapter;

use crate::Core;
use crate::db::Progress;
use crate::library::{CHAPTER_MARKER, ChapterImages, chapter_key, find_page};
use crate::paging::Ticket;
use crate::reader::{ChapterReactions, ReaderStart, Source};
use crate::sync::Mark;

/// Скачанная глава: текст с путями к файлам картинок и картинки, которых на диске нет.
pub(crate) struct LocalChapter {
    pub chapter: RanobeChapter,
    /// Адреса картинок (как в `image_urls`), которых на диске нет. В тексте у них
    /// остаётся адрес сайта.
    pub missing: HashSet<String>,
}

/// Разбирает скачанный документ и подставляет в него пути к картинкам из той же главы.
/// Какой файл у какой картинки, говорит `images.json`. У глав, скачанных до него,
/// файл ищется по номеру картинки в главе. Картинка без файла главу не портит: она
/// попадает в `missing`, а что с ней делать, решает тот, кто показывает.
pub(crate) fn local_chapter(dir: &Path) -> Result<LocalChapter> {
    let data =
        std::fs::read(dir.join(CHAPTER_MARKER)).with_context(|| format!("нет текста главы в {}", dir.display()))?;
    let mut chapter = RanobeChapter::from_value(&serde_json::from_slice(&data)?)?;
    let images = ChapterImages::read(dir);
    let mut files = HashMap::new();
    let mut missing = HashSet::new();
    for (index, url) in chapter.image_urls().into_iter().enumerate() {
        let path = match &images {
            Some(images) => images.file(dir, &url),
            None => find_page(dir, index),
        };
        match path {
            Some(path) => {
                let path = path
                    .to_str()
                    .context("путь к картинке содержит символы вне UTF-8")?
                    .to_owned();
                files.insert(url, path);
            }
            None => {
                missing.insert(url);
            }
        }
    }
    chapter.replace_image_urls(&files);
    Ok(LocalChapter { chapter, missing })
}

pub struct RanobeSession {
    start: ReaderStart,
    opened: Ticket,
    text: Option<RanobeChapter>,
    /// Лайк текущей главы. Приходит с ответом сервера (`take_chapter`). У скачанной
    /// главы его нет, пока главу не запросили: число из файла давно устарело.
    reactions: Option<ChapterReactions>,
    /// Абзац, который оболочка уже показала. Загрузка текста сама по себе не означает прочтения.
    paragraph: Option<u32>,
    /// После возврата к началу абзац 1 становится явным местом читателя.
    read_past_start: bool,
    /// Сохранённый абзац, который первый показ начала главы оставил на месте. Если
    /// читатель закроет главу, не дойдя до него, в закладку уйдёт он, а не начало.
    kept: Option<u32>,
}

impl RanobeSession {
    /// Принимает список и выбранную главу от `TitlePage::reader_start`.
    pub fn new(start: ReaderStart) -> Option<Self> {
        if !start.site.is_ranobe() || start.index >= start.chapters.len() {
            return None;
        }
        Some(Self {
            start,
            opened: Ticket::new(),
            text: None,
            reactions: None,
            paragraph: None,
            read_past_start: false,
            kept: None,
        })
    }

    pub fn chapter(&self) -> &Chapter {
        &self.start.chapters[self.start.index]
    }

    fn branch(&self) -> Option<u64> {
        self.start.branches.get(&self.chapter().id).copied().flatten()
    }

    fn key(&self) -> String {
        chapter_key(self.chapter().id, self.branch())
    }

    /// Id перевода в выбранной ветке по списку глав.
    fn listed_item(&self) -> Option<u64> {
        self.chapter().branch(self.branch()).map(|b| b.id)
    }

    /// Id перевода текущей главы: его ждут лайк, комментарии и отметка о прочтении.
    /// Пока текста нет, берётся из списка глав.
    pub fn chapter_id(&self) -> u64 {
        match &self.text {
            Some(text) => text.id,
            None => self.listed_item().unwrap_or(self.chapter().id),
        }
    }

    /// Комментарии ко всей главе, как у `ReaderSession::chapter_comments`.
    pub fn chapter_comments(&self) -> Target {
        Target::Chapter {
            chapter_id: self.chapter_id(),
            page: None,
        }
    }

    pub fn has_prev(&self) -> bool {
        self.start.index > 0
    }

    pub fn has_next(&self) -> bool {
        self.start.index + 1 < self.start.chapters.len()
    }

    /// Текст для показа. `block_of_paragraph` укажет, куда прокрутить к сохранённому абзацу.
    pub fn text(&self) -> Option<&RanobeChapter> {
        self.text.as_ref()
    }

    /// Лайк главы. Нажатие и ответы сервера – через `ChapterReactions` (`toggle_like`,
    /// `like_saved`, `like_failed`), как в читалке манги.
    pub fn reactions(&self) -> Option<&ChapterReactions> {
        self.reactions.as_ref()
    }

    pub fn reactions_mut(&mut self) -> Option<&mut ChapterReactions> {
        self.reactions.as_mut()
    }

    /// Снова открывает текущую главу после ошибки, не теряя места. Если текст уже
    /// показан, ничего не меняется. Иначе глава открывается заново с новой меткой:
    /// пока текста не было, место в базе не менялось, поэтому сохранённый абзац тот
    /// же. В отличие от `go`, закладка при этом не отправляется.
    pub fn retry(&mut self, core: &Core) -> (Source, Option<u32>) {
        if self.text.is_some() {
            return (Source::Ready, self.kept.or(self.paragraph));
        }
        self.open_chapter(core)
    }

    /// Открывает выбранную главу и возвращает сохранённый абзац для прокрутки.
    pub fn open_chapter(&mut self, core: &Core) -> (Source, Option<u32>) {
        self.opened = Ticket::new();
        self.paragraph = None;
        self.read_past_start = false;
        self.kept = None;
        self.text = None;
        self.reactions = None;
        let resume = core
            .db
            .progress(Site::RanobeLib, &self.start.slug, &self.key())
            .ok()
            .flatten()
            .filter(|p| !p.finished && p.position > 0)
            .and_then(|p| u32::try_from(p.position).ok());
        if let Some(dir) = self.start.local.get(&self.chapter().id) {
            match local_chapter(dir) {
                // Переводчик заменил перевод, а на диске старый: его место и отметка
                // ушли бы не той главе. Без сети список глав собран из самих загрузок,
                // поэтому сверять не с чем.
                Ok(local) if !self.start.offline && local.chapter.check_item_id(self.listed_item()).is_err() => {}
                Ok(mut local) => {
                    // Без сети картинку, которую не скачали, не показать: она убирается
                    // из текста. В сети у неё остаётся адрес сайта, и оболочка грузит
                    // её так же, как в главе из сети.
                    if self.start.offline {
                        local.chapter.remove_pictures(&local.missing);
                    }
                    self.text = Some(local.chapter);
                    return (Source::Ready, resume);
                }
                Err(_) if self.start.offline => {
                    return (Source::Unavailable("Не удалось прочитать скачанную главу"), resume);
                }
                Err(_) => {}
            }
        }
        let source = if self.start.offline {
            Source::Unavailable("Эта глава не скачана, а сети нет")
        } else if self.chapter().branch(self.branch()).is_some_and(|b| b.is_open()) {
            Source::Remote
        } else {
            Source::Unavailable("Глава закрыта: ранний доступ или платная")
        };
        (source, resume)
    }

    /// Для `Source::Remote` оболочка запускает запрос и отдаёт текст с меткой в `take_chapter`.
    pub fn fetch_chapter(
        &self,
        core: &Core,
    ) -> (Ticket, impl Future<Output = libsocial::Result<RanobeChapter>> + use<>) {
        let client = core.client.clone();
        let slug = self.start.slug.clone();
        let chapter = self.chapter().clone();
        let branch = self.branch();
        (self.opened, async move {
            client.ranobe_chapter_of(&slug, &chapter, branch).await
        })
    }

    /// Текст с сервера. Скачанная глава свой текст не меняет: её запрашивают ради
    /// лайка. Лайк берётся, если его ещё нет, поэтому повторный ответ не стирает
    /// нажатие в пути. Ответ на запрос, ушедший до последнего открытия главы, даёт
    /// `false`.
    pub fn take_chapter(&mut self, ticket: Ticket, chapter: RanobeChapter) -> bool {
        if ticket != self.opened {
            return false;
        }
        if self.reactions.as_ref().is_none_or(|r| r.chapter_id != chapter.id) {
            self.reactions = Some(ChapterReactions::likes(
                chapter.id,
                chapter.likes_count,
                chapter.is_liked,
            ));
        }
        if self.text.is_none() {
            self.text = Some(chapter);
        }
        true
    }

    /// Оболочка сообщает номер видимого абзаца. Последний абзац завершает чтение главы.
    pub fn record_paragraph(&mut self, core: &Core, paragraph: u32) -> Result<()> {
        let Some(text) = self.text.as_ref() else { return Ok(()) };
        if self.paragraph == Some(paragraph) || !text.spans.iter().any(|span| span.contains(paragraph)) {
            return Ok(());
        }
        let total = text.paragraph_count();
        let finished = paragraph == total;
        let key = self.key();
        let slug = &self.start.slug;
        let first_at_start = paragraph == 1 && self.paragraph.is_none();
        let previous = if first_at_start || finished {
            core.db.progress(Site::RanobeLib, slug, &key)?
        } else {
            None
        };
        // Первый показ до прокрутки к закладке сохраняет прежний абзац, пока он есть в тексте.
        if first_at_start
            && let Some(p) = &previous
            && !p.finished
            && let Ok(saved) = u32::try_from(p.position)
            && saved > 1
            && text.spans.iter().any(|span| span.contains(saved))
        {
            self.paragraph = Some(1);
            self.kept = Some(saved);
            return Ok(());
        }
        let viewed = finished && !previous.is_some_and(|p| p.finished);
        core.db.save_progress(
            Site::RanobeLib,
            slug,
            &key,
            Progress {
                position: paragraph.into(),
                total: total.into(),
                finished,
            },
        )?;
        self.paragraph = Some(paragraph);
        self.kept = None;
        self.read_past_start |= paragraph > 1;
        if viewed {
            core.sync.push(Mark::ChapterViewed {
                site: Site::RanobeLib,
                title_id: self.start.title_id,
                chapter_id: text.id,
            });
        }
        Ok(())
    }

    /// Закрывает читалку и ставит в очередь последнее показанное место для закладки.
    pub fn close(&self, core: &Core) {
        if let (Some(text), Some(paragraph)) = (&self.text, self.paragraph) {
            let mut place = text.bookmark_place(self.chapter().item_number, paragraph);
            if !self.read_past_start {
                // Сохранённый абзац, до которого читатель не долистал, уходит как есть:
                // иначе сайт получил бы начало главы, а на устройстве было бы прежнее
                // место. Без него – автоотметка начала (см. `sync`).
                place.progress = self.kept.map(|p| p.to_string());
            }
            core.sync.push(Mark::Place {
                site: Site::RanobeLib,
                slug: self.start.slug.clone(),
                place,
            });
        }
    }

    /// Запоминает место и открывает соседнюю главу. На краю списка остаётся в текущей.
    pub fn go(&mut self, core: &Core, delta: isize) -> Option<(Source, Option<u32>)> {
        let index = self.start.index.checked_add_signed(delta)?;
        if index >= self.start.chapters.len() {
            return None;
        }
        self.close(core);
        self.start.index = index;
        Some(self.open_chapter(core))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use wiremock::matchers::{body_partial_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("polka-ranobe-{name}-{}", std::process::id()))
    }

    fn start() -> ReaderStart {
        let chapter = |id: u64, open| {
            serde_json::from_value(json!({
                "id": id, "volume": "1", "number": id, "item_number": id,
                "branches": [{"id": 100 + id, "branch_id": 42, "restricted_view": {"is_open": open}}]
            }))
            .unwrap()
        };
        ReaderStart {
            site: Site::RanobeLib,
            slug: "7--x".into(),
            title_id: 7,
            title: "Книга".into(),
            chapters: vec![chapter(1, true), chapter(2, false)],
            branches: HashMap::from([(1, Some(42)), (2, Some(42))]),
            local: HashMap::new(),
            index: 0,
            offline: false,
        }
    }

    #[tokio::test]
    async fn online_paragraphs_reach_ranobelib() {
        let server = MockServer::start().await;
        let dir = dir("online");
        let core = Core::for_tests(&dir, &format!("{}/api", server.uri()));
        let data = json!({"id": 101, "content": "<p>Один</p><p>Два</p><p>Три</p>"});
        Mock::given(method("GET"))
            .and(path("/api/manga/7--x/chapter"))
            .and(header("site-id", "3"))
            .and(query_param("volume", "1"))
            .and(query_param("number", "1"))
            .and(query_param("branch_id", "42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": data})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/manga/7/chapters/101/view"))
            .and(header("site-id", "3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {}})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/manga/7--x/bookmark"))
            .and(header("site-id", "3"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data": {"id": 9, "status": 4, "item_id": 101, "progress": "2"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST")).and(path("/api/bookmarks")).and(header("site-id", "3"))
            .and(body_partial_json(json!({
                "media_slug": "7--x", "bookmark": {"status": 4, "item_id": 101, "progress": "1"}, "meta": {"item_number": 1}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"id": 9, "status": 4}})))
            .expect(1).mount(&server).await;

        let mut s = RanobeSession::new(start()).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Remote, None)));
        let (ticket, fetch) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, fetch.await.unwrap()));
        s.close(&core);
        assert!(core.db.pending_marks(10).unwrap().is_empty());
        s.record_paragraph(&core, 2).unwrap();
        assert_eq!(
            core.db.progress(Site::RanobeLib, "7--x", "c1-b42").unwrap(),
            Some(Progress {
                position: 2,
                total: 3,
                finished: false
            })
        );
        assert!(core.db.pending_marks(10).unwrap().is_empty());
        s.record_paragraph(&core, 3).unwrap();
        s.record_paragraph(&core, 1).unwrap();
        s.close(&core);
        assert_eq!(
            core.db.progress(Site::RanobeLib, "7--x", "c1-b42").unwrap(),
            Some(Progress {
                position: 1,
                total: 3,
                finished: true
            })
        );
        crate::sync::flush(&core.client, &core.db).await;
        assert!(core.db.pending_marks(10).unwrap().is_empty());
        s.record_paragraph(&core, 3).unwrap();
        assert!(core.db.pending_marks(10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn offline_pictures_repeat_inside_quote_and_sticker_uses_own_file() {
        let dir = dir("images");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let chapter_dir = dir.join("глава");
        std::fs::create_dir_all(&chapter_dir).unwrap();
        let image = json!({"type":"image", "attrs":{"images":[{"image":"cover"}]}});
        let data = json!({"id":101, "attachments":[{"name":"cover","url":"/preview.jpg","originalUrl":"/full.png"}],
            "content":{"type":"doc","content":[image, {"type":"sticker","attrs":{"stickers":[{"id":5,"sticker_pack_id":3,"name":"moon","extension":"png"}]}},
              {"type":"blockquote", "content":[{"type":"paragraph"},image,{"type":"paragraph"}]}]}});
        std::fs::write(chapter_dir.join(CHAPTER_MARKER), serde_json::to_vec(&data).unwrap()).unwrap();
        let first = chapter_dir.join("0001.png");
        let second = chapter_dir.join("0002.jpg");
        std::fs::write(&first, b"original").unwrap();
        std::fs::write(&second, b"sticker").unwrap();
        let mut start = start();
        start.offline = true;
        start.local.insert(1, chapter_dir.clone());
        let mut s = RanobeSession::new(start).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Ready, None)));
        let doc = s.text().unwrap();
        let actual: Vec<_> = doc
            .pictures()
            .into_iter()
            .map(|pic| (Path::new(&pic.url), pic.original.as_ref()))
            .collect();
        assert_eq!(
            actual,
            [
                (first.as_path(), None),
                (second.as_path(), None),
                (first.as_path(), None)
            ]
        );
        assert_eq!(doc.block_of_paragraph(1), doc.block_of_paragraph(2));
        s.record_paragraph(&core, 1).unwrap();
        s.close(&core);
        let marks = core.db.pending_marks(10).unwrap();
        assert!(matches!(serde_json::from_str::<Mark>(&marks[0].1).unwrap(),
            Mark::Place { place, .. } if place.item_id == 101 && place.progress.is_none()));
        s.record_paragraph(&core, 0).unwrap();
        s.record_paragraph(&core, 3).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Ready, Some(1))));
        // Без файла стикера глава открывается, а сам стикер без сети убран.
        std::fs::remove_file(&second).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Ready, Some(1))));
        let doc = s.text().unwrap();
        let shown: Vec<_> = doc.pictures().into_iter().map(|pic| Path::new(&pic.url)).collect();
        assert_eq!(shown, [first.as_path(), first.as_path()]);
        assert_eq!(doc.doc.blocks.len(), doc.spans.len());
        // Испорченный текст без сети не открыть.
        std::fs::write(chapter_dir.join(CHAPTER_MARKER), b"{").unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Unavailable(_), Some(1))));
        assert!(s.text().is_none());
        assert!(matches!(s.go(&core, 1), Some((Source::Unavailable(_), None))));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Глава из образца с картинкой и текстом, скачанная в `chapter_dir`.
    fn downloaded(chapter_dir: &Path, images: Option<&ChapterImages>) -> String {
        std::fs::create_dir_all(chapter_dir).unwrap();
        let url = "https://ranobelib.me/uploads/a.jpg".to_string();
        let data = json!({"id":101, "content":format!("<p>Один</p><img src='{url}'><p>Два</p>")});
        std::fs::write(chapter_dir.join(CHAPTER_MARKER), serde_json::to_vec(&data).unwrap()).unwrap();
        if let Some(images) = images {
            std::fs::write(
                chapter_dir.join(crate::library::IMAGES_FILE),
                serde_json::to_vec(images).unwrap(),
            )
            .unwrap();
        }
        url
    }

    #[tokio::test]
    async fn online_missing_picture_keeps_site_address() {
        let dir = dir("online-missing");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let chapter_dir = dir.join("глава");
        let url = downloaded(
            &chapter_dir,
            Some(&ChapterImages {
                missing: [("https://ranobelib.me/uploads/a.jpg".into(), "404".into())].into(),
                ..Default::default()
            }),
        );
        // Файл 0001 есть, но по сохранённой карте он картинке не принадлежит.
        std::fs::write(chapter_dir.join("0001.jpg"), b"stale").unwrap();
        let mut start = start();
        start.local.insert(1, chapter_dir.clone());
        let mut s = RanobeSession::new(start).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Ready, None)));
        let pictures: Vec<_> = s
            .text()
            .unwrap()
            .pictures()
            .into_iter()
            .map(|p| p.url.clone())
            .collect();
        assert_eq!(pictures, [url]);
        let local = local_chapter(&chapter_dir).unwrap();
        assert_eq!(local.missing.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn damaged_local_copy_falls_back_to_network() {
        let dir = dir("damaged");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let chapter_dir = dir.join("глава");
        downloaded(&chapter_dir, None);
        std::fs::write(chapter_dir.join(CHAPTER_MARKER), b"").unwrap();
        let mut start = start();
        start.local.insert(1, chapter_dir);
        let mut s = RanobeSession::new(start).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Remote, None)));
        assert!(s.text().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn another_book_cannot_accept_the_previous_sessions_reply() {
        let dir = dir("another-book");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let mut old = RanobeSession::new(start()).unwrap();
        old.open_chapter(&core);
        let (old_ticket, _) = old.fetch_chapter(&core);
        let mut next = start();
        next.slug = "8--y".into();
        next.title_id = 8;
        let mut new = RanobeSession::new(next).unwrap();
        new.open_chapter(&core);
        let (new_ticket, _) = new.fetch_chapter(&core);
        let text = |name| RanobeChapter::from_value(&json!({"id":101, "name":name, "content":"<p>Текст</p>"})).unwrap();
        assert!(!new.take_chapter(old_ticket, text("Первая книга")));
        assert!(new.take_chapter(new_ticket, text("Вторая книга")));
        assert_eq!(new.text().unwrap().name, "Вторая книга");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn first_visible_paragraph_preserves_an_existing_place_in_the_same_text() {
        let dir = dir("keep-place");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let text = |html| RanobeChapter::from_value(&json!({"id":101, "content":html})).unwrap();
        let full = text("<p>Один</p><p>Два</p><p>Три</p><p>Четыре</p>");
        let mut s = RanobeSession::new(start()).unwrap();
        s.open_chapter(&core);
        let (ticket, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, full.clone()));
        s.record_paragraph(&core, 3).unwrap();
        s.close(&core);

        assert_eq!(s.open_chapter(&core).1, Some(3));
        let (ticket, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, full));
        s.record_paragraph(&core, 1).unwrap();
        s.close(&core);
        assert_eq!(s.open_chapter(&core).1, Some(3));

        let (ticket, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, text("<p>Один</p><p>Два</p>")));
        s.record_paragraph(&core, 1).unwrap();
        s.close(&core);
        assert_eq!(s.open_chapter(&core).1, Some(1));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn stale_chapter_after_reopening_and_empty_chapter_cannot_save_progress() {
        let dir = dir("stale");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let mut s = RanobeSession::new(start()).unwrap();
        s.open_chapter(&core);
        let (old, _) = s.fetch_chapter(&core);
        assert!(matches!(s.go(&core, 1), Some((Source::Unavailable(_), None))));
        assert!(s.go(&core, 1).is_none());
        assert!(matches!(s.go(&core, -1), Some((Source::Remote, None))));
        let empty = RanobeChapter::from_value(&json!({"id":101, "content":""})).unwrap();
        assert!(!s.take_chapter(old, empty.clone()));
        let (current, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(current, empty));
        s.record_paragraph(&core, 1).unwrap();
        s.close(&core);
        assert_eq!(core.db.progress(Site::RanobeLib, "7--x", "c1-b42").unwrap(), None);
        assert!(core.db.pending_marks(10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("polka-ranobe-session-{name}-{}", std::process::id()))
    }

    fn start() -> ReaderStart {
        let chapter = |id: u64| {
            serde_json::from_value(json!({
                "id": id, "volume": "1", "number": id, "item_number": id,
                "branches": [{"id": 100 + id, "branch_id": 42, "restricted_view": {"is_open": true}}]
            }))
            .unwrap()
        };
        ReaderStart {
            site: Site::RanobeLib,
            slug: "7--x".into(),
            title_id: 7,
            title: "Книга".into(),
            chapters: vec![chapter(1), chapter(2), chapter(3)],
            branches: HashMap::from([(1, Some(42)), (2, Some(42)), (3, Some(42))]),
            local: HashMap::new(),
            index: 0,
            offline: false,
        }
    }

    fn text(id: u64, likes: u64, liked: bool) -> RanobeChapter {
        RanobeChapter::from_value(&json!({
            "id": id, "likes_count": likes, "is_liked": liked,
            "content": "<p>Один</p><p>Два</p><p>Три</p><p>Четыре</p>"
        }))
        .unwrap()
    }

    fn progress(core: &Core, position: u64) {
        core.db
            .save_progress(
                Site::RanobeLib,
                "7--x",
                "c1-b42",
                Progress {
                    position,
                    total: 4,
                    finished: false,
                },
            )
            .unwrap();
    }

    fn queued_place(core: &Core) -> libsocial::Place {
        let marks = core.db.pending_marks(10).unwrap();
        assert_eq!(marks.len(), 1, "{marks:?}");
        match serde_json::from_str::<Mark>(&marks[0].1).unwrap() {
            Mark::Place { place, .. } => place,
            other => panic!("не место: {other:?}"),
        }
    }

    #[tokio::test]
    async fn closing_before_scroll_sends_kept_paragraph() {
        let dir = dir("kept");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        // На устройстве место в абзаце 3, в очереди отметок пусто.
        progress(&core, 3);
        let mut s = RanobeSession::new(start()).unwrap();
        assert_eq!(s.open_chapter(&core).1, Some(3));
        let (ticket, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, text(101, 0, false)));
        // Показано начало, читатель закрыл главу до прокрутки к абзацу 3.
        s.record_paragraph(&core, 1).unwrap();
        s.close(&core);
        let place = queued_place(&core);
        assert_eq!((place.item_id, place.progress.as_deref()), (101, Some("3")));
        assert_eq!(
            core.db
                .progress(Site::RanobeLib, "7--x", "c1-b42")
                .unwrap()
                .unwrap()
                .position,
            3
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn downloaded_other_translation_is_not_shown_online() {
        let dir = dir("other-translation");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let chapter_dir = dir.join("глава");
        std::fs::create_dir_all(&chapter_dir).unwrap();
        // На диске перевод 999, а в списке глав у ветки 42 перевод 101.
        let data = json!({"id": 999, "content": "<p>Старый перевод</p>"});
        std::fs::write(chapter_dir.join(CHAPTER_MARKER), serde_json::to_vec(&data).unwrap()).unwrap();
        let mut st = start();
        st.local.insert(1, chapter_dir.clone());
        let mut s = RanobeSession::new(st.clone()).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Remote, None)));
        assert!(s.text().is_none());
        // Без сети список собран из самих загрузок, глава открывается с диска.
        st.offline = true;
        let mut s = RanobeSession::new(st).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Ready, None)));
        assert_eq!(s.text().unwrap().id, 999);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn likes_comments_and_neighbours() {
        let dir = dir("likes");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let chapter_dir = dir.join("глава");
        std::fs::create_dir_all(&chapter_dir).unwrap();
        let data = json!({"id": 101, "likes_count": 1, "is_liked": false, "content": "<p>С диска</p>"});
        std::fs::write(chapter_dir.join(CHAPTER_MARKER), serde_json::to_vec(&data).unwrap()).unwrap();
        let mut st = start();
        st.local.insert(1, chapter_dir);
        let mut s = RanobeSession::new(st).unwrap();
        assert!(!s.has_prev() && s.has_next());
        assert!(matches!(s.open_chapter(&core), (Source::Ready, None)));
        // Число лайков из файла устарело: лайк появляется только с ответом сервера.
        assert!(s.reactions().is_none());
        assert_eq!(
            s.chapter_comments(),
            Target::Chapter {
                chapter_id: 101,
                page: None
            }
        );
        let (ticket, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, text(101, 5, false)));
        assert_eq!(s.text().unwrap().doc.plain_text(), "С диска");
        let r = s.reactions_mut().unwrap();
        assert_eq!((r.chapter_id, r.likes, r.liked), (101, 5, false));
        assert!(r.toggle_like());
        assert_eq!((r.liked, r.likes), (true, 6));
        assert!(!r.toggle_like());
        // Повторный ответ той же загрузки не стирает лайк в пути.
        assert!(s.take_chapter(ticket, text(101, 5, false)));
        let r = s.reactions_mut().unwrap();
        assert!(r.liked);
        r.like_failed(101);
        assert_eq!((r.liked, r.likes), (false, 5));

        assert!(s.go(&core, 1).is_some());
        assert!(s.has_prev() && s.has_next());
        assert!(s.reactions().is_none());
        assert_eq!(s.chapter_id(), 102);
        assert!(s.go(&core, 1).is_some());
        assert!(s.has_prev() && !s.has_next());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn retry_after_error_keeps_place() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/api/manga/7--x/chapter"))
            .respond_with(wiremock::ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        let dir = dir("retry");
        let core = Core::for_tests(&dir, &format!("{}/api", server.uri()));
        progress(&core, 2);
        let mut s = RanobeSession::new(start()).unwrap();
        assert!(matches!(s.open_chapter(&core), (Source::Remote, Some(2))));
        let (failed, fetch) = s.fetch_chapter(&core);
        // Сервер ответил ошибкой.
        assert!(fetch.await.is_err());
        assert!(matches!(s.retry(&core), (Source::Remote, Some(2))));
        assert!(core.db.pending_marks(10).unwrap().is_empty());
        assert!(!s.take_chapter(failed, text(101, 0, false)));
        let (ticket, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, text(101, 0, false)));
        s.record_paragraph(&core, 2).unwrap();
        s.record_paragraph(&core, 3).unwrap();
        // Текст уже показан: повтор ничего не сбрасывает.
        assert!(matches!(s.retry(&core), (Source::Ready, Some(3))));
        assert!(s.text().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
