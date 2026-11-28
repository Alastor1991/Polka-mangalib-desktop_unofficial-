//! Поиск сущностей и пользователей. У пользователей свои правила
//! поиска, а состояние звезды сущности относится к вошедшему зрителю.

use libsocial::media::Favorite;
use libsocial::search::{EntityCard, EntityKind, EntityQuery, UserCard, UserQuery};
use libsocial::{Client, Error, Page};

use crate::paging::{Busy, Listing, Section, Ticket};

/// Выборка сохраняет вид сущности, даже если зритель уже сменил вкладку.
#[derive(Debug)]
pub struct EntitySearchRequest(EntityKind, EntityQuery, u32);

impl EntitySearchRequest {
    /// Страница поиска с фильтром, зафиксированным при выдаче метки.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<EntityCard>> {
        client.search_entities(self.0, &self.1, self.2).await
    }
}

/// Поиск и списки сущностей доступны гостю.
#[derive(Debug, Clone)]
pub struct EntitySearch {
    kind: EntityKind,
    query: EntityQuery,
    list: Listing<EntityCard>,
}

impl EntitySearch {
    /// Поиск доступен и гостю: 404 сервер отдаёт только карточке сущности.
    pub fn new(kind: EntityKind, query: EntityQuery) -> Self {
        Self {
            kind,
            query,
            list: Listing::new(),
        }
    }

    /// Смена вида сбрасывает страницы даже при том же поисковом тексте.
    pub fn set_filter(&mut self, kind: EntityKind, query: EntityQuery) {
        if self.kind != kind || self.query != query {
            self.kind = kind;
            self.query = query;
            self.list.reset();
        }
    }

    /// Курсорные ответы с поиском можно листать и без общего числа страниц.
    pub fn list(&self) -> &Listing<EntityCard> {
        &self.list
    }

    /// Клиент проверяет длину текста и допустимость сортировки до выдачи метки,
    /// чтобы неверный фильтр можно было исправить без ожидания ответа.
    pub fn next_request(&mut self) -> libsocial::Result<Option<(Ticket, EntitySearchRequest)>> {
        self.query.to_query(self.kind, 1)?;
        Ok(self
            .list
            .start()
            .map(|(ticket, page)| (ticket, EntitySearchRequest(self.kind, self.query.clone(), page))))
    }

    /// Страница со своей меткой; ответ на прежний фильтр отбрасывается.
    pub fn apply(&mut self, ticket: Ticket, result: libsocial::Result<Page<EntityCard>>) -> libsocial::Result<()> {
        self.list.apply(ticket, result, |card| card.id).map(|_| ())
    }
}

/// Для пути карточки команды особенно важен полный адрес из списка.
#[derive(Debug)]
pub struct EntityRequest(EntityKind, String);

impl EntityRequest {
    /// Если зритель вышел после выдачи запроса, отсутствие входа известно до обращения к сайту.
    pub async fn run(self, client: &Client) -> libsocial::Result<EntityCard> {
        if !client.is_logged_in().await {
            return Err(Error::Unauthorized);
        }
        client.entity(self.0, &self.1).await
    }
}

/// Одно переключение звезды. Повтор мог бы отменить только что выполненное действие.
#[derive(Debug)]
pub struct FavoriteRequest(EntityKind, u64);

impl FavoriteRequest {
    /// Состояние после нажатия берётся из ответа на запись.
    pub async fn run(self, client: &Client) -> libsocial::Result<Favorite> {
        client.toggle_favorite(self.0, self.1).await
    }
}

/// Отдельная карточка нужна и для восстановления звезды после неясного исхода записи.
#[derive(Debug)]
pub struct EntityPage {
    kind: EntityKind,
    slug_url: String,
    logged_in: bool,
    section: Section<EntityCard>,
    toggle: Busy<()>,
}

impl Clone for EntityPage {
    fn clone(&self) -> Self {
        Self {
            kind: self.kind,
            slug_url: self.slug_url.clone(),
            logged_in: self.logged_in,
            // Ответ на запись получит оригинал. Копия узнает состояние из карточки.
            section: if self.is_busy() {
                Section::new()
            } else {
                self.section.clone()
            },
            toggle: self.toggle.clone(),
        }
    }
}

impl EntityPage {
    /// У карточек разных видов бывают одинаковые id.
    pub fn new(kind: EntityKind, slug_url: impl Into<String>, logged_in: bool) -> Self {
        Self {
            kind,
            slug_url: slug_url.into(),
            logged_in,
            section: Section::new(),
            toggle: Busy::new(),
        }
    }

    /// Гостю вместо повтора на 404 нужно предложить вход.
    pub fn needs_login(&self) -> bool {
        !self.logged_in
    }

    /// Звезду рисуют по полю `subscription` готовой карточки.
    pub fn section(&self) -> &Section<EntityCard> {
        &self.section
    }

    /// Пока состояние звезды уточняется записью, кнопку можно отключить.
    pub fn is_busy(&self) -> bool {
        self.section.get().is_some_and(|card| self.toggle.contains(card.id))
    }

    /// Перечитывание после ошибки записи восстанавливает звезду с сервера.
    pub fn start_load(&mut self) -> Option<(Ticket, EntityRequest)> {
        if self.needs_login() || self.is_busy() {
            return None;
        }
        if self.section.get().is_some_and(|card| card.subscription.is_none()) {
            self.section.reset();
        }
        Some((self.section.start()?, EntityRequest(self.kind, self.slug_url.clone())))
    }

    /// Чужую карточку нельзя использовать как цель для записи.
    pub fn loaded(&mut self, ticket: Ticket, result: libsocial::Result<EntityCard>) {
        if !self.section.is_loading() {
            return;
        }
        let unauthorized = matches!(result, Err(Error::Unauthorized));
        self.section.finish(
            ticket,
            result.and_then(|card| {
                if card.id != 0
                    && (card.slug_url == self.slug_url || self.slug_url.parse() == Ok(card.id))
                    && (card.model.is_empty() || card.model == self.kind.model())
                {
                    Ok(card)
                } else {
                    Err(Error::Other(
                        "Пришла другая карточка. Откройте страницу ещё раз.".into(),
                    ))
                }
            }),
        );
        if unauthorized && !self.section.is_loading() {
            self.logged_in = false;
        }
    }

    /// Пока прежнее нажатие в пути, второго переключения не будет.
    pub fn toggle(&mut self) -> Option<(Ticket, FavoriteRequest)> {
        let card = self.section.get()?;
        card.subscription.as_ref()?;
        let id = card.id;
        Some((self.toggle.begin(id, ())?, FavoriteRequest(self.kind, id)))
    }

    /// После ошибки или несовпадения цели оболочка вызывает `start_load`.
    /// Только подтверждённая подписка позволяет переключать звезду снова.
    pub fn toggle_finished(&mut self, ticket: Ticket, result: libsocial::Result<Favorite>) -> libsocial::Result<()> {
        let Some((id, ())) = self.toggle.end_ticket(ticket) else {
            return Ok(());
        };
        if matches!(result, Err(Error::Unauthorized)) {
            self.logged_in = false;
        }
        let result = result.and_then(|favorite| {
            let Some(subscribed) = favorite.is_subscribed.filter(|_| {
                favorite.source_id == id
                    && (favorite.source_type.is_empty() || favorite.source_type == self.kind.model())
            }) else {
                return Err(Error::Other(
                    "Не удалось подтвердить состояние звезды. Обновите карточку.".into(),
                ));
            };
            if let Some(subscription) = self.section.get_mut().and_then(|card| card.subscription.as_mut()) {
                subscription.is_subscribed = subscribed;
            }
            Ok(())
        });
        if result.is_err() {
            self.section.reset();
        }
        result
    }
}

/// Фильтры списков пользователей отличаются от поиска сущностей.
#[derive(Debug)]
pub struct UserSearchRequest(UserQuery, u32);

impl UserSearchRequest {
    /// Один запрос подходит и для поиска по имени, и для рейтингов.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<UserCard>> {
        client.users(&self.0, self.1).await
    }
}

/// Пользователей можно искать и без входа.
#[derive(Debug, Clone)]
pub struct UserSearch {
    query: UserQuery,
    list: Listing<UserCard>,
}

impl UserSearch {
    /// Пустой запрос открывает список пользователей сайта.
    pub fn new(query: UserQuery) -> Self {
        Self {
            query,
            list: Listing::new(),
        }
    }

    /// Каждый рейтинг и каждый поисковый текст имеют своё листание.
    pub fn set_filter(&mut self, query: UserQuery) {
        if self.query != query {
            self.query = query;
            self.list.reset();
        }
    }

    /// Ответы рейтингов бывают полными уже на первой странице.
    pub fn list(&self) -> &Listing<UserCard> {
        &self.list
    }

    /// Для пользователей клиент принимает и поиск по одному символу.
    pub fn next_request(&mut self) -> Option<(Ticket, UserSearchRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((ticket, UserSearchRequest(self.query.clone(), page)))
    }

    /// Пересечение страниц не дублирует пользователя в списке.
    pub fn apply(&mut self, ticket: Ticket, result: libsocial::Result<Page<UserCard>>) -> libsocial::Result<()> {
        self.list.apply(ticket, result, |user| user.id).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KIND: EntityKind = EntityKind::Team;
    const SLUG: &str = "7--komanda";

    fn card(subscribed: bool) -> EntityCard {
        serde_json::from_value(json!({
            "id": 7, "slug_url": SLUG, "model": "team",
            "subscription": {"is_subscribed": subscribed, "relation": {"id": 17}}
        }))
        .unwrap()
    }

    fn ready() -> EntityPage {
        let mut page = EntityPage::new(KIND, SLUG, true);
        let (ticket, _) = page.start_load().unwrap();
        page.loaded(ticket, Ok(card(false)));
        page
    }

    fn favorite(id: u64, subscribed: bool) -> Favorite {
        Favorite {
            source_id: id,
            source_type: KIND.model().into(),
            is_subscribed: Some(subscribed),
        }
    }

    #[test]
    fn entity_kind_and_query_each_restart_paging() {
        let mut search = EntitySearch::new(KIND, EntityQuery::default());
        for (kind, text) in [(KIND, ""), (KIND, "ёж"), (EntityKind::People, "ёж")] {
            let query = EntityQuery::search(text);
            search.set_filter(kind, query.clone());
            let (ticket, req) = search.next_request().unwrap().unwrap();
            assert_eq!((req.0, req.1, req.2), (kind, query.clone(), 1));
            assert!(search.list().items().is_empty());
            search
                .apply(
                    ticket,
                    Ok(Page {
                        items: vec![card(false)],
                        has_next: true,
                        ..Page::empty()
                    }),
                )
                .unwrap();
            search.set_filter(kind, query);
            assert_eq!(search.next_request().unwrap().unwrap().1.2, 2);
        }
    }

    #[test]
    fn only_entities_reject_one_trimmed_character() {
        let mut search = EntitySearch::new(KIND, EntityQuery::search(" ё "));
        assert!(search.next_request().is_err());
        assert!(!search.list().is_loading());
        for text in ["   ", "ёж"] {
            search.set_filter(KIND, EntityQuery::search(text));
            assert!(search.next_request().unwrap().is_some());
        }
        let mut users = UserSearch::new(UserQuery::search("ё"));
        let (_, UserSearchRequest(query, page)) = users.next_request().unwrap();
        assert_eq!((query.text.as_str(), page), ("ё", 1));
    }

    #[test]
    fn user_query_change_discards_late_page() {
        let mut users = UserSearch::new(UserQuery::default());
        let (first, _) = users.next_request().unwrap();
        users
            .apply(
                first,
                Ok(Page {
                    has_next: true,
                    ..Page::empty()
                }),
            )
            .unwrap();
        let (late, previous) = users.next_request().unwrap();
        assert_eq!(previous.1, 2);
        users.set_filter(UserQuery::search("я"));
        let (own, req) = users.next_request().unwrap();
        assert_eq!((req.0.text.as_str(), req.1), ("я", 1));
        users.apply(late, Err(Error::NotFound)).unwrap();
        assert!(users.list().is_loading());
        users.apply(own, Ok(Page::empty())).unwrap();
        assert!(!users.list().has_next());
    }

    #[test]
    fn guest_can_search_entities_but_card_needs_login() {
        let mut search = EntitySearch::new(KIND, EntityQuery::default());
        let mut page = EntityPage::new(KIND, SLUG, false);
        assert!(search.next_request().unwrap().is_some());
        assert!(page.needs_login() && page.start_load().is_none() && page.toggle().is_none());
        assert!(search.list().is_loading() && !page.section().is_loading());
    }

    #[test]
    fn only_current_unauthorized_card_answer_requires_login() {
        let mut search = EntitySearch::new(KIND, EntityQuery::default());
        let (old, _) = search.next_request().unwrap().unwrap();
        search.set_filter(KIND, EntityQuery::search("ёж"));
        let (own, _) = search.next_request().unwrap().unwrap();
        search.apply(old, Err(Error::Unauthorized)).unwrap();
        assert!(search.list().is_loading());
        assert!(matches!(
            search.apply(own, Err(Error::Unauthorized)),
            Err(Error::Unauthorized)
        ));
        assert!(search.next_request().unwrap().is_some());

        let mut page = EntityPage::new(KIND, SLUG, true);
        let (req, _) = page.start_load().unwrap();
        page.loaded(old, Err(Error::Unauthorized));
        assert!(!page.needs_login() && page.section().is_loading());
        page.loaded(req, Err(Error::Unauthorized));
        assert!(page.needs_login() && page.start_load().is_none());
    }

    #[test]
    fn signed_in_missing_entity_can_retry() {
        let mut page = EntityPage::new(KIND, SLUG, true);
        let (req, _) = page.start_load().unwrap();
        page.loaded(req, Err(Error::NotFound));
        assert!(page.section().error().is_some());
        assert!(!page.needs_login() && page.start_load().is_some());
    }

    #[test]
    fn star_toggle_once_uses_server_state() {
        let mut page = ready();
        for subscribed in [false, true] {
            let (ticket, FavoriteRequest(kind, id)) = page.toggle().unwrap();
            assert_eq!((kind, id), (KIND, 7));
            assert!(page.is_busy() && page.toggle().is_none() && page.start_load().is_none());
            assert!(
                !page
                    .section()
                    .get()
                    .unwrap()
                    .subscription
                    .as_ref()
                    .unwrap()
                    .is_subscribed
            );
            page.toggle_finished(ticket, Ok(favorite(id, subscribed))).unwrap();
            let star = page.section().get().unwrap().subscription.as_ref().unwrap();
            assert_eq!(star.is_subscribed, subscribed);
            assert_eq!(star.relation, Some(json!({"id": 17})));
        }
    }

    #[test]
    fn unknown_toggle_state_requires_reread() {
        for reply in [json!({"source_id": 7}), json!({"source_id": 7, "is_subscribed": null})] {
            let mut page = ready();
            let (ticket, _) = page.toggle().unwrap();
            let favorite = serde_json::from_value(reply).unwrap();
            assert!(page.toggle_finished(ticket, Ok(favorite)).is_err());
            assert!(!page.is_busy() && page.toggle().is_none());
            let (read, _) = page.start_load().unwrap();
            page.loaded(read, Ok(card(true)));
            assert!(page.toggle().is_some());
        }
    }

    #[test]
    fn only_matching_unauthorized_toggle_requires_login() {
        let mut page = ready();
        let (ticket, _) = page.toggle().unwrap();
        page.toggle_finished(Ticket::new(), Err(Error::Unauthorized)).unwrap();
        assert!(!page.needs_login() && page.is_busy());
        assert!(matches!(
            page.toggle_finished(ticket, Err(Error::Unauthorized)),
            Err(Error::Unauthorized)
        ));
        assert!(page.needs_login() && !page.is_busy());
        assert!(page.toggle().is_none() && page.start_load().is_none());
    }

    #[test]
    fn star_error_requires_successful_reread() {
        let mut page = ready();
        let (ticket, _) = page.toggle().unwrap();
        assert!(page.toggle_finished(ticket, Err(Error::NotFound)).is_err());
        assert!(!page.is_busy() && page.toggle().is_none());
        let (read, _) = page.start_load().unwrap();
        assert!(page.toggle().is_none());
        page.loaded(read, Err(Error::NotFound));
        assert!(page.toggle().is_none());
        for partial in [
            json!({"id": 7, "slug_url": SLUG}),
            json!({"id": 7, "slug_url": SLUG, "subscription": {}}),
        ] {
            let (read, _) = page.start_load().unwrap();
            page.loaded(read, Ok(serde_json::from_value(partial).unwrap()));
            assert_eq!(page.section().get().unwrap().id, 7);
            assert!(page.toggle().is_none());
        }
        let (retry, _) = page.start_load().unwrap();
        page.loaded(retry, Ok(card(true)));
        assert!(
            page.section()
                .get()
                .unwrap()
                .subscription
                .as_ref()
                .unwrap()
                .is_subscribed
        );
        assert!(page.toggle().is_some());
    }

    #[test]
    fn matching_odd_favorite_ends_toggle() {
        let mut page = ready();
        let (ticket, _) = page.toggle().unwrap();
        assert!(page.toggle_finished(ticket, Ok(favorite(8, true))).is_err());
        assert!(!page.is_busy() && page.toggle().is_none());
        assert!(page.start_load().is_some());
    }

    #[test]
    fn clone_drops_toggle_and_rejects_original_answer() {
        let mut original = ready();
        let (old, _) = original.toggle().unwrap();
        let mut copy = original.clone();
        assert!(!copy.is_busy() && copy.toggle().is_none());
        let (read, _) = copy.start_load().unwrap();
        copy.loaded(read, Ok(card(false)));
        let (own, _) = copy.toggle().unwrap();
        copy.toggle_finished(old, Err(Error::NotFound)).unwrap();
        assert!(copy.is_busy() && original.is_busy());
        copy.toggle_finished(own, Ok(favorite(7, true))).unwrap();
        assert!(
            copy.section()
                .get()
                .unwrap()
                .subscription
                .as_ref()
                .unwrap()
                .is_subscribed
        );
        assert!(
            !original
                .section()
                .get()
                .unwrap()
                .subscription
                .as_ref()
                .unwrap()
                .is_subscribed
        );
    }
}
