//! Подборки. Лента помнит условия листания, страница отвечает за голос и удаление,
//! а редактор хранит правки отдельно от последней подтверждённой формы.

use libsocial::collections::{
    Collection, CollectionBrief, CollectionDraft, CollectionKind, CollectionVotes, CollectionsQuery, DraftBlock,
    DraftItem,
};
use libsocial::comments::{Vote, Votes};
use libsocial::{Client, Error, Page};

use crate::comments::toggle_vote;
use crate::paging::{Busy, Listing, Pending, Section, Ticket};

/// Условия одной страницы фиксируются до передачи запроса оболочке.
#[derive(Debug)]
pub struct FeedRequest(CollectionsQuery);

impl FeedRequest {
    /// Один запрос поддерживает и общую ленту, и обе вкладки пользователя.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<CollectionBrief>> {
        client.collections(&self.0).await
    }
}

/// Лента с общими фильтрами для каталога, своих и избранных подборок.
#[derive(Debug, Clone, Default)]
pub struct CollectionFeed {
    query: CollectionsQuery,
    list: Listing<CollectionBrief>,
}

impl CollectionFeed {
    /// Для вкладок профиля подходит фильтр `CollectionsQuery::of_user`.
    pub fn new(query: CollectionsQuery) -> Self {
        let mut feed = Self::default();
        feed.set_filter(query);
        feed
    }

    /// Короткий поиск равен пустому. Номер страницы определяет само листание.
    pub fn set_filter(&mut self, mut query: CollectionsQuery) {
        let text = query.text.trim();
        query.text = if text.chars().count() >= 2 {
            text.to_owned()
        } else {
            String::new()
        };
        query.page = 1;
        let old = &self.query;
        if old.sort != query.sort
            || old.order != query.order
            || old.text != query.text
            || old.sites != query.sites
            || old.kind != query.kind
            || old.user_id != query.user_id
            || old.favorites != query.favorites
            || old.limit != query.limit
        {
            self.query = query;
            self.reload();
        }
    }

    /// Обновление сохраняет фильтр и отзывает метку прежних страниц.
    pub fn reload(&mut self) {
        self.list.reset();
    }

    /// По состоянию списка оболочка показывает строки и кнопку продолжения.
    pub fn list(&self) -> &Listing<CollectionBrief> {
        &self.list
    }

    /// Следующую страницу можно запросить после ответа на предыдущую.
    pub fn next_request(&mut self) -> Option<(Ticket, FeedRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            FeedRequest(CollectionsQuery {
                page,
                ..self.query.clone()
            }),
        ))
    }

    /// При сдвиге страниц одна и та же подборка остаётся в ленте один раз.
    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<CollectionBrief>, E>) -> Result<(), E> {
        self.list.apply(ticket, result, |row| row.id).map(|_| ())
    }
}

/// Чтение полной подборки для страницы, открытой по её id.
#[derive(Debug)]
pub struct CollectionRequest(u64);

impl CollectionRequest {
    /// Блоки и автор приходят только при чтении отдельной подборки.
    pub async fn run(self, client: &Client) -> libsocial::Result<Collection> {
        client.collection(self.0).await
    }
}

#[derive(Debug, Clone, Copy)]
enum Action {
    Vote(Vote),
    Delete,
}

/// Запись для одной подборки. Повтор переключил бы голос обратно.
#[derive(Debug)]
pub struct CollectionStep {
    id: u64,
    action: Action,
}

impl CollectionStep {
    /// После повторного DELETE уже удалённая подборка даёт тот же результат для страницы.
    pub async fn run(self, client: &Client) -> libsocial::Result<()> {
        match self.action {
            Action::Vote(vote) => client.vote_collection(self.id, vote).await,
            Action::Delete => deleted(client.delete_collection(self.id).await),
        }
    }
}

fn deleted(result: libsocial::Result<()>) -> libsocial::Result<()> {
    match result {
        Err(Error::NotFound) => Ok(()),
        other => other,
    }
}

/// Страница одной подборки. Голос виден сразу, удаление только после подтверждения.
#[derive(Debug)]
pub struct CollectionPage {
    id: u64,
    section: Section<Collection>,
    busy: Busy<Action>,
    // Снимок теряет силу при перечитывании, но сам запрос всё ещё в пути.
    before: Option<CollectionVotes>,
    gone: bool,
}

impl Clone for CollectionPage {
    fn clone(&self) -> Self {
        let mut section = self.section.clone();
        if let (Some(before), Some(collection)) = (&self.before, section.get_mut()) {
            collection.brief.votes.clone_from(before);
        }
        Self {
            id: self.id,
            section,
            busy: self.busy.clone(),
            before: None,
            gone: self.gone,
        }
    }
}

impl CollectionPage {
    /// Две страницы одного id независимо принимают свои ответы.
    pub fn new(id: u64) -> Self {
        Self {
            id,
            section: Section::new(),
            busy: Busy::new(),
            before: None,
            gone: false,
        }
    }

    /// Раздел даёт оболочке также состояние загрузки и текст ошибки.
    pub fn section(&self) -> &Section<Collection> {
        &self.section
    }

    /// Оболочка может закрыть страницу после подтверждённого удаления.
    pub fn is_gone(&self) -> bool {
        self.gone
    }

    /// Удаление и голос ждут завершения предыдущей записи этой страницы.
    pub fn is_busy(&self) -> bool {
        self.busy.contains(self.id)
    }

    /// Снимок голоса относится только к прежнему содержимому раздела.
    /// Если голос или удаление ещё в пути, оболочка повторяет `start_load` после `finish`.
    pub fn reload(&mut self) {
        self.before = None;
        self.section.reset();
    }

    /// Пока голос или удаление в пути, чтение могло бы вернуть прежнее состояние.
    /// Оболочка повторяет `start_load` после `finish`. Удалённую подборку страница больше не запрашивает.
    pub fn start_load(&mut self) -> Option<(Ticket, CollectionRequest)> {
        if self.gone || self.is_busy() {
            return None;
        }
        Some((self.section.start()?, CollectionRequest(self.id)))
    }

    /// Чужую подборку в ответе со своей меткой можно перечитать после ошибки.
    pub fn loaded(&mut self, ticket: Ticket, result: libsocial::Result<Collection>) {
        let result = result.and_then(|collection| {
            if collection.brief.id == self.id {
                Ok(collection)
            } else {
                Err(Error::Other("Пришла другая подборка. Обновите страницу.".into()))
            }
        });
        self.section.finish(ticket, result);
    }

    /// Сервер отвечает без счётчиков, поэтому до ответа показываем результат переключения.
    pub fn vote(&mut self, vote: Vote) -> Option<(Ticket, CollectionStep)> {
        let counts = &mut self.section.get_mut()?.brief.votes;
        let action = Action::Vote(vote);
        let ticket = self.busy.begin(self.id, action)?;
        self.before = Some(counts.clone());
        let mut votes = Votes {
            up: counts.up,
            down: counts.down,
            user: counts.user,
        };
        toggle_vote(&mut votes, vote);
        *counts = CollectionVotes {
            up: votes.up,
            down: votes.down,
            user: votes.user,
        };
        Some((ticket, CollectionStep { id: self.id, action }))
    }

    /// Id вошедшего пользователя нужен для проверки авторства до удаления.
    pub fn delete(&mut self, viewer_id: u64) -> Option<(Ticket, CollectionStep)> {
        let collection = self.section.get()?;
        let owner = collection
            .brief
            .user_id
            .or_else(|| collection.user.as_ref().map(|user| user.id));
        if viewer_id == 0 || owner != Some(viewer_id) {
            return None;
        }
        let ticket = self.busy.begin(self.id, Action::Delete)?;
        Some((
            ticket,
            CollectionStep {
                id: self.id,
                action: Action::Delete,
            },
        ))
    }

    /// Ошибка голоса возвращает только счётчики, относящиеся к той же загрузке.
    /// Если чтение было отложено до ответа, после `finish` оболочка снова вызывает `start_load`.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<(), E>) -> Result<(), E> {
        let Some(action) = self.busy.end(ticket, self.id) else {
            return Ok(());
        };
        match action {
            Action::Vote(_) => {
                if let Some(before) = self.before.take()
                    && result.is_err()
                    && let Some(c) = self.section.get_mut()
                {
                    c.brief.votes = before;
                }
            }
            Action::Delete if result.is_ok() => {
                self.gone = true;
                self.reload();
            }
            Action::Delete => {}
        }
        result
    }
}

/// Снимок формы. После создания адрес для правки берётся из ответа сервера.
#[derive(Debug)]
pub struct CollectionSave {
    id: Option<u64>,
    draft: CollectionDraft,
}

impl CollectionSave {
    /// Создание выдаётся один раз, так как повторный POST создал бы ещё одну подборку.
    pub async fn run(self, client: &Client) -> libsocial::Result<u64> {
        match self.id {
            Some(id) => client.update_collection(id, &self.draft).await,
            None => client.create_collection(&self.draft).await,
        }
    }
}

fn accepts(kind: CollectionKind, item_type: &str) -> bool {
    match kind {
        CollectionKind::Titles => matches!(item_type, "manga" | "anime"),
        CollectionKind::Character | CollectionKind::People => item_type == kind.as_str(),
    }
}

/// Форма хранит отдельно отправленный снимок, чтобы ответ не затёр новый ввод.
#[derive(Debug, Clone)]
pub struct CollectionEditor {
    id: Option<u64>,
    lost: bool,
    saved: CollectionDraft,
    /// Поля для оболочки. Для смены вида перед наполнением блоков служит `set_kind`.
    pub draft: CollectionDraft,
    // Вид, выбранный при пустых блоках. Прямая правка полей не обходит проверку при отправке.
    item_kind: CollectionKind,
    pending: Pending<CollectionDraft>,
}

impl CollectionEditor {
    /// Новая подборка ещё не сохранена, даже если название уже задано.
    pub fn new(kind: CollectionKind, name: impl Into<String>) -> Self {
        let draft = CollectionDraft::new(kind, name);
        Self {
            id: None,
            lost: false,
            saved: draft.clone(),
            draft,
            item_kind: kind,
            pending: Pending(None),
        }
    }

    /// Берём приватность из ответа владельцу, чтобы правка сохранила доступ к подборке.
    /// Копируем описание целиком, чтобы при переименовании сохранились картинки.
    pub fn from_collection(collection: &Collection) -> Self {
        let brief = &collection.brief;
        let draft = CollectionDraft {
            name: brief.name.clone(),
            kind: brief.kind,
            description: collection.description.clone(),
            attachments: collection.attachments.clone(),
            private: brief.private,
            adult: brief.adult,
            interactive: brief.interactive,
            spoiler: brief.spoiler,
            blocks: collection
                .blocks
                .iter()
                .map(|block| DraftBlock {
                    uuid: block.uuid.clone(),
                    name: block.name.clone(),
                    items: block
                        .items
                        .iter()
                        .map(|item| DraftItem {
                            item_id: item.item_id,
                            item_type: item.item_type.clone(),
                            comment: item.comment.clone().unwrap_or_default(),
                        })
                        .collect(),
                })
                .collect(),
        };
        Self {
            id: Some(brief.id),
            lost: false,
            saved: draft.clone(),
            draft,
            item_kind: brief.kind,
            pending: Pending(None),
        }
    }

    /// После первого сохранения оболочка может открыть созданную подборку по id.
    pub fn id(&self) -> Option<u64> {
        self.id
    }

    /// Сервер подтвердил создание без пригодного id. Чтобы не создать копию,
    /// оболочка предлагает открыть подборку из списка своих подборок.
    pub fn is_lost(&self) -> bool {
        self.lost
    }

    /// Новая форма ещё не сохранена, существующая сравнивается с подтверждённым снимком.
    pub fn is_dirty(&self) -> bool {
        let a = &self.draft;
        let b = &self.saved;
        self.id.is_none()
            || a.kind != b.kind
            || a.name != b.name
            || a.description != b.description
            || a.attachments != b.attachments
            || a.private != b.private
            || a.spoiler != b.spoiler
            || a.interactive != b.interactive
            || a.adult != b.adult
            || a.blocks != b.blocks
    }

    /// Повторное нажатие «Сохранить» ждёт ответа на первый запрос.
    pub fn is_saving(&self) -> bool {
        self.pending.is_busy()
    }

    /// Пустые блоки можно оставить при смене вида. Заполненные надо сначала очистить.
    pub fn set_kind(&mut self, kind: CollectionKind) -> bool {
        if self.draft.blocks.iter().any(|b| !b.items.is_empty()) {
            return false;
        }
        self.draft.kind = kind;
        self.item_kind = kind;
        true
    }

    /// Тип взятой в блок карточки проверяется до изменения черновика.
    pub fn add_item(&mut self, block: usize, item: DraftItem) -> bool {
        if !accepts(self.draft.kind, &item.item_type) || block >= self.draft.blocks.len() {
            return false;
        }
        if self.draft.kind != self.item_kind && !self.set_kind(self.draft.kind) {
            return false;
        }
        self.draft.blocks[block].items.push(item);
        true
    }

    /// При прямой правке блоков оболочкой те же ограничения действуют и перед записью.
    /// После создания без пригодного id повторный запрос мог бы создать ещё одну подборку.
    pub fn start_save(&mut self) -> Option<(Ticket, CollectionSave)> {
        let draft = &self.draft;
        if self.lost
            || self.is_saving()
            || !self.is_dirty()
            || draft.check().is_err()
            || draft
                .blocks
                .iter()
                .flat_map(|b| &b.items)
                .any(|i| draft.kind != self.item_kind || !accepts(draft.kind, &i.item_type))
        {
            return None;
        }
        self.item_kind = draft.kind;
        let ticket = self.pending.start(draft.clone())?;
        Some((
            ticket,
            CollectionSave {
                id: self.id,
                draft: draft.clone(),
            },
        ))
    }

    /// Посторонний id не меняет адрес следующей записи. Правки после отправки остаются в форме.
    /// Нулевой id в ответе на создание блокирует дальнейшую запись, чтобы избежать дубликата.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<u64, E>) -> Result<(), E> {
        let Some(mut sent) = self.pending.finish(ticket) else {
            return Ok(());
        };
        let id = result?;
        if id == 0 && self.id.is_none() {
            self.lost = true;
        } else if id != 0 && self.id.is_none_or(|current| current == id) {
            self.id = Some(id);
            if self.draft.name == sent.name {
                self.draft.name = sent.name.trim().to_owned();
            }
            sent.name = sent.name.trim().to_owned();
            self.saved = sent;
        }
        Ok(())
    }

    /// Для новой формы откат возвращает начальные значения, для открытой – последнее сохранение.
    pub fn revert(&mut self) {
        self.draft.clone_from(&self.saved);
        self.item_kind = self.draft.kind;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsocial::Site;
    use libsocial::collections::CollectionSort;
    use libsocial::listing::SortOrder;
    use serde_json::{from_value, json};

    fn collection(id: u64) -> Collection {
        from_value(json!({"id": id, "name": "Подборка", "user_id": 8, "votes": {"up": 4, "down": 2}})).unwrap()
    }

    fn rows(ids: &[u64], has_next: bool) -> Page<CollectionBrief> {
        let mut page = Page::empty();
        page.items = ids.iter().map(|id| collection(*id).brief).collect();
        page.has_next = has_next;
        page
    }

    fn loaded_page() -> CollectionPage {
        let mut page = CollectionPage::new(3);
        let (ticket, request) = page.start_load().unwrap();
        assert_eq!(request.0, 3);
        page.loaded(ticket, Ok(collection(3)));
        page
    }

    fn counts(page: &CollectionPage) -> (u64, u64, Option<Vote>) {
        let votes = &page.section().get().unwrap().brief.votes;
        (votes.up, votes.down, votes.user)
    }

    fn item(item_type: &str) -> DraftItem {
        DraftItem {
            item_id: 42,
            item_type: item_type.into(),
            comment: String::new(),
        }
    }

    #[test]
    fn feed_pages_and_user_filters() {
        let mut feed = CollectionFeed::default();
        for favorites in [false, true] {
            feed.set_filter(CollectionsQuery {
                page: 99,
                limit: 20,
                sort: Some(CollectionSort::Popular),
                order: Some(SortOrder::Asc),
                text: " ёж ".into(),
                sites: vec![Site::MangaLib, Site::AnimeLib],
                kind: Some(CollectionKind::Titles),
                ..CollectionsQuery::of_user(8, favorites)
            });
            let (ticket, FeedRequest(q)) = feed.next_request().unwrap();
            assert_eq!((q.page, q.limit, q.user_id, q.favorites), (1, 20, Some(8), favorites));
            assert_eq!(
                (q.sort, q.order, q.kind),
                (
                    Some(CollectionSort::Popular),
                    Some(SortOrder::Asc),
                    Some(CollectionKind::Titles)
                )
            );
            assert_eq!(q.sites, [Site::MangaLib, Site::AnimeLib]);
            assert_eq!(q.text, "ёж");
            assert!(feed.next_request().is_none());
            feed.apply::<()>(ticket, Ok(rows(&[1, 2], true))).unwrap();
            let (ticket, req) = feed.next_request().unwrap();
            assert_eq!(req.0.page, 2);
            feed.apply::<()>(ticket, Ok(rows(&[2, 3], false))).unwrap();
            assert_eq!(feed.list().items().iter().map(|c| c.id).collect::<Vec<_>>(), [1, 2, 3]);
            assert!(feed.next_request().is_none());
        }
    }

    #[test]
    fn short_search_is_empty() {
        let mut feed = CollectionFeed::new(CollectionsQuery {
            text: "  я  ".into(),
            ..Default::default()
        });
        let (ticket, req) = feed.next_request().unwrap();
        assert!(req.0.text.is_empty());
        feed.set_filter(CollectionsQuery::default());
        assert!(feed.list().is_loading());
        feed.apply::<()>(ticket, Ok(rows(&[], false))).unwrap();
        assert!(!feed.list().is_loading());
    }

    #[test]
    fn feed_ignores_old_filter_and_foreign_ticket() {
        let mut feed = CollectionFeed::default();
        let (old, _) = feed.next_request().unwrap();
        let mut copy = feed.clone();
        let (foreign, _) = copy.next_request().unwrap();
        feed.set_filter(CollectionsQuery::of_user(7, true));
        let (fresh, _) = feed.next_request().unwrap();
        feed.apply::<()>(old, Ok(rows(&[1], false))).unwrap();
        feed.apply(foreign, Err("сеть")).unwrap();
        assert!(feed.list().is_loading());
        assert!(feed.list().items().is_empty());
        feed.apply::<()>(fresh, Ok(rows(&[2], false))).unwrap();
        assert_eq!(feed.list().items()[0].id, 2);
    }

    #[test]
    fn page_load_ignores_stale_and_releases_wrong_id() {
        let mut page = CollectionPage::new(3);
        let (old, _) = page.start_load().unwrap();
        assert!(page.start_load().is_none());
        let mut copy = page.clone();
        let (foreign, _) = copy.start_load().unwrap();
        page.reload();
        let (fresh, _) = page.start_load().unwrap();
        page.loaded(old, Ok(collection(3)));
        page.loaded(foreign, Err(Error::NotFound));
        assert!(page.section().is_loading());
        page.loaded(fresh, Ok(collection(4)));
        assert!(page.section().error().is_some());
        assert!(page.vote(Vote::Up).is_none());
        let (retry, _) = page.start_load().unwrap();
        page.loaded(retry, Ok(collection(3)));
        assert_eq!(page.section().get().unwrap().brief.id, 3);
    }

    #[test]
    fn vote_toggles_replaces_and_rolls_back() {
        let mut page = loaded_page();
        let (up, step) = page.vote(Vote::Up).unwrap();
        assert!(matches!(
            step,
            CollectionStep {
                id: 3,
                action: Action::Vote(Vote::Up)
            }
        ));
        assert!(page.vote(Vote::Down).is_none());
        assert!(page.delete(8).is_none());
        page.finish::<()>(up, Ok(())).unwrap();
        assert_eq!(counts(&page), (5, 2, Some(Vote::Up)));
        let (down, _) = page.vote(Vote::Down).unwrap();
        assert_eq!(counts(&page), (4, 3, Some(Vote::Down)));
        page.finish(up, Err("сеть")).unwrap();
        assert!(page.is_busy());
        assert!(page.finish(down, Err("сеть")).is_err());
        assert_eq!(counts(&page), (5, 2, Some(Vote::Up)));
        let (remove, _) = page.vote(Vote::Up).unwrap();
        assert_eq!(counts(&page), (4, 2, None));
        page.finish::<()>(remove, Ok(())).unwrap();
        assert!(!page.is_busy());
    }

    #[test]
    fn reload_waits_for_vote_answer() {
        for (result, up, user) in [(Ok(()), 5, Some(Vote::Up)), (Err("сеть"), 4, None)] {
            let mut page = loaded_page();
            let (vote, _) = page.vote(Vote::Up).unwrap();
            page.reload();
            assert!(page.start_load().is_none());
            assert_eq!(page.finish(vote, result), result);
            let (load, _) = page.start_load().unwrap();
            let mut fresh = collection(3);
            fresh.brief.votes.down = 21;
            fresh.brief.votes.user = user;
            fresh.brief.votes.up = up;
            page.loaded(load, Ok(fresh));
            assert_eq!(counts(&page), (up, 21, user));
            assert!(page.vote(Vote::Down).is_some());
        }
    }

    #[test]
    fn vote_up_saturates_at_max() {
        let mut page = loaded_page();
        page.section.get_mut().unwrap().brief.votes.up = u64::MAX;
        let (vote, _) = page.vote(Vote::Up).unwrap();
        page.finish::<()>(vote, Ok(())).unwrap();
        assert_eq!(counts(&page), (u64::MAX, 2, Some(Vote::Up)));
    }

    #[test]
    fn page_clone_drops_unconfirmed_vote() {
        let mut page = loaded_page();
        let (original, _) = page.vote(Vote::Up).unwrap();
        let mut copy = page.clone();
        assert_eq!(counts(&copy), (4, 2, None));
        let (other, _) = copy.vote(Vote::Down).unwrap();
        page.finish(other, Err("сеть")).unwrap();
        copy.finish(original, Err("сеть")).unwrap();
        assert!(page.is_busy() && copy.is_busy());
        assert_eq!(counts(&copy), (4, 3, Some(Vote::Down)));
        assert_eq!(counts(&page), (5, 2, Some(Vote::Up)));
    }

    #[test]
    fn delete_owner_once_and_block_reload() {
        let mut page = loaded_page();
        assert!(page.delete(9).is_none());
        let (first, step) = page.delete(8).unwrap();
        assert!(matches!(
            step,
            CollectionStep {
                id: 3,
                action: Action::Delete
            }
        ));
        assert!(page.delete(8).is_none());
        assert!(page.vote(Vote::Up).is_none());
        assert!(!page.is_gone());
        assert!(page.finish(first, Err("сеть")).is_err());
        let (retry, _) = page.delete(8).unwrap();
        page.finish::<()>(first, Ok(())).unwrap();
        assert!(!page.is_gone());
        page.reload();
        assert!(page.start_load().is_none());
        page.finish::<()>(retry, Ok(())).unwrap();
        assert!(page.is_gone() && !page.is_busy());
        assert!(page.section().get().is_none());
        assert!(page.start_load().is_none());
        assert!(page.delete(8).is_none());
    }

    #[test]
    fn delete_replay_accepts_not_found() {
        assert!(deleted(Err(Error::NotFound)).is_ok());
        assert!(deleted(Ok(())).is_ok());
        assert!(matches!(
            deleted(Err(Error::Other("сеть".into()))),
            Err(Error::Other(_))
        ));
    }

    fn items(item_type: &str, ids: std::ops::RangeInclusive<u64>) -> Vec<DraftItem> {
        ids.map(|item_id| DraftItem {
            item_id,
            ..item(item_type)
        })
        .collect()
    }

    fn add_full_block(editor: &mut CollectionEditor, item_type: &str) {
        let mut block = DraftBlock::new("Блок");
        block.items = items(item_type, 1..=15);
        editor.draft.blocks.push(block);
    }

    #[test]
    fn editor_reads_collection_privacy() {
        let collection: Collection = from_value(json!({"id": 3, "private": true})).unwrap();
        assert!(CollectionEditor::from_collection(&collection).draft.private);
    }

    #[test]
    fn editor_preserves_existing_fields_and_order() {
        let description = json!({"type": "doc", "content": [
            {"type": "heading", "attrs": {"level": 2}, "content": [{"type": "text", "text": "Описание"}]},
            {"type": "image", "attrs": {"src": "/cover.jpg"}}
        ]});
        let collection: Collection = from_value(json!({
            "id": 3, "type": "character", "name": "Герои", "adult": true, "interactive": true, "spoiler": true,
            "private": true, "description": description,
            "attachments": [{"id": 7, "name": "image"}],
            "blocks": [{"uuid": "b", "name": "Первый", "items": [
                {"item_type": "character", "item_id": 8, "comment": "Текст"},
                {"item_type": "character", "item_id": 2}]}, {"uuid": "a", "name": "Второй",
                    "items": (10..23).map(|id| json!({"item_type": "character", "item_id": id})).collect::<Vec<_>>()}]
        }))
        .unwrap();
        let mut editor = CollectionEditor::from_collection(&collection);
        assert!(!editor.is_dirty());
        assert!(editor.start_save().is_none());
        editor.draft.name.push('!');
        let (ticket, request) = editor.start_save().unwrap();
        assert_eq!(request.id, Some(3));
        let sent = request.draft;
        assert_eq!(sent.name, "Герои!");
        assert_eq!(sent.kind, CollectionKind::Character);
        assert!(sent.adult && sent.interactive && sent.spoiler && sent.private);
        assert_eq!(sent.description, Some(description));
        assert_eq!(sent.attachments, collection.attachments);
        assert_eq!(sent.blocks.len(), 2);
        assert_eq!(
            (&*sent.blocks[0].uuid, &*sent.blocks[0].name, &*sent.blocks[1].uuid),
            ("b", "Первый", "a")
        );
        let items = &sent.blocks[0].items;
        assert_eq!(
            (items[0].item_id, &*items[0].item_type, &*items[0].comment),
            (8, "character", "Текст")
        );
        assert_eq!((items[1].item_id, &*items[1].comment), (2, ""));
        assert!(editor.finish(ticket, Err("сеть")).is_err());
        assert!(editor.is_dirty());
        editor.revert();
        assert_eq!(editor.draft.name, "Герои");
        assert!(!editor.is_dirty());
    }

    #[test]
    fn validate_name_kind_and_items() {
        let mut editor = CollectionEditor::new(CollectionKind::Titles, "  ");
        assert!(editor.start_save().is_none());
        editor.draft.name = "Мои".into();
        editor.draft.blocks.push(DraftBlock::new("Первый"));
        editor.draft.blocks.push(DraftBlock::new("Второй"));
        assert!(!editor.add_item(2, item("anime")));
        assert!(!editor.add_item(1, item("titles")));
        assert!(editor.add_item(1, item("manga")));
        assert!(editor.add_item(1, item("anime")));
        assert!(!editor.set_kind(CollectionKind::People));
        editor.draft.kind = CollectionKind::People;
        editor.draft.blocks[1].items = items("people", 1..=15);
        assert!(editor.start_save().is_none());
        editor.draft.blocks[1].items.clear();
        assert!(editor.set_kind(CollectionKind::People));
        assert!(!editor.add_item(1, item("character")));
        assert!(editor.add_item(1, item("people")));
        editor.draft.blocks[0].items = items("people", 1..=13);
        assert!(editor.start_save().is_none());
        editor.draft.blocks[0].items.push(item("anime"));
        assert!(editor.start_save().is_none());
        editor.draft.blocks[0].items = items("people", 1..=14);
        editor.draft.name = " мои".into();
        assert!(editor.start_save().is_none());
        editor.draft.name = " 2 подборки".into();
        assert!(editor.start_save().is_some());
    }

    #[test]
    fn create_once_then_update_keeps_later_edits() {
        let mut editor = CollectionEditor::new(CollectionKind::People, " Первая ");
        add_full_block(&mut editor, "people");
        let (create, request) = editor.start_save().unwrap();
        assert!(request.id.is_none());
        editor.draft.name = "Вторая".into();
        editor.draft.private = true;
        assert!(editor.start_save().is_none());
        editor.finish::<()>(create, Ok(7)).unwrap();
        assert_eq!(editor.id(), Some(7));
        assert!(editor.is_dirty());
        let (update, request) = editor.start_save().unwrap();
        assert_eq!(request.id, Some(7));
        assert_eq!(request.draft.name, "Вторая");
        assert!(request.draft.private);
        editor.finish(create, Err("сеть")).unwrap();
        assert!(editor.is_saving());
        editor.finish::<()>(update, Ok(7)).unwrap();
        assert!(!editor.is_dirty());
        editor.revert();
        assert_eq!(editor.draft.name, "Вторая");
    }

    #[test]
    fn odd_save_id_releases_writer() {
        let mut editor = CollectionEditor::new(CollectionKind::Titles, "Мои");
        add_full_block(&mut editor, "manga");
        let (create, _) = editor.start_save().unwrap();
        editor.finish::<()>(create, Ok(0)).unwrap();
        assert_eq!(editor.id(), None);
        assert!(!editor.is_saving());
        assert!(editor.is_lost());
        assert!(editor.start_save().is_none());

        let mut editor = CollectionEditor::from_collection(&collection(7));
        add_full_block(&mut editor, "manga");
        editor.draft.adult = true;
        let (update, _) = editor.start_save().unwrap();
        editor.finish::<()>(update, Ok(8)).unwrap();
        assert!(!editor.is_lost());
        assert!(editor.is_dirty());
        let (_, request) = editor.start_save().unwrap();
        assert_eq!(request.id, Some(7));
        editor.revert();
        assert!(!editor.draft.adult);
    }

    #[test]
    fn editor_clone_ignores_foreign_save() {
        let mut editor = CollectionEditor::new(CollectionKind::Titles, "Мои");
        add_full_block(&mut editor, "manga");
        let (original, _) = editor.start_save().unwrap();
        let mut copy = editor.clone();
        let (foreign, _) = copy.start_save().unwrap();
        editor.finish::<()>(foreign, Ok(7)).unwrap();
        copy.finish::<()>(original, Ok(8)).unwrap();
        assert!(editor.is_saving() && copy.is_saving());
        assert!(editor.id().is_none() && copy.id().is_none());
    }
}
