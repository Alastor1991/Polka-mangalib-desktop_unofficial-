//! Форум. Справочник разделов общий для разных фильтров, а закреплённые темы
//! относятся к той же выборке, что и страницы списка.

use std::collections::HashSet;

use libsocial::comments::{CommentPage, CommentSort, Target, Uploaded};
use libsocial::forum::{
    Discussion, DiscussionDetails, DiscussionQuery, ForumCategory, LikeReply, NewDiscussion, OriginalDiscussion,
};
use libsocial::{Client, Error, Page};

use crate::comments::Thread;
use crate::paging::{Busy, Listing, Pending, Section, Ticket};

/// Имена разделов нужны даже для тем, у которых в списке пришёл пустой `category`.
#[derive(Debug)]
pub struct CategoriesRequest;

impl CategoriesRequest {
    /// Один справочник подходит и для фильтра, и для подписей у тем.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<ForumCategory>> {
        client.forum_categories().await
    }
}

/// Запрос сохраняет фильтр, действовавший в момент перехода к странице.
#[derive(Debug)]
pub struct FeedRequest(DiscussionQuery);

impl FeedRequest {
    /// Номер страницы уже задан списком, оболочке не нужен свой счётчик.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<Discussion>> {
        client.discussions(&self.0).await
    }
}

/// Закреплённые приходят отдельно, поэтому их можно показать до первой страницы.
#[derive(Debug)]
pub struct StickyRequest(DiscussionQuery);

impl StickyRequest {
    /// Клиент учитывает, для каких разделов сайт запрашивает закреплённые.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<Discussion>> {
        client.sticky_discussions(&self.0).await
    }
}

/// Лента форума. Для показа служит `items`, для состояния листания – `list`.
#[derive(Debug, Clone)]
pub struct ForumFeed {
    query: DiscussionQuery,
    list: Listing<Discussion>,
    sticky: Section<Vec<Discussion>>,
    categories: Section<Vec<ForumCategory>>,
}

impl Default for ForumFeed {
    fn default() -> Self {
        Self::new(DiscussionQuery::default())
    }
}

impl ForumFeed {
    /// Номер страницы задаёт листание, в том числе при открытии с готовым фильтром.
    pub fn new(query: DiscussionQuery) -> Self {
        Self {
            query: DiscussionQuery { page: 1, ..query },
            list: Listing::new(),
            sticky: Section::new(),
            categories: Section::new(),
        }
    }

    /// Повторный выбор того же фильтра сохраняет загруженные страницы.
    pub fn set_filter(&mut self, query: DiscussionQuery) {
        let query = DiscussionQuery { page: 1, ..query };
        if query != self.query {
            self.query = query;
            self.reload();
        }
    }

    /// Справочник разделов сохраняется при обновлении тем.
    pub fn reload(&mut self) {
        self.list.reset();
        self.sticky.reset();
    }

    /// По `chatter_category_id` оболочка находит название даже без раздела в самой теме.
    pub fn categories(&self) -> &Section<Vec<ForumCategory>> {
        &self.categories
    }

    /// После ошибки справочник можно запросить снова при открытии форума.
    pub fn start_categories(&mut self) -> Option<(Ticket, CategoriesRequest)> {
        Some((self.categories.start()?, CategoriesRequest))
    }

    /// Ответ прежнего экрана не подменяет справочник открытого форума.
    pub fn categories_loaded(&mut self, ticket: Ticket, result: libsocial::Result<Vec<ForumCategory>>) {
        self.categories.finish(ticket, result);
    }

    /// Состояние закреплённых позволяет повторить только их загрузку.
    pub fn sticky(&self) -> &Section<Vec<Discussion>> {
        &self.sticky
    }

    /// Для закреплённых действует тот же фильтр, что и для первой страницы.
    pub fn start_sticky(&mut self) -> Option<(Ticket, StickyRequest)> {
        Some((self.sticky.start()?, StickyRequest(self.query.clone())))
    }

    /// Ответ для прежнего раздела не меняет порядок тем в новом.
    pub fn sticky_loaded(&mut self, ticket: Ticket, result: libsocial::Result<Vec<Discussion>>) {
        self.sticky.finish(ticket, result);
    }

    /// Оболочка видит, есть ли следующая страница и грузится ли она.
    pub fn list(&self) -> &Listing<Discussion> {
        &self.list
    }

    /// Закреплённая версия темы занимает первое место при любом порядке ответов.
    pub fn items(&self) -> impl Iterator<Item = &Discussion> {
        let mut seen = HashSet::new();
        self.sticky
            .get()
            .into_iter()
            .flatten()
            .chain(self.list.items())
            .filter(move |item| seen.insert(item.id))
    }

    /// После ошибки список повторяет ту же страницу.
    pub fn next_request(&mut self) -> Option<(Ticket, FeedRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            FeedRequest(DiscussionQuery {
                page,
                ..self.query.clone()
            }),
        ))
    }

    /// При сдвиге страниц уже показанная тема сохраняет место в списке.
    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<Discussion>, E>) -> Result<(), E> {
        self.list.apply(ticket, result, |item| item.id).map(|_| ())
    }
}

/// Полный текст с вложениями есть только на странице самой темы.
#[derive(Debug)]
pub struct DiscussionRequest(u64);

impl DiscussionRequest {
    /// Адрес темы остаётся тем же, даже если оболочка уже перешла к другой.
    pub async fn run(self, client: &Client) -> libsocial::Result<DiscussionDetails> {
        client.discussion(self.0).await
    }
}

#[derive(Debug, Clone, Copy)]
enum Action {
    Like,
    Subscription,
}

/// Повторная отправка того же переключателя могла бы отменить действие.
#[derive(Debug)]
pub struct DiscussionStep {
    id: u64,
    action: Action,
}

/// Сервер может подтвердить переключение без нового значения.
#[derive(Debug)]
pub enum DiscussionReply {
    /// Счётчик и, если есть, свой голос нужны для обновления темы.
    Like(Option<LikeReply>),
    /// Состояние подписки может отличаться от ожидаемого после переключения.
    Subscription(Option<bool>),
}

impl DiscussionStep {
    /// Обоим переключателям соответствует один обработчик ответа на странице.
    pub async fn run(self, client: &Client) -> libsocial::Result<DiscussionReply> {
        match self.action {
            Action::Like => client.like_discussion(self.id).await.map(DiscussionReply::Like),
            Action::Subscription => client
                .toggle_discussion_subscription(self.id)
                .await
                .map(DiscussionReply::Subscription),
        }
    }
}

/// Сортировка и номер страницы относятся к дереву, открытому в момент запроса.
#[derive(Debug)]
pub struct CommentsRequest {
    target: Target,
    sort: CommentSort,
    page: u32,
}

impl CommentsRequest {
    /// Корни и ответы приходят вместе для выбранной темы.
    pub async fn run(self, client: &Client) -> libsocial::Result<CommentPage> {
        client.comments(self.target, self.sort, self.page).await
    }
}

/// Тема и её комментарии грузятся независимо. Лайк и подписка видны после ответа.
#[derive(Debug, Clone)]
pub struct DiscussionPage {
    id: u64,
    section: Section<DiscussionDetails>,
    busy: Busy<Action>,
    thread: Thread,
    comments_loading: Pending<()>,
}

impl DiscussionPage {
    /// Метки принадлежат странице, даже если тот же id открыт второй раз.
    pub fn new(id: u64) -> Self {
        Self {
            id,
            section: Section::new(),
            busy: Busy::new(),
            thread: Thread::new(Target::Discussion(id), CommentSort::default()),
            comments_loading: Pending(None),
        }
    }

    /// Кроме самой темы оболочке нужны состояние загрузки и ошибка чтения.
    pub fn section(&self) -> &Section<DiscussionDetails> {
        &self.section
    }

    /// Пока один переключатель ждёт сервера, оба недоступны.
    pub fn is_busy(&self) -> bool {
        self.busy.contains(self.id)
    }

    /// Запросить новые данные можно и во время записи: чтение начнётся после ответа.
    pub fn reload(&mut self) {
        self.section.reset();
    }

    /// Оболочка повторяет вызов после `finish`, чтобы чтение видело результат записи.
    pub fn start_load(&mut self) -> Option<(Ticket, DiscussionRequest)> {
        if self.is_busy() {
            return None;
        }
        Some((self.section.start()?, DiscussionRequest(self.id)))
    }

    /// Если пришла другая тема, оболочка может предложить повторное чтение.
    pub fn loaded(&mut self, ticket: Ticket, result: libsocial::Result<DiscussionDetails>) {
        self.section.finish(
            ticket,
            result.and_then(|details| {
                if details.item.id == self.id {
                    Ok(details)
                } else {
                    Err(Error::Other("Пришла другая тема. Обновите страницу.".into()))
                }
            }),
        );
    }

    fn start_action(&mut self, action: Action) -> Option<(Ticket, DiscussionStep)> {
        self.section.get()?;
        let ticket = self.busy.begin(self.id, action)?;
        Some((ticket, DiscussionStep { id: self.id, action }))
    }

    /// До ответа сохраняем и счётчик, и собственный голос.
    pub fn like(&mut self) -> Option<(Ticket, DiscussionStep)> {
        self.start_action(Action::Like)
    }

    /// Повторное нажатие ждёт подтверждения сервера.
    pub fn toggle_subscription(&mut self) -> Option<(Ticket, DiscussionStep)> {
        self.start_action(Action::Subscription)
    }

    /// При пустом или неожиданном ответе следующее чтение уточнит состояние темы.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<DiscussionReply, E>) -> Result<(), E> {
        let Some(action) = self.busy.end(ticket, self.id) else {
            return Ok(());
        };
        // Ошибка не говорит, переключил ли сервер лайк или подписку. Повтор от
        // старого значения мог бы отменить уже сделанное, поэтому тему перечитываем.
        let reply = match result {
            Ok(reply) => reply,
            Err(e) => {
                self.reload();
                return Err(e);
            }
        };
        let Some(details) = self.section.get_mut() else {
            return Ok(());
        };
        match (action, reply) {
            (Action::Like, DiscussionReply::Like(Some(reply))) => {
                let item = &mut details.item;
                item.votes.up = reply.up;
                item.votes.liked = reply.liked.unwrap_or(!item.votes.liked);
                // При нуле в votes.up сайт показывает запасной счётчик likes.
                item.likes = Some(reply.up);
            }
            (Action::Subscription, DiscussionReply::Subscription(Some(state))) => details.subscribed = state,
            _ => self.reload(),
        }
        Ok(())
    }

    /// Дерево хранит корни и ответы со всех прочитанных страниц.
    pub fn thread(&self) -> &Thread {
        &self.thread
    }

    /// Смена порядка отзывает запрос и начинает дерево с первой страницы.
    pub fn set_sort(&mut self, sort: CommentSort) {
        if self.thread.sort != sort {
            self.thread = Thread::new(Target::Discussion(self.id), sort);
            self.comments_loading = Pending(None);
        }
    }

    /// Новая страница ждёт предыдущую, чтобы корни сохранили порядок сервера.
    pub fn next_comments_request(&mut self) -> Option<(Ticket, CommentsRequest)> {
        let page = self.thread.next_page?;
        let ticket = self.comments_loading.start(())?;
        Some((
            ticket,
            CommentsRequest {
                target: self.thread.target,
                sort: self.thread.sort,
                page,
            },
        ))
    }

    /// После ошибки повторится та же страница, после смены сортировки ответ устарел.
    pub fn apply_comments<E>(&mut self, ticket: Ticket, result: Result<CommentPage, E>) -> Result<(), E> {
        if self.comments_loading.finish(ticket).is_some() {
            self.thread.add_page(result?);
        }
        Ok(())
    }
}

/// Снимок формы для одного сохранения. Адрес правки известен только после создания.
#[derive(Debug)]
pub struct DiscussionSave {
    id: Option<u64>,
    draft: NewDiscussion,
}

impl DiscussionSave {
    /// При правке id известен заранее, при создании его может не оказаться в ответе.
    pub async fn run(self, client: &Client) -> libsocial::Result<Option<u64>> {
        match self.id {
            Some(id) => client.edit_discussion(id, &self.draft).await.map(|()| Some(id)),
            None => client.create_discussion(&self.draft).await,
        }
    }
}

/// Файлы одной загрузки принадлежат той форме, которая выдала запрос.
pub struct ImagesRequest(Vec<(String, Vec<u8>)>);

impl ImagesRequest {
    /// Сервер возвращает имена, по которым редактор затем сошлётся на вложения.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<Uploaded>> {
        client.upload_discussion_images(self.0).await
    }
}

/// Черновик темы переживает сохранение: ответ подтверждает только отправленные поля.
#[derive(Debug, Clone)]
pub struct DiscussionEditor {
    id: Option<u64>,
    lost: bool,
    saved: NewDiscussion,
    /// Оболочка может продолжать ввод, пока сервер сохраняет предыдущие правки.
    pub draft: NewDiscussion,
    saving: Pending<NewDiscussion>,
    // После отката ждём завершения загрузки, но больше не добавляем её картинки.
    uploading: Pending<bool>,
}

impl DiscussionEditor {
    /// Начальную форму новой темы можно сохранить без дополнительных правок.
    pub fn new(mut draft: NewDiscussion) -> Self {
        draft.original = None;
        Self::with_id(None, draft)
    }

    fn with_id(id: Option<u64>, draft: NewDiscussion) -> Self {
        Self {
            id,
            lost: false,
            saved: draft.clone(),
            draft,
            saving: Pending(None),
            uploading: Pending(None),
        }
    }

    /// Правку открываем автору. Прежние вложения нужны и при замене одного названия.
    pub fn from_discussion(details: &DiscussionDetails, viewer_id: u64) -> Option<Self> {
        let item = &details.item;
        if viewer_id == 0 || item.user.as_ref().map(|user| user.id) != Some(viewer_id) {
            return None;
        }
        let draft = NewDiscussion {
            title: item.title.clone(),
            category_id: item
                .chatter_category_id
                .or_else(|| item.category.as_ref().map(|c| c.id))
                .unwrap_or_default(),
            yaoi: item.yaoi,
            source: details.source.or_else(|| details.relation.as_ref()?.source()),
            text: details.content.clone(),
            original: OriginalDiscussion::from_details(details),
            images: details.attachments.clone(),
        };
        Some(Self::with_id(Some(item.id), draft))
    }

    /// Адрес для перехода к теме появляется после подтверждения создания.
    pub fn id(&self) -> Option<u64> {
        self.id
    }

    /// После создания без id оболочка предлагает найти тему в «Моих темах».
    pub fn is_lost(&self) -> bool {
        self.lost
    }

    /// Новую тему ещё предстоит создать, а у сохранённой сравниваем все поля формы.
    pub fn is_dirty(&self) -> bool {
        let a = &self.draft;
        let b = &self.saved;
        (self.id.is_none() && !self.lost)
            || a.title != b.title
            || a.category_id != b.category_id
            || a.yaoi != b.yaoi
            || a.source != b.source
            || a.text != b.text
            || a.images != b.images
    }

    /// Пока форма сохраняется, повтор мог бы создать ещё одну тему.
    pub fn is_saving(&self) -> bool {
        self.saving.is_busy()
    }

    /// Сохранение ждёт вложения, чтобы ни одно не пропало из отправленной формы.
    pub fn is_uploading(&self) -> bool {
        self.uploading.is_busy()
    }

    /// Сайт разрешает пустой текст, если есть название и выбран раздел.
    pub fn start_save(&mut self) -> Option<(Ticket, DiscussionSave)> {
        if self.lost
            || self.is_saving()
            || self.is_uploading()
            || !self.is_dirty()
            || self.draft.title.trim().is_empty()
            || self.draft.category_id == 0
        {
            return None;
        }
        let mut sent = self.draft.clone();
        sent.original = Some(sent.original_for_save());
        let ticket = self.saving.start(sent.clone())?;
        Some((
            ticket,
            DiscussionSave {
                id: self.id,
                draft: sent,
            },
        ))
    }

    /// Даже неожиданный id завершает запись. Создание без адреса нельзя повторять.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<Option<u64>, E>) -> Result<(), E> {
        let Some(mut sent) = self.saving.finish(ticket) else {
            return Ok(());
        };
        let id = result?.filter(|id| *id != 0);
        if self.id.is_some() && self.id != id {
            return Ok(());
        }
        self.id = id;
        self.lost = id.is_none();
        if self.draft.title == sent.title {
            self.draft.title = sent.title.trim().to_owned();
        }
        sent.title = sent.title.trim().to_owned();
        self.draft.original.clone_from(&sent.original);
        self.saved = sent;
        Ok(())
    }

    /// Загрузки идут по очереди, чтобы картинки сохранили выбранный порядок.
    pub fn start_upload(&mut self, files: Vec<(String, Vec<u8>)>) -> Option<(Ticket, ImagesRequest)> {
        if self.lost || self.is_saving() || files.is_empty() {
            return None;
        }
        Some((self.uploading.start(true)?, ImagesRequest(files)))
    }

    /// Картинки добавляются к текущему черновику, пока пользователь не откатил форму.
    pub fn uploaded<E>(&mut self, ticket: Ticket, result: Result<Vec<Uploaded>, E>) -> Result<(), E> {
        if self.uploading.finish(ticket) == Some(true) {
            self.draft.images.extend(result?);
        }
        Ok(())
    }

    /// Откат возвращает последнюю подтверждённую форму и отзывает ожидаемые картинки.
    pub fn revert(&mut self) {
        self.draft.clone_from(&self.saved);
        if let Some((_, append)) = &mut self.uploading.0 {
            *append = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsocial::forum::{DiscussionSort, DiscussionSource, ForumSection};
    use libsocial::rich::Doc;
    use serde_json::{from_value, json};

    fn topic(id: u64) -> Discussion {
        from_value(json!({
            "id": id, "title": "Тема", "chatter_category_id": 4, "category": {},
            "user": {"id": 7}, "votes": {"up": 8}, "likes": 8, "yaoi": true
        }))
        .unwrap()
    }

    fn rows(ids: &[u64], more: bool) -> Page<Discussion> {
        let mut page = Page::empty();
        page.items = ids.iter().copied().map(topic).collect();
        page.has_next = more;
        page
    }

    fn image(name: &str) -> Uploaded {
        from_value(json!({"name": name})).unwrap()
    }

    fn details(id: u64) -> DiscussionDetails {
        let content_raw = json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Текст"}]},
            {"type": "image", "attrs": {"description": "Рисунок", "images": [{"image": "обложка"}]}},
            {"type": "paragraph", "content": [{"type": "text", "text": "Подпись"}]}
        ]});
        DiscussionDetails {
            item: topic(id),
            content: Doc::from_prosemirror(&content_raw),
            content_raw,
            attachments: vec![image("обложка")],
            attachments_raw: vec![json!({"name": "обложка"})],
            post_id: None,
            relation: None,
            source: Some(DiscussionSource::Manga(12)),
            subscribed: false,
            can_toggle_lock: false,
        }
    }

    fn loaded_page() -> DiscussionPage {
        let mut page = DiscussionPage::new(3);
        let (ticket, req) = page.start_load().unwrap();
        assert_eq!(req.0, 3);
        page.loaded(ticket, Ok(details(3)));
        page
    }

    #[test]
    fn categories_survive_filter_changes() {
        let mut feed = ForumFeed::default();
        let (ticket, _) = feed.start_categories().unwrap();
        let mut copy = feed.clone();
        let (other, _) = copy.start_categories().unwrap();
        feed.set_filter(DiscussionQuery {
            section: ForumSection::Mine,
            ..Default::default()
        });
        feed.categories_loaded(other, Err(Error::NotFound));
        assert!(feed.start_categories().is_none());
        feed.categories_loaded(ticket, Err(Error::NotFound));
        let (retry, _) = feed.start_categories().unwrap();
        feed.categories_loaded(retry, Ok(vec![from_value(json!({"id": 4, "name": "Общее"})).unwrap()]));
        feed.reload();
        let (ticket, _) = feed.next_request().unwrap();
        feed.apply::<()>(ticket, Ok(rows(&[1], false))).unwrap();
        let row = feed.items().next().unwrap();
        let category = &feed.categories().get().unwrap()[0];
        assert!(row.category.is_none());
        assert_eq!(Some(category.id), row.chatter_category_id);
        assert_eq!(category.name, "Общее");
        assert!(feed.start_categories().is_none());
    }

    #[test]
    fn filter_restarts_pages_and_sticky() {
        let mut feed = ForumFeed::default();
        let (first, _) = feed.next_request().unwrap();
        feed.apply::<()>(first, Ok(rows(&[4], true))).unwrap();
        let (old, second) = feed.next_request().unwrap();
        assert_eq!(second.0.page, 2);
        let (old_sticky, _) = feed.start_sticky().unwrap();
        let mut copy = feed.clone();
        let (foreign, _) = copy.next_request().unwrap();
        let (foreign_sticky, _) = copy.start_sticky().unwrap();
        let query = DiscussionQuery {
            sort: DiscussionSort::Updates,
            section: ForumSection::Category(4),
            subscribed: true,
            followed_authors: true,
            title: "  т  ".into(),
            user_id: Some(8),
            source: Some(DiscussionSource::Anime(7)),
            page: 1,
        };
        feed.set_filter(DiscussionQuery {
            page: 9,
            ..query.clone()
        });
        let (fresh, page) = feed.next_request().unwrap();
        let (sticky, pins) = feed.start_sticky().unwrap();
        // Обрезку поиска перед отправкой проверяет libsocial в query_params_follow_site.
        assert_eq!(page.0, query);
        assert_eq!(pins.0, query);
        feed.set_filter(query);
        feed.apply::<()>(old, Ok(rows(&[4], false))).unwrap();
        feed.apply(foreign, Err("сеть")).unwrap();
        feed.sticky_loaded(old_sticky, Ok(vec![topic(4)]));
        feed.sticky_loaded(foreign_sticky, Err(Error::NotFound));
        assert!(feed.next_request().is_none() && feed.start_sticky().is_none());
        assert_eq!(feed.items().count(), 0);
        feed.sticky_loaded(sticky, Ok(vec![topic(1)]));
        feed.apply::<()>(fresh, Ok(rows(&[2], false))).unwrap();
        assert_eq!(feed.items().map(|r| r.id).collect::<Vec<_>>(), [1, 2]);
        feed.set_filter(DiscussionQuery::default());
        assert!(feed.items().next().is_none());
        assert!(feed.start_sticky().is_some());
        assert_eq!(feed.next_request().unwrap().1.0.page, 1);
    }

    #[test]
    fn pinned_copy_wins_in_either_order() {
        for pinned_first in [true, false] {
            let mut feed = ForumFeed::default();
            let (sticky, _) = feed.start_sticky().unwrap();
            let (first, _) = feed.next_request().unwrap();
            let pins = || {
                vec![Discussion {
                    title: "Закреплена".into(),
                    ..topic(2)
                }]
            };
            if pinned_first {
                feed.sticky_loaded(sticky, Ok(pins()));
            }
            feed.apply::<()>(first, Ok(rows(&[1, 2], true))).unwrap();
            if !pinned_first {
                assert_eq!(feed.items().next().unwrap().id, 1);
                feed.sticky_loaded(sticky, Ok(pins()));
            }
            let (second, req) = feed.next_request().unwrap();
            assert_eq!(req.0.page, 2);
            feed.apply::<()>(second, Ok(rows(&[2, 1, 3], false))).unwrap();
            assert_eq!(feed.items().map(|r| r.id).collect::<Vec<_>>(), [2, 1, 3]);
            assert_eq!(feed.items().next().unwrap().title, "Закреплена");
            assert!(feed.next_request().is_none() && feed.start_sticky().is_none());
        }
    }

    #[test]
    fn details_drop_stale_and_release_wrong_id() {
        let mut page = DiscussionPage::new(3);
        let (old, _) = page.start_load().unwrap();
        let (foreign, _) = page.clone().start_load().unwrap();
        assert!(page.like().is_none() && page.toggle_subscription().is_none());
        page.reload();
        let (fresh, _) = page.start_load().unwrap();
        page.loaded(old, Ok(details(3)));
        page.loaded(foreign, Err(Error::NotFound));
        assert!(page.start_load().is_none());
        page.loaded(fresh, Ok(details(4)));
        assert!(page.section().error().is_some());
        let (retry, _) = page.start_load().unwrap();
        page.loaded(retry, Ok(details(3)));
        assert!(page.start_load().is_none());
        assert_eq!(page.section().get().unwrap().item.id, 3);
    }

    #[test]
    fn like_uses_count_and_optional_own_flag() {
        let mut page = loaded_page();
        for (up, liked, expected) in [
            (6, Some(false), false),
            (1, None, true),
            (0, None, false),
            (7, Some(true), true),
        ] {
            let before = page.section().get().unwrap().item.votes;
            let (ticket, step) = page.like().unwrap();
            assert!(matches!(
                step,
                DiscussionStep {
                    id: 3,
                    action: Action::Like
                }
            ));
            assert!(page.like().is_none() && page.toggle_subscription().is_none());
            assert_eq!(page.section().get().unwrap().item.votes, before);
            page.finish::<()>(ticket, Ok(DiscussionReply::Like(Some(LikeReply { up, liked }))))
                .unwrap();
            let item = &page.section().get().unwrap().item;
            assert_eq!((item.votes.up, item.like_count(), item.votes.liked), (up, up, expected));
        }
    }

    #[test]
    fn subscription_uses_server_state() {
        let mut page = loaded_page();
        for state in [false, true, false] {
            let before = page.section().get().unwrap().subscribed;
            let (ticket, step) = page.toggle_subscription().unwrap();
            assert!(matches!(
                step,
                DiscussionStep {
                    id: 3,
                    action: Action::Subscription
                }
            ));
            assert!(page.toggle_subscription().is_none() && page.like().is_none());
            assert_eq!(page.section().get().unwrap().subscribed, before);
            page.finish::<()>(ticket, Ok(DiscussionReply::Subscription(Some(state))))
                .unwrap();
            assert_eq!(page.section().get().unwrap().subscribed, state);
        }
    }

    #[test]
    fn empty_write_replies_require_reread() {
        let mut page = loaded_page();
        for reply in [DiscussionReply::Like(None), DiscussionReply::Subscription(None)] {
            let (ticket, _) = match reply {
                DiscussionReply::Like(_) => page.like(),
                DiscussionReply::Subscription(_) => page.toggle_subscription(),
            }
            .unwrap();
            page.finish::<()>(ticket, Ok(reply)).unwrap();
            assert!(!page.is_busy() && page.section().get().is_none());
            let (load, _) = page.start_load().unwrap();
            page.loaded(load, Ok(details(3)));
        }
    }

    #[test]
    fn write_error_rereads_details() {
        let mut page = loaded_page();
        for like in [true, false] {
            let (ticket, _) = if like { page.like() } else { page.toggle_subscription() }.unwrap();
            assert_eq!(page.finish(ticket, Err("сеть")), Err("сеть"));
            assert!(!page.is_busy() && page.section().get().is_none());
            let (load, _) = page.start_load().unwrap();
            let mut fresh = details(3);
            fresh.subscribed = true;
            page.loaded(load, Ok(fresh));
            assert!(page.section().get().unwrap().subscribed);
        }
    }

    #[test]
    fn reload_waits_for_write() {
        let mut page = loaded_page();
        let (ticket, _) = page.like().unwrap();
        page.reload();
        assert!(page.start_load().is_none());
        page.finish::<()>(
            ticket,
            Ok(DiscussionReply::Like(Some(LikeReply { up: 0, liked: None }))),
        )
        .unwrap();
        let (load, _) = page.start_load().unwrap();
        page.loaded(load, Ok(details(3)));
        let (ticket, _) = page.toggle_subscription().unwrap();
        page.reload();
        assert!(page.start_load().is_none());
        assert_eq!(page.finish(ticket, Err("сеть")), Err("сеть"));
        assert!(page.start_load().is_some());
    }

    #[test]
    fn write_rejects_foreign_ticket_and_releases_odd_reply() {
        let mut page = loaded_page();
        let (ticket, _) = page.like().unwrap();
        let mut copy = page.clone();
        let (foreign, _) = copy.toggle_subscription().unwrap();
        copy.finish(ticket, Err("сеть")).unwrap();
        page.finish(foreign, Err("сеть")).unwrap();
        assert!(page.is_busy() && copy.is_busy());
        page.finish::<()>(ticket, Ok(DiscussionReply::Subscription(Some(true))))
            .unwrap();
        assert!(!page.is_busy() && page.start_load().is_some());
        assert_eq!(copy.finish(foreign, Err("сеть")), Err("сеть"));
        assert!(!copy.is_busy() && copy.section().get().is_none());
        assert!(copy.start_load().is_some());
    }

    fn comments(id: u64, has_next: bool) -> CommentPage {
        CommentPage {
            roots: vec![from_value(json!({"id": id})).unwrap()],
            replies: vec![from_value(json!({"id": id + 100, "parent_comment": id})).unwrap()],
            has_next,
        }
    }

    #[test]
    fn comment_pages_follow_sort_and_ticket() {
        let mut page = DiscussionPage::new(3);
        let (first, req) = page.next_comments_request().unwrap();
        assert_eq!(
            (req.target, req.sort, req.page),
            (Target::Discussion(3), CommentSort::Newest, 1)
        );
        page.apply_comments::<()>(first, Ok(comments(1, true))).unwrap();
        assert_eq!(page.thread().reply_count(1), 1);
        let (old, req) = page.next_comments_request().unwrap();
        assert_ne!(old, first);
        assert_eq!(req.page, 2);
        page.set_sort(CommentSort::Oldest);
        assert!(page.thread().is_empty());
        let (fresh, req) = page.next_comments_request().unwrap();
        assert_eq!((req.sort, req.page), (CommentSort::Oldest, 1));
        let (foreign, _) = page.clone().next_comments_request().unwrap();
        page.set_sort(CommentSort::Oldest);
        page.apply_comments::<()>(old, Ok(comments(2, false))).unwrap();
        page.apply_comments(foreign, Err("сеть")).unwrap();
        assert!(page.next_comments_request().is_none() && page.thread().is_empty());
        assert_eq!(page.apply_comments(fresh, Err("сеть")), Err("сеть"));
        let (retry, req) = page.next_comments_request().unwrap();
        assert_eq!(req.page, 1);
        page.apply_comments::<()>(retry, Ok(comments(3, true))).unwrap();
        let (second, req) = page.next_comments_request().unwrap();
        assert_eq!(req.page, 2);
        page.apply_comments::<()>(second, Ok(comments(4, false))).unwrap();
        assert_eq!(page.thread().len(), 2);
        assert!(page.next_comments_request().is_none());
    }

    fn new_editor() -> DiscussionEditor {
        DiscussionEditor::new(NewDiscussion {
            title: " Тема ".into(),
            category_id: 4,
            yaoi: false,
            source: None,
            text: Doc::default(),
            original: None,
            images: Vec::new(),
        })
    }

    #[test]
    fn own_topic_preserves_editable_fields() {
        let topic = details(3);
        assert!(DiscussionEditor::from_discussion(&topic, 0).is_none());
        assert!(DiscussionEditor::from_discussion(&topic, 8).is_none());
        let mut editor = DiscussionEditor::from_discussion(&topic, 7).unwrap();
        assert!(!editor.is_dirty() && editor.start_save().is_none());
        assert_eq!(editor.draft.title, topic.item.title);
        assert_eq!(editor.draft.category_id, 4);
        assert!(editor.draft.yaoi);
        assert_eq!(editor.draft.source, topic.source);
        assert_eq!(editor.draft.text, topic.content);
        assert_eq!(editor.draft.images, topic.attachments);
        editor.draft.text = Doc::default();
        let (ticket, save) = editor.start_save().unwrap();
        assert_eq!(save.id, Some(3));
        assert_eq!(save.draft.images, topic.attachments);
        assert_eq!(editor.finish(ticket, Err("сеть")), Err("сеть"));
        assert!(editor.is_dirty());
        editor.revert();
        assert_eq!(editor.draft.text, topic.content);
        assert!(!editor.is_dirty());
    }

    #[test]
    fn title_edit_sends_original_body() {
        let topic = details(3);
        let mut editor = DiscussionEditor::from_discussion(&topic, 7).unwrap();
        editor.draft.title.push('!');
        let (_, save) = editor.start_save().unwrap();
        let body = save.draft.body().unwrap();
        assert_eq!(body["title"], "Тема!");
        assert_eq!(body["body"], topic.content_raw);
        assert_eq!(body["attachments"], json!(topic.attachments_raw));
    }

    #[test]
    fn text_edit_survives_second_save() {
        let topic = details(3);
        let mut editor = DiscussionEditor::from_discussion(&topic, 7).unwrap();
        editor.draft.text = Doc::from_plain("Новый текст");
        let (ticket, save) = editor.start_save().unwrap();
        let edited = save.draft.body().unwrap()["body"].clone();
        assert_eq!(edited["content"][0]["content"][0]["text"], "Новый текст");
        assert_eq!(edited["content"][1]["attrs"]["images"], json!([{"image": "обложка"}]));
        editor.finish::<()>(ticket, Ok(Some(3))).unwrap();
        assert!(!editor.is_dirty());
        editor.draft.title.push('!');
        let (_, save) = editor.start_save().unwrap();
        assert_eq!(save.draft.body().unwrap()["body"], edited);
    }

    #[test]
    fn removing_image_after_save_keeps_rebuilt_layout() {
        let topic = details(3);
        let mut editor = DiscussionEditor::from_discussion(&topic, 7).unwrap();
        editor.draft.images.push(image("добавка"));
        let (ticket, first) = editor.start_save().unwrap();
        let first_body = first.draft.body().unwrap();
        let mut expected = first_body["body"].clone();
        let images = expected["content"][2]["attrs"]["images"].as_array_mut().unwrap();
        assert_eq!(
            images.as_slice(),
            &[json!({"image": "обложка"}), json!({"image": "добавка"})]
        );
        images.pop();

        editor.draft.images.pop();
        editor.finish::<()>(ticket, Ok(Some(3))).unwrap();
        let (ticket, second) = editor.start_save().unwrap();
        let body = second.draft.body().unwrap();
        assert_eq!(body["body"], expected);
        assert_ne!(body["body"], topic.content_raw);
        assert_eq!(body["attachments"], json!([first_body["attachments"][0]]));
        editor.finish::<()>(ticket, Ok(Some(3))).unwrap();
        assert!(!editor.is_dirty());
    }

    #[test]
    fn validates_title_and_category() {
        let mut editor = new_editor();
        editor.draft.title = " \n ".into();
        assert!(editor.start_save().is_none());
        editor.draft.title = "Т".into();
        editor.draft.category_id = 0;
        assert!(editor.start_save().is_none());
        editor.draft.category_id = 4;
        assert!(editor.start_save().is_some());
    }

    #[test]
    fn create_once_then_edit_keeps_later_input() {
        let mut editor = new_editor();
        let (create, req) = editor.start_save().unwrap();
        assert!(req.id.is_none());
        editor.draft.title = "Новая".into();
        assert!(editor.start_save().is_none());
        editor.finish::<()>(create, Ok(Some(9))).unwrap();
        assert_eq!(editor.id(), Some(9));
        assert_eq!(editor.draft.title, "Новая");
        assert!(editor.is_dirty());
        let (edit, req) = editor.start_save().unwrap();
        assert_eq!(req.id, Some(9));
        assert_eq!(req.draft.title, "Новая");
        editor.revert();
        assert_eq!(editor.draft.title, "Тема");
        editor.finish::<()>(edit, Ok(Some(9))).unwrap();
        assert!(editor.is_dirty());
        editor.revert();
        assert_eq!(editor.draft.title, "Новая");
        assert!(!editor.is_dirty() && editor.start_save().is_none());
    }

    #[test]
    fn missing_create_id_blocks_another_post() {
        for id in [None, Some(0)] {
            let mut editor = new_editor();
            let (ticket, _) = editor.start_save().unwrap();
            editor.finish::<()>(ticket, Ok(id)).unwrap();
            assert!(editor.is_lost() && !editor.is_saving());
            assert_eq!(editor.id(), None);
            editor.draft.title.push('!');
            editor.revert();
            assert!(editor.start_save().is_none());
        }
    }

    #[test]
    fn foreign_save_and_unexpected_edit_id() {
        let mut editor = new_editor();
        let (ticket, _) = editor.start_save().unwrap();
        let mut copy = editor.clone();
        let (other, _) = copy.start_save().unwrap();
        editor.finish::<()>(other, Ok(Some(8))).unwrap();
        copy.finish(ticket, Err("сеть")).unwrap();
        assert!(editor.is_saving() && copy.is_saving());
        assert_eq!(editor.finish(ticket, Err("сеть")), Err("сеть"));
        let (retry, _) = editor.start_save().unwrap();
        editor.finish::<()>(ticket, Ok(None)).unwrap();
        assert!(editor.is_saving() && !editor.is_lost());
        editor.finish::<()>(retry, Ok(Some(4))).unwrap();
        editor.draft.yaoi = true;
        let (edit, _) = editor.start_save().unwrap();
        editor.finish::<()>(edit, Ok(Some(9))).unwrap();
        assert_eq!(editor.id(), Some(4));
        assert!(editor.is_dirty() && !editor.is_saving());
        assert!(editor.start_save().is_some());
    }

    fn files() -> Vec<(String, Vec<u8>)> {
        vec![("рисунок.png".into(), vec![1])]
    }

    #[test]
    fn uploads_append_in_order_and_wait_for_save() {
        let mut editor = new_editor();
        editor.draft.images.push(image("а"));
        let (upload, req) = editor.start_upload(files()).unwrap();
        assert_eq!(req.0, files());
        assert!(editor.start_upload(files()).is_none() && editor.start_save().is_none());
        editor.draft.images.push(image("б"));
        editor.uploaded::<()>(upload, Ok(vec![image("в"), image("г")])).unwrap();
        assert_eq!(editor.draft.images, [image("а"), image("б"), image("в"), image("г")]);
        let (save, req) = editor.start_save().unwrap();
        assert_eq!(req.draft.images, editor.draft.images);
        assert!(editor.start_upload(files()).is_none());
        editor.finish::<()>(save, Ok(Some(8))).unwrap();
        let (upload, _) = editor.start_upload(files()).unwrap();
        assert_eq!(editor.uploaded(upload, Err("сеть")), Err("сеть"));
        let (retry, _) = editor.start_upload(files()).unwrap();
        editor.uploaded::<()>(retry, Ok(vec![])).unwrap();
        assert!(!editor.is_uploading() && !editor.is_dirty());
    }

    #[test]
    fn upload_after_revert_or_replacement_is_ignored() {
        let mut editor = new_editor();
        let (original, _) = editor.start_upload(files()).unwrap();
        let mut copy = editor.clone();
        let (foreign, _) = copy.start_upload(files()).unwrap();
        copy.uploaded::<()>(original, Ok(vec![image("a")])).unwrap();
        editor.uploaded(foreign, Err("сеть")).unwrap();
        assert!(editor.is_uploading() && copy.is_uploading());
        editor.revert();
        assert!(editor.start_upload(files()).is_none());
        editor.uploaded::<()>(original, Ok(vec![image("б")])).unwrap();
        assert!(editor.draft.images.is_empty() && !editor.is_uploading());
        copy.uploaded::<()>(foreign, Ok(vec![image("в")])).unwrap();
        assert_eq!(copy.draft.images, [image("в")]);
    }
}
