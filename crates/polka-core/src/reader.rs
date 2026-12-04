//! Читалка без интерфейса: какую главу открыть, откуда брать страницы, где
//! продолжить, что записать в базу и отправить на сайт, лайк и оценка перевода,
//! комментарии к странице.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use libsocial::comments::{Comment, CommentPage, CommentSort, Target};
use libsocial::models::{Chapter, ChapterPages, PageImage, TranslationRating};
use libsocial::{Place, Site};

use crate::comments::{Thread, page_comment_count};
use crate::context::Core;
use crate::db::Progress;
use crate::library::{self, chapter_key};
use crate::sync::Mark;

/// С чего открыть читалку. Главы идут от первой к последней.
#[derive(Debug, Clone)]
pub struct ReaderStart {
    pub site: Site,
    pub slug: String,
    /// Числовой id тайтла: с ним сайт принимает отметки о прочтении.
    pub title_id: u64,
    pub title: String,
    pub chapters: Vec<Chapter>,
    /// Выбранная ветка перевода для каждой главы.
    pub branches: HashMap<u64, Option<u64>>,
    /// Каталоги глав, скачанных целиком.
    pub local: HashMap<u64, PathBuf>,
    pub index: usize,
    pub offline: bool,
}

/// Откуда берётся страница.
#[derive(Debug, Clone)]
pub enum PageSrc {
    Local(PathBuf),
    Remote(PageImage),
}

/// Откуда брать страницы главы.
#[derive(Debug, Clone)]
pub enum Source {
    /// Глава скачана, страницы уже в сессии.
    Ready,
    /// Страницы надо запросить у сервера (`fetch_chapter` и `take_chapter`, окно
    /// iced – `fetch_pages`).
    Remote,
    /// Прочитать главу нельзя: почему.
    Unavailable(&'static str),
}

/// Открытая глава и место в ней.
pub struct ReaderSession {
    pub start: ReaderStart,
    /// Глава в `start.chapters`.
    pub index: usize,
    pub pages: Vec<PageSrc>,
    /// Текущая страница с нуля.
    pub page: usize,
    /// Лайк и оценка перевода текущей главы. Приходят вместе со страницами с
    /// сервера (`take_chapter`), у скачанной главы их нет, пока их не запросили.
    pub reactions: Option<ChapterReactions>,
    /// Комментарии к страницам текущей главы.
    pub comments: PageComments,
    /// Растёт при каждом открытии главы: ответ для прежней главы не принимается.
    opened: u64,
}

/// Метка запроса главы: по ней `take_chapter` узнаёт ответ для прежней главы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChapterTicket {
    opened: u64,
}

impl ReaderSession {
    pub fn new(start: ReaderStart) -> ReaderSession {
        let mut session = ReaderSession {
            index: start.index,
            start,
            pages: Vec::new(),
            page: 0,
            reactions: None,
            comments: PageComments::new(0),
            opened: 0,
        };
        session.comments = PageComments::new(session.chapter_id());
        session
    }

    pub fn chapter(&self) -> &Chapter {
        &self.start.chapters[self.index]
    }

    pub fn branch(&self) -> Option<u64> {
        self.start.branches.get(&self.chapter().id).copied().flatten()
    }

    /// Ключ главы в базе.
    pub fn key(&self) -> String {
        chapter_key(self.chapter().id, self.branch())
    }

    /// Id перевода текущей главы в выбранной ветке: его ждёт сайт.
    pub fn chapter_id(&self) -> u64 {
        let chapter = self.chapter();
        chapter.branch(self.branch()).map_or(chapter.id, |b| b.id)
    }

    /// Комментарии к текущей странице главы, как в читалке сайта.
    pub fn page_comments(&self) -> libsocial::comments::Target {
        libsocial::comments::Target::Chapter {
            chapter_id: self.chapter_id(),
            page: Some(self.page_number()),
        }
    }

    /// Комментарии ко всей главе.
    pub fn chapter_comments(&self) -> libsocial::comments::Target {
        libsocial::comments::Target::Chapter {
            chapter_id: self.chapter_id(),
            page: None,
        }
    }

    /// Номер текущей страницы для сайта, с единицы.
    pub fn page_number(&self) -> u64 {
        match self.pages.get(self.page) {
            Some(PageSrc::Remote(p)) if p.slug > 0 => p.slug,
            _ => self.page as u64 + 1,
        }
    }

    pub fn has_prev(&self) -> bool {
        self.index > 0
    }

    pub fn has_next(&self) -> bool {
        self.index + 1 < self.start.chapters.len()
    }

    /// Открывает текущую главу: сбрасывает страницы и решает, откуда их брать.
    /// Второе значение – страница, на которой остановились в прошлый раз.
    pub fn open_chapter(&mut self, core: &Core) -> (Source, Option<usize>) {
        self.pages.clear();
        self.page = 0;
        self.reactions = None;
        self.opened += 1;
        if self.comments.chapter_id() != self.chapter_id() {
            self.comments = PageComments::new(self.chapter_id());
        }
        let resume = core
            .db
            .progress(self.start.site, &self.start.slug, &self.key())
            .ok()
            .flatten()
            .filter(|p| !p.finished && p.position > 0)
            .map(|p| p.position as usize);
        if let Some(dir) = self.start.local.get(&self.chapter().id)
            && let Ok(files) = library::chapter_pages(dir)
            && !files.is_empty()
        {
            self.pages = files.into_iter().map(PageSrc::Local).collect();
            return (Source::Ready, resume);
        }
        if self.start.offline {
            return (Source::Unavailable("Эта глава не скачана, а сети нет"), resume);
        }
        if !self.chapter().branch(self.branch()).is_some_and(|b| b.is_open()) {
            return (Source::Unavailable("Глава закрыта: ранний доступ или платная"), resume);
        }
        (Source::Remote, resume)
    }

    /// Запрос страниц текущей главы у сервера. Возвращает future без ссылок на
    /// сессию, чтобы его можно было отдать в фоновую задачу.
    pub fn fetch_pages(&self, core: &Core) -> impl Future<Output = libsocial::Result<Vec<PageImage>>> + use<> {
        let fetch = self.fetch_chapter(core).1;
        async move { fetch.await.map(|c| c.pages) }
    }

    /// Запрос текущей главы целиком: страницы, лайк, оценка перевода. Ответ с меткой
    /// отдают в `take_chapter`. Для скачанной главы его зовут ради лайка и оценки.
    pub fn fetch_chapter(
        &self,
        core: &Core,
    ) -> (
        ChapterTicket,
        impl Future<Output = libsocial::Result<ChapterPages>> + use<>,
    ) {
        let client = core.client.clone();
        let (site, slug) = (self.start.site, self.start.slug.clone());
        let chapter = self.chapter().clone();
        let branch = self.branch();
        let ticket = ChapterTicket { opened: self.opened };
        (ticket, async move {
            client.chapter_pages(site, &slug, &chapter, branch).await
        })
    }

    /// Глава с сервера. Страницы берутся, если глава не скачана, лайк и оценка –
    /// если их ещё нет (повторный ответ не стирает лайк, который в пути). Метка
    /// гаснет при каждом переходе и открытии главы, в том числе той же самой: ответ
    /// на запрос, ушедший раньше, не принимается и даёт `false`.
    pub fn take_chapter(&mut self, ticket: ChapterTicket, chapter: ChapterPages) -> bool {
        if ticket.opened != self.opened {
            return false;
        }
        let chapter_id = self.chapter_id();
        if self.reactions.as_ref().is_none_or(|r| r.chapter_id != chapter_id) {
            self.reactions = Some(ChapterReactions::of(chapter_id, &chapter));
        }
        if self.pages.is_empty() {
            self.pages = chapter.pages.into_iter().map(PageSrc::Remote).collect();
        }
        true
    }

    /// Записывает место в главе. Когда глава дочитана впервые, на сайт уходит
    /// отметка о прочтении.
    pub fn save(&self, core: &Core) {
        if self.pages.is_empty() {
            return;
        }
        let finished = self.page + 1 >= self.pages.len();
        let (site, slug, key) = (self.start.site, &self.start.slug, self.key());
        let was_finished = core
            .db
            .progress(site, slug, &key)
            .ok()
            .flatten()
            .is_some_and(|p| p.finished);
        let _ = core.db.save_progress(
            site,
            slug,
            &key,
            Progress {
                position: self.page as u64,
                total: self.pages.len() as u64,
                finished,
            },
        );
        if finished && !was_finished {
            core.sync.push(Mark::ChapterViewed {
                site,
                title_id: self.start.title_id,
                chapter_id: self.chapter_id(),
            });
        }
    }

    /// Запоминает место в закладке на сайте. Зовётся при смене главы и при
    /// закрытии, а не на каждой странице.
    pub fn save_place(&self, core: &Core) {
        if self.pages.is_empty() {
            return;
        }
        core.sync.push(Mark::Place {
            site: self.start.site,
            slug: self.start.slug.clone(),
            place: Place {
                item_id: self.chapter_id(),
                item_number: self.chapter().item_number,
                progress: Some((self.page + 1).to_string()),
                player: None,
            },
        });
    }

    /// Переходит на соседнюю главу, записав место в текущей. `false`, если главы
    /// в эту сторону нет.
    pub fn go(&mut self, core: &Core, delta: isize) -> bool {
        let next = self.index as isize + delta;
        if next < 0 || next as usize >= self.start.chapters.len() {
            return false;
        }
        self.save(core);
        self.save_place(core);
        self.index = next as usize;
        // Ответ для прежней главы до `open_chapter` тоже не нужен.
        self.opened += 1;
        true
    }

    /// Закрывает читалку: место записывается в базу и в закладку.
    pub fn close(&self, core: &Core) {
        self.save(core);
        self.save_place(core);
    }
}

/// Лайк («Сказать спасибо») и оценка перевода главы.
#[derive(Debug, Clone)]
pub struct ChapterReactions {
    /// Id перевода главы в ветке: его ждут `Client::like_chapter` и
    /// `Client::rate_translation`, по нему же ответы сверяются с главой.
    pub chapter_id: u64,
    pub likes: u64,
    pub liked: bool,
    pub translation: Option<TranslationRating>,
    /// Лайк до нажатия, пока запрос в пути.
    like_before: Option<(bool, u64)>,
}

impl ChapterReactions {
    pub fn of(chapter_id: u64, chapter: &ChapterPages) -> ChapterReactions {
        ChapterReactions {
            translation: chapter.translation_quality_rating.clone(),
            ..Self::likes(chapter_id, chapter.likes_count.unwrap_or(0), chapter.is_liked)
        }
    }

    /// Только лайк, без оценки перевода: так их отдаёт глава ранобэ.
    pub fn likes(chapter_id: u64, likes: u64, liked: bool) -> ChapterReactions {
        ChapterReactions {
            chapter_id,
            likes,
            liked,
            translation: None,
            like_before: None,
        }
    }

    /// Переключает лайк сразу. `true` – пора отправить `Client::like_chapter` с
    /// `chapter_id`, его успех отдают в `like_saved`, ошибку – в `like_failed`, оба с
    /// тем же `chapter_id`. Пока запрос в пути, второе нажатие ничего не делает:
    /// сервер переключает лайк, и два запроса подряд вернули бы его обратно.
    pub fn toggle_like(&mut self) -> bool {
        if self.like_before.is_some() {
            return false;
        }
        self.like_before = Some((self.liked, self.likes));
        self.liked = !self.liked;
        self.likes = if self.liked {
            self.likes + 1
        } else {
            self.likes.saturating_sub(1)
        };
        true
    }

    /// Лайк принят. Ответ о другой главе (читатель уже ушёл) не трогает эту.
    pub fn like_saved(&mut self, chapter_id: u64) {
        if chapter_id == self.chapter_id {
            self.like_before = None;
        }
    }

    /// Сервер ответил ошибкой: лайк как был.
    pub fn like_failed(&mut self, chapter_id: u64) {
        if chapter_id != self.chapter_id {
            return;
        }
        if let Some((liked, likes)) = self.like_before.take() {
            self.liked = liked;
            self.likes = likes;
        }
    }

    /// Оценка перевода из ответа `Client::rate_translation` для главы `chapter_id`.
    /// Сразу её не показываем: средние по критериям считает сервер.
    pub fn set_translation(&mut self, chapter_id: u64, rating: TranslationRating) {
        if chapter_id == self.chapter_id {
            self.translation = Some(rating);
        }
    }
}

/// Через сколько снова спрашивать число комментариев страницы после ошибки.
const COUNT_RETRY: Duration = Duration::from_secs(60);

/// Запрос числа комментариев к странице. Выполняет его оболочка через `run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CountRequest {
    pub chapter_id: u64,
    pub page: u64,
}

impl CountRequest {
    pub async fn run(self, client: &libsocial::Client) -> libsocial::Result<(usize, bool)> {
        page_comment_count(client, self.chapter_id, self.page).await
    }
}

/// Метка ветки комментариев: по ней `apply_page` узнаёт ответ для прежней ветки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadTicket {
    opened: u64,
}

/// Запрос страницы комментариев открытой ветки. Выполняет его оболочка через `run`.
#[derive(Debug, Clone)]
pub struct CommentsRequest {
    ticket: ThreadTicket,
    pub target: Target,
    pub sort: CommentSort,
    pub page: u32,
}

impl CommentsRequest {
    pub fn ticket(&self) -> ThreadTicket {
        self.ticket
    }

    pub async fn run(&self, client: &libsocial::Client) -> libsocial::Result<CommentPage> {
        client.comments(self.target, self.sort, self.page).await
    }
}

/// Комментарии к страницам одной главы: число комментариев по страницам и ветка
/// комментариев открытой страницы.
///
/// Числа в API нет, его считает `page_comment_count` отдельным запросом на каждую
/// страницу. Чтобы не слать запрос на каждое перелистывание, одновременно идёт
/// только один, и запрашивается последняя страница, на которой читатель
/// остановился: пролистанные быстро страницы пропускаются. Посчитанное запоминается,
/// а страница, на которой запрос не удался, снова запрашивается не раньше чем через
/// минуту.
#[derive(Debug, Clone)]
pub struct PageComments {
    chapter_id: u64,
    /// Число корней на странице и признак, что их больше одной страницы ответа.
    counts: HashMap<u64, (usize, bool)>,
    /// Когда не удался запрос числа страницы.
    failed: HashMap<u64, Instant>,
    /// Страница, число которой нужно сейчас.
    wanted: Option<u64>,
    /// Страница, число которой уже запрашивается.
    in_flight: Option<u64>,
    /// Комментарии открытой страницы.
    thread: Option<Thread>,
    /// Растёт при каждом открытии ветки.
    opened: u64,
    /// Запрос страницы ветки в пути.
    thread_loading: bool,
}

impl PageComments {
    pub fn new(chapter_id: u64) -> PageComments {
        PageComments {
            chapter_id,
            counts: HashMap::new(),
            failed: HashMap::new(),
            wanted: None,
            in_flight: None,
            thread: None,
            opened: 0,
            thread_loading: false,
        }
    }

    pub fn chapter_id(&self) -> u64 {
        self.chapter_id
    }

    /// Число комментариев к странице (с единицы), если уже посчитано: корни и
    /// признак, что их больше.
    pub fn count(&self, page: u64) -> Option<(usize, bool)> {
        self.counts.get(&page).copied()
    }

    fn needs_count(&self, page: u64) -> bool {
        !self.counts.contains_key(&page)
            && self.in_flight != Some(page)
            && self.failed.get(&page).is_none_or(|at| at.elapsed() >= COUNT_RETRY)
    }

    /// Читатель на странице `page`: её число понадобится. Страница посчитанная,
    /// уже запрашиваемая или недавно не удавшаяся не запрашивается.
    pub fn want(&mut self, page: u64) {
        self.wanted = self.needs_count(page).then_some(page);
    }

    /// Запрос числа, если пора: нужная сейчас страница и прежний запрос вернулся.
    /// Ответ отдают в `apply_count`.
    pub fn next_count_request(&mut self) -> Option<CountRequest> {
        if self.in_flight.is_some() {
            return None;
        }
        let page = self.wanted.take().filter(|p| self.needs_count(*p))?;
        self.in_flight = Some(page);
        Some(CountRequest {
            chapter_id: self.chapter_id,
            page,
        })
    }

    /// Ответ на запрос числа. Ответ о другой главе ничего не меняет. Дальше зовите
    /// `next_count_request`: читатель мог уйти на другую страницу.
    pub fn apply_count<E>(&mut self, req: CountRequest, result: Result<(usize, bool), E>) -> Result<(), E> {
        if req.chapter_id != self.chapter_id {
            return result.map(|_| ());
        }
        if self.in_flight == Some(req.page) {
            self.in_flight = None;
        }
        match result {
            Ok(count) => {
                self.failed.remove(&req.page);
                self.counts.insert(req.page, count);
                Ok(())
            }
            Err(e) => {
                self.failed.insert(req.page, Instant::now());
                Err(e)
            }
        }
    }

    /// Запрос пропал без ответа (оболочка его отменила): очередь снова свободна.
    pub fn count_cancelled(&mut self, req: CountRequest) {
        if req.chapter_id == self.chapter_id && self.in_flight == Some(req.page) {
            self.in_flight = None;
        }
    }

    pub fn thread(&self) -> Option<&Thread> {
        self.thread.as_ref()
    }

    pub fn thread_mut(&mut self) -> Option<&mut Thread> {
        self.thread.as_mut()
    }

    /// Открывает комментарии к странице. Уже открытая та же страница с тем же
    /// порядком остаётся как есть.
    pub fn open(&mut self, page: u64, sort: CommentSort) {
        let target = Target::Chapter {
            chapter_id: self.chapter_id,
            page: Some(page),
        };
        if self
            .thread
            .as_ref()
            .is_some_and(|t| t.target == target && t.sort == sort)
        {
            return;
        }
        self.thread = Some(Thread::new(target, sort));
        self.opened += 1;
        self.thread_loading = false;
    }

    pub fn close(&mut self) {
        self.thread = None;
        self.opened += 1;
        self.thread_loading = false;
    }

    /// Следующая страница комментариев открытой ветки, если она есть и прежний
    /// запрос вернулся.
    pub fn next_comments_request(&mut self) -> Option<CommentsRequest> {
        if self.thread_loading {
            return None;
        }
        let thread = self.thread.as_ref()?;
        let page = thread.next_page?;
        self.thread_loading = true;
        Some(CommentsRequest {
            ticket: ThreadTicket { opened: self.opened },
            target: thread.target,
            sort: thread.sort,
            page,
        })
    }

    /// Страница комментариев с сервера. Ответ для ветки, которую уже закрыли или
    /// сменили, ничего не меняет и даёт `Ok(false)`.
    pub fn apply_page<E>(&mut self, ticket: ThreadTicket, result: Result<CommentPage, E>) -> Result<bool, E> {
        if ticket.opened != self.opened {
            return result.map(|_| false);
        }
        self.thread_loading = false;
        let page = result?;
        match self.thread.as_mut() {
            Some(thread) => {
                thread.add_page(page);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Свой новый комментарий. Новый корень к странице этой главы прибавляется к её
    /// числу, комментарий открытой страницы (или ответ в ней) появляется в ветке.
    /// Комментарий к другой главе ничего не меняет.
    pub fn note_posted(&mut self, comment: Comment) {
        let Some(Target::Chapter { chapter_id, page }) = comment.target() else {
            return;
        };
        if chapter_id != self.chapter_id {
            return;
        }
        if comment.is_root()
            && let Some(page) = page
            && let Some((n, _)) = self.counts.get_mut(&page)
        {
            *n += 1;
        }
        if let Some(thread) = self.thread.as_mut() {
            let here = comment.target() == Some(thread.target)
                || comment.parent_comment.is_some_and(|p| thread.get(p).is_some());
            if here {
                thread.insert_posted(comment);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn chapter(n: u64) -> Chapter {
        serde_json::from_value(json!({
            "id": n, "volume": "1", "number": n.to_string(), "item_number": n,
            "branches": [{"id": 100 + n, "branch_id": null, "teams": [], "restricted_view": {"is_open": true}}],
        }))
        .unwrap()
    }

    fn start() -> ReaderStart {
        ReaderStart {
            site: Site::MangaLib,
            slug: "7--x".into(),
            title_id: 7,
            title: "X".into(),
            chapters: vec![chapter(1), chapter(2)],
            branches: HashMap::new(),
            local: HashMap::new(),
            index: 0,
            offline: false,
        }
    }

    fn pages(likes: u64, liked: bool) -> ChapterPages {
        serde_json::from_value(json!({
            "id": 101, "volume": "1", "number": "1", "likes_count": likes, "is_liked": liked,
            "pages": [{"id": 1, "slug": 1, "url": "/a.png"}, {"id": 2, "slug": 2, "url": "/b.png"}],
        }))
        .unwrap()
    }

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("polka-reader-{name}-{}", std::process::id()))
    }

    #[tokio::test]
    async fn chapter_answer_for_previous_chapter_is_dropped() {
        let dir = temp_dir("prev");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let mut s = ReaderSession::new(start());
        assert!(matches!(s.open_chapter(&core).0, Source::Remote));
        let (old, _) = s.fetch_chapter(&core);
        // Перелистнули на следующую главу, пока ответ шёл: метка гаснет уже в `go`.
        assert!(s.go(&core, 1));
        assert!(!s.take_chapter(old, pages(3, false)));
        s.open_chapter(&core);
        assert!(!s.take_chapter(old, pages(3, false)));
        assert!(s.pages.is_empty() && s.reactions.is_none());
        assert_eq!(s.comments.chapter_id(), 102);

        let (ticket, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, pages(3, false)));
        assert_eq!(s.pages.len(), 2);
        let r = s.reactions.as_mut().unwrap();
        assert_eq!(r.chapter_id, 102);
        assert!(r.toggle_like());
        assert_eq!((r.liked, r.likes), (true, 4));
        assert!(!r.toggle_like());
        // Ответ о прежней главе не трогает эту.
        r.like_failed(101);
        assert_eq!((r.liked, r.likes), (true, 4));
        // Повторный ответ той же загрузки не стирает лайк в пути.
        assert!(s.take_chapter(ticket, pages(3, false)));
        let r = s.reactions.as_mut().unwrap();
        assert!(r.liked);
        r.like_failed(102);
        assert_eq!((r.liked, r.likes), (false, 3));
        assert!(r.toggle_like());
        r.like_saved(102);
        assert!(r.toggle_like());
        assert_eq!((r.liked, r.likes), (false, 3));

        let rating: TranslationRating = serde_json::from_value(json!({"average": 9.0, "votes": 1})).unwrap();
        r.set_translation(101, rating.clone());
        assert!(r.translation.is_none());
        r.set_translation(102, rating);
        assert_eq!(r.translation.as_ref().unwrap().votes, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn downloaded_chapter_keeps_local_pages() {
        let dir = temp_dir("local");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let chapter_dir = dir.join("c1");
        std::fs::create_dir_all(&chapter_dir).unwrap();
        std::fs::write(chapter_dir.join("0001.jpg"), b"x").unwrap();
        std::fs::write(chapter_dir.join("chapter.json"), b"{}").unwrap();
        let mut st = start();
        st.local.insert(1, chapter_dir);
        let mut s = ReaderSession::new(st);
        assert!(matches!(s.open_chapter(&core).0, Source::Ready));
        let (ticket, _) = s.fetch_chapter(&core);
        assert!(s.take_chapter(ticket, pages(7, true)));
        assert!(matches!(&s.pages[..], [PageSrc::Local(_)]));
        assert_eq!(s.reactions.as_ref().unwrap().likes, 7);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn comment(id: u64, chapter: u64, page: u64, parent: Option<u64>) -> Comment {
        serde_json::from_value(json!({
            "id": id, "parent_comment": parent, "root_id": parent, "post_page": page,
            "comment": "<p>x</p>", "relation_type": "chapter", "relation_id": chapter,
        }))
        .unwrap()
    }

    fn req(page: u64) -> CountRequest {
        CountRequest { chapter_id: 102, page }
    }

    #[test]
    fn counts_skip_pages_flipped_past() {
        let mut c = PageComments::new(102);
        c.want(1);
        assert_eq!(c.next_count_request(), Some(req(1)));
        // Пока считается первая, читатель пролистал 2 и 3, вернулся на 1 и
        // остановился на 4.
        c.want(2);
        c.want(1);
        assert_eq!(c.next_count_request(), None);
        c.want(3);
        c.want(4);
        assert_eq!(c.next_count_request(), None);
        c.apply_count::<()>(req(1), Ok((2, false))).unwrap();
        assert_eq!(c.next_count_request(), Some(req(4)));
        assert!(c.apply_count(req(4), Err("сеть")).is_err());
        // Недавно не удавшаяся страница не запрашивается по кругу.
        c.want(4);
        assert_eq!(c.next_count_request(), None);
        // Вернулся на первую: она посчитана, запроса нет.
        c.want(1);
        assert_eq!(c.next_count_request(), None);
        assert_eq!(c.count(1), Some((2, false)));
        // Ответ о прежней главе в эту не попадает.
        c.want(5);
        let r5 = c.next_count_request().unwrap();
        c.apply_count::<()>(
            CountRequest {
                chapter_id: 101,
                page: 5,
            },
            Ok((9, false)),
        )
        .unwrap();
        assert_eq!(c.count(5), None);
        c.count_cancelled(r5);
        c.want(5);
        assert_eq!(c.next_count_request(), Some(req(5)));
    }

    fn comments_page(roots: Vec<Comment>, has_next: bool) -> CommentPage {
        CommentPage {
            roots,
            replies: Vec::new(),
            has_next,
        }
    }

    #[test]
    fn page_thread_accepts_only_its_answers() {
        let mut c = PageComments::new(102);
        c.apply_count::<()>(req(3), Ok((1, false))).unwrap();
        c.open(2, CommentSort::Newest);
        let old = c.next_comments_request().unwrap();
        // Ушли на третью и вернулись на вторую: ответ первого открытия устарел.
        c.open(3, CommentSort::Newest);
        c.open(2, CommentSort::Newest);
        assert_eq!(
            c.apply_page::<()>(old.ticket(), Ok(comments_page(vec![comment(1, 102, 2, None)], true))),
            Ok(false)
        );
        let req2 = c.next_comments_request().unwrap();
        assert_eq!(req2.page, 1);
        assert!(c.next_comments_request().is_none());
        // Та же страница открыта повторно: ветка и запрос в пути остаются.
        c.open(2, CommentSort::Newest);
        assert!(c.next_comments_request().is_none());
        assert_eq!(
            c.apply_page::<()>(req2.ticket(), Ok(comments_page(vec![comment(1, 102, 2, None)], true))),
            Ok(true)
        );
        assert_eq!(c.next_comments_request().unwrap().page, 2);

        c.open(3, CommentSort::Newest);
        // Свой корень к третьей странице: число растёт, комментарий в ветке.
        c.note_posted(comment(9, 102, 3, None));
        assert_eq!(c.count(3), Some((2, false)));
        assert_eq!(c.thread().unwrap().len(), 1);
        // Корень к другой странице: в ветку третьей не попадает.
        c.note_posted(comment(10, 102, 2, None));
        assert_eq!(c.thread().unwrap().len(), 1);
        // Ответ – не корень: число не растёт, в ветке он под родителем.
        c.note_posted(comment(11, 102, 3, Some(9)));
        assert_eq!(c.count(3), Some((2, false)));
        assert_eq!(c.thread().unwrap().reply_count(9), 1);
        // Комментарий к другой главе ничего не меняет.
        c.note_posted(comment(12, 101, 3, None));
        assert_eq!(c.count(3), Some((2, false)));
    }
}
