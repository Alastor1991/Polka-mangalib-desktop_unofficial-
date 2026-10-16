//! Всё вокруг тайтла, кроме глав: обложки, статистика, связанные и похожие тайтлы,
//! подписки на ветки и озвучки, персонажи, отзывы. Своя оценка тайтла живёт в
//! `TitlePage`, потому что она часть карточки.
//!
//! Каждый раздел грузится отдельно и только когда экран его открыл (`Section`,
//! `Listing`). Правки показываются сразу, не дожидаясь сервера, и откатываются, если
//! он ответил ошибкой. Голоса устроены, как в `Thread`: метод возвращает прежние
//! голоса для `restore_*`. У подписок одна правка в пути: прежнее состояние экран
//! помнит сам, оболочка сообщает ответ (`*_saved`) или ошибку (`*_failed`).

use std::collections::HashMap;

use libsocial::comments::{Vote, Votes};
use libsocial::media::{
    CharacterRole, CoverImage, Relation, Review, ReviewFilter, Similar, TitleCharacter, TitleStats, VoiceSubscription,
};
use libsocial::models::Branch;
use libsocial::{Client, Page, Site};

use crate::comments::toggle_vote;
use crate::paging::{Listing, Section, Ticket};
use crate::title::TitlePage;

/// Разделы страницы тайтла. Запросы к ним: `covers`, `title_stats`, `relations`,
/// `similar`, `branches`, `voice_subscriptions` у клиента; персонажи и отзывы
/// отдают свои запросы сами.
#[derive(Debug, Clone)]
pub struct Extras {
    pub site: Site,
    pub slug: String,
    pub title_id: u64,
    pub covers: Section<Vec<CoverImage>>,
    pub stats: Section<TitleStats>,
    pub relations: Section<Vec<Relation>>,
    /// Похожие, лучшие по голосам сверху. Голос порядок не меняет, чтобы строка не
    /// уезжала из-под курсора.
    pub similar: Section<Vec<Similar>>,
    /// Ветки перевода с признаком подписки на новые главы. У тайтла с одной веткой
    /// страница их не грузит, поэтому для подписок они грузятся здесь.
    pub branches: Section<Vec<Branch>>,
    /// Подписки на озвучку (манга) или на озвучку и субтитры (аниме). Только с входом.
    pub voices: Section<Vec<VoiceSubscription>>,
    pub characters: Characters,
    pub reviews: Reviews,
    /// Подписки на ветки, запрос по которым в пути, и прежнее состояние.
    branch_before: HashMap<u64, bool>,
    /// Подписки на озвучку до правки, пока запрос в пути.
    voices_before: Option<Vec<VoiceSubscription>>,
}

impl Extras {
    pub fn new(site: Site, slug: &str, title_id: u64) -> Extras {
        Extras {
            site,
            slug: slug.to_string(),
            title_id,
            covers: Section::new(),
            stats: Section::new(),
            relations: Section::new(),
            similar: Section::new(),
            branches: Section::new(),
            voices: Section::new(),
            characters: Characters::new(site, title_id),
            reviews: Reviews::new(ReviewFilter {
                title: Some((site, title_id)),
                ..Default::default()
            }),
            branch_before: HashMap::new(),
            voices_before: None,
        }
    }

    /// Разделы для открытой страницы. Ветки, которые страница уже загрузила, второй
    /// раз не запрашиваются. Подписку на ветку дальше читают и меняют только здесь.
    pub fn of(page: &TitlePage) -> Extras {
        let mut extras = Extras::new(page.site, &page.slug, page.title_id());
        if !page.data.branches.is_empty() && !page.data.offline {
            extras.branches.set(page.data.branches.clone());
        }
        extras
    }

    // --- Похожие ---

    /// Голос за пару похожих сразу, как голос за комментарий в `Thread`. Возвращает
    /// прежние голоса для `restore_similar_votes`, запрос – `Client::vote_similar`.
    pub fn vote_similar(&mut self, id: u64, vote: Vote) -> Option<Votes> {
        let s = self.similar.get_mut()?.iter_mut().find(|s| s.id == id)?;
        Some(toggle_vote(&mut s.votes, vote))
    }

    pub fn restore_similar_votes(&mut self, id: u64, votes: Votes) {
        if let Some(s) = self.similar.get_mut().and_then(|l| l.iter_mut().find(|s| s.id == id)) {
            s.votes = votes;
        }
    }

    /// Пару предложили (`Client::add_similar`): она встаёт в конец списка, если
    /// список уже загружен.
    pub fn add_similar(&mut self, similar: Similar) {
        if let Some(list) = self.similar.get_mut()
            && !list.iter().any(|s| s.id == similar.id)
        {
            list.push(similar);
        }
    }

    // --- Подписка на ветку ---

    /// Переключает подписку на новые главы ветки сразу. `true` – пора отправить
    /// `Client::toggle_branch_subscription`, его ответ отдают в `branch_saved`, ошибку
    /// – в `branch_failed`. Пока запрос по этой ветке в пути, второй не начинается:
    /// сервер переключает подписку, и два запроса подряд вернули бы её обратно.
    pub fn toggle_branch(&mut self, branch_id: u64) -> bool {
        if self.branch_before.contains_key(&branch_id) {
            return false;
        }
        let Some(b) = self.branch_mut(branch_id) else {
            return false;
        };
        let before = b.notify;
        b.notify = !before;
        self.branch_before.insert(branch_id, before);
        true
    }

    /// Ветка из ответа сервера: в ней подтверждённое состояние подписки.
    pub fn branch_saved(&mut self, branch: Branch) {
        self.branch_before.remove(&branch.id);
        if let Some(b) = self.branch_mut(branch.id) {
            b.notify = branch.notify;
        }
    }

    /// Сервер ответил ошибкой: подписка как была.
    pub fn branch_failed(&mut self, branch_id: u64) {
        if let Some(before) = self.branch_before.remove(&branch_id)
            && let Some(b) = self.branch_mut(branch_id)
        {
            b.notify = before;
        }
    }

    fn branch_mut(&mut self, id: u64) -> Option<&mut Branch> {
        self.branches.get_mut()?.iter_mut().find(|b| b.id == id)
    }

    // --- Подписки на озвучку ---

    /// Подписан ли на команду (`0` – любая) с этим типом перевода.
    pub fn voice_subscribed(&self, sub: VoiceSubscription) -> bool {
        self.voices.get().is_some_and(|l| l.contains(&sub))
    }

    /// Включает или выключает одну подписку сразу. Сервер принимает список
    /// целиком, поэтому возвращается новый список для `Client::set_voice_subscriptions`;
    /// ответ отдают в `voices_saved`, ошибку – в `voices_failed`. `None`, если список
    /// не загружен или прежний запрос ещё в пути: тогда ничего не меняется. Пустой
    /// список на сервере снимает все подписки, поэтому без загруженного списка
    /// отправлять нечего.
    pub fn toggle_voice(&mut self, sub: VoiceSubscription) -> Option<Vec<VoiceSubscription>> {
        if self.voices_before.is_some() {
            return None;
        }
        let list = self.voices.get_mut()?;
        let before = list.clone();
        if let Some(at) = list.iter().position(|s| *s == sub) {
            list.remove(at);
        } else {
            list.push(sub);
        }
        let send = list.clone();
        self.voices_before = Some(before);
        Some(send)
    }

    /// Список подписок из ответа сервера.
    pub fn voices_saved(&mut self, list: Vec<VoiceSubscription>) {
        self.voices_before = None;
        self.voices.set(list);
    }

    /// Сервер ответил ошибкой: подписки как были.
    pub fn voices_failed(&mut self) {
        if let Some(before) = self.voices_before.take() {
            self.voices.set(before);
        }
    }
}

/// Запрос страницы персонажей. Выполняет его оболочка через `run`.
#[derive(Debug, Clone)]
pub struct CharactersRequest {
    ticket: Ticket,
    pub site: Site,
    pub title_id: u64,
    pub role: Option<CharacterRole>,
    pub page: u32,
}

impl CharactersRequest {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub async fn run(&self, client: &Client) -> libsocial::Result<Page<TitleCharacter>> {
        client
            .title_characters(self.site, self.title_id, self.role, self.page)
            .await
    }
}

/// Персонажи тайтла по страницам, все или одной роли.
#[derive(Debug, Clone)]
pub struct Characters {
    site: Site,
    title_id: u64,
    role: Option<CharacterRole>,
    list: Listing<TitleCharacter>,
}

impl Characters {
    pub fn new(site: Site, title_id: u64) -> Characters {
        Characters {
            site,
            title_id,
            role: None,
            list: Listing::new(),
        }
    }

    pub fn role(&self) -> Option<CharacterRole> {
        self.role
    }

    /// Другая роль: список с первой страницы.
    pub fn set_role(&mut self, role: Option<CharacterRole>) {
        if self.role != role {
            self.role = role;
            self.list.reset();
        }
    }

    pub fn items(&self) -> &[TitleCharacter] {
        self.list.items()
    }

    pub fn has_next(&self) -> bool {
        self.list.has_next()
    }

    pub fn is_loading(&self) -> bool {
        self.list.is_loading()
    }

    pub fn next_request(&mut self) -> Option<CharactersRequest> {
        let (ticket, page) = self.list.start()?;
        Some(CharactersRequest {
            ticket,
            site: self.site,
            title_id: self.title_id,
            role: self.role,
            page,
        })
    }

    pub fn apply<E>(
        &mut self,
        ticket: Ticket,
        result: Result<Page<TitleCharacter>, E>,
    ) -> Result<&[TitleCharacter], E> {
        self.list.apply(ticket, result, |c| c.card.id)
    }
}

/// Запрос страницы отзывов. Выполняет его оболочка через `run`.
#[derive(Debug, Clone)]
pub struct ReviewsRequest {
    ticket: Ticket,
    pub filter: ReviewFilter,
}

impl ReviewsRequest {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub async fn run(&self, client: &Client) -> libsocial::Result<Page<Review>> {
        client.reviews(&self.filter).await
    }
}

/// Отзывы по страницам: тайтла, пользователя или все, с фильтром и порядком.
#[derive(Debug, Clone)]
pub struct Reviews {
    filter: ReviewFilter,
    list: Listing<Review>,
}

impl Reviews {
    /// Номер страницы в фильтре не нужен: его ведёт список.
    pub fn new(filter: ReviewFilter) -> Reviews {
        Reviews {
            filter,
            list: Listing::new(),
        }
    }

    pub fn filter(&self) -> &ReviewFilter {
        &self.filter
    }

    /// Другой фильтр или порядок: список с первой страницы.
    pub fn set_filter(&mut self, filter: ReviewFilter) {
        self.filter = filter;
        self.list.reset();
    }

    /// Заново с первой страницы, например после своего нового отзыва.
    pub fn reload(&mut self) {
        self.list.reset();
    }

    pub fn items(&self) -> &[Review] {
        self.list.items()
    }

    pub fn has_next(&self) -> bool {
        self.list.has_next()
    }

    pub fn is_loading(&self) -> bool {
        self.list.is_loading()
    }

    pub fn next_request(&mut self) -> Option<ReviewsRequest> {
        let (ticket, page) = self.list.start()?;
        Some(ReviewsRequest {
            ticket,
            filter: ReviewFilter {
                page,
                ..self.filter.clone()
            },
        })
    }

    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<Review>, E>) -> Result<&[Review], E> {
        self.list.apply(ticket, result, |r| r.id)
    }

    /// Голос за отзыв сразу. Возвращает прежние голоса для `restore_votes`, запрос –
    /// `Client::vote_review`.
    pub fn vote(&mut self, id: u64, vote: Vote) -> Option<Votes> {
        let r = self.list.find_mut(|r| r.id == id)?;
        Some(toggle_vote(&mut r.votes, vote))
    }

    pub fn restore_votes(&mut self, id: u64, votes: Votes) {
        if let Some(r) = self.list.find_mut(|r| r.id == id) {
            r.votes = votes;
        }
    }

    /// Убирает удалённый отзыв (`Client::delete_review`).
    pub fn remove(&mut self, id: u64) -> Option<Review> {
        self.list.remove(|r| r.id == id)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn extras() -> Extras {
        Extras::new(Site::MangaLib, "7--t", 7)
    }

    fn page<T>(items: Vec<T>, has_next: bool) -> Page<T> {
        let mut page = Page::empty();
        page.items = items;
        page.has_next = has_next;
        page
    }

    fn similar(id: u64, up: u64) -> Similar {
        serde_json::from_value(
            json!({"id": id, "similar": "по жанрам", "media": {"id": id + 100, "name": "x", "slug_url": "x"},
            "votes": {"up": up, "down": 0, "user": null}}),
        )
        .unwrap()
    }

    fn load<T>(section: &mut Section<T>, value: T) {
        let ticket = section.start().unwrap();
        section.finish::<&str>(ticket, Ok(value));
    }

    #[test]
    fn similar_votes_and_rollback() {
        let mut e = extras();
        // Пока список не загружен, голосовать не за что.
        assert!(e.vote_similar(1, Vote::Up).is_none());
        load(&mut e.similar, vec![similar(1, 5), similar(2, 1)]);
        let before = e.vote_similar(1, Vote::Up).unwrap();
        assert_eq!(e.similar.get().unwrap()[0].votes.up, 6);
        e.restore_similar_votes(1, before);
        assert_eq!(e.similar.get().unwrap()[0].votes.up, 5);
        e.add_similar(similar(3, 0));
        e.add_similar(similar(3, 0));
        assert_eq!(e.similar.get().unwrap().len(), 3);
    }

    fn notify(e: &Extras, id: u64) -> bool {
        e.branches.get().unwrap().iter().find(|b| b.id == id).unwrap().notify
    }

    #[test]
    fn branch_subscription_one_request_at_a_time() {
        let mut e = extras();
        let branches: Vec<Branch> =
            serde_json::from_value(json!([{"id": 10, "notify": false}, {"id": 11, "notify": true}])).unwrap();
        load(&mut e.branches, branches);
        assert!(e.toggle_branch(10));
        assert!(notify(&e, 10));
        // Второе нажатие, пока первый запрос в пути, ничего не делает.
        assert!(!e.toggle_branch(10));
        e.branch_failed(10);
        assert!(!notify(&e, 10));
        // Ответ сервера главнее.
        assert!(e.toggle_branch(11));
        e.branch_saved(serde_json::from_value(json!({"id": 11, "notify": true})).unwrap());
        assert!(notify(&e, 11));
        assert!(e.toggle_branch(11));
        assert!(!e.toggle_branch(99));
    }

    #[test]
    fn voice_subscriptions_toggle_whole_list() {
        let mut e = extras();
        let any_voice = VoiceSubscription {
            team_id: 0,
            translation_type: Some(2),
        };
        let team = VoiceSubscription {
            team_id: 5,
            translation_type: Some(1),
        };
        // Список не загружен: пустой список снял бы все подписки, отправлять нечего.
        assert!(e.toggle_voice(team).is_none());
        load(&mut e.voices, vec![any_voice]);
        assert_eq!(e.toggle_voice(team), Some(vec![any_voice, team]));
        assert!(e.voice_subscribed(team));
        // Пока запрос в пути, вторая правка не начинается.
        assert!(e.toggle_voice(any_voice).is_none());
        e.voices_failed();
        assert!(!e.voice_subscribed(team));
        assert_eq!(e.toggle_voice(any_voice), Some(vec![]));
        e.voices_saved(vec![]);
        assert!(!e.voice_subscribed(any_voice));
        assert!(e.toggle_voice(team).is_some());
    }

    fn character(id: u64) -> TitleCharacter {
        serde_json::from_value(json!({"id": id, "name": format!("c{id}"), "model": "character"})).unwrap()
    }

    #[test]
    fn characters_by_role() {
        let mut c = extras().characters;
        let req = c.next_request().unwrap();
        assert_eq!((req.page, req.role, req.title_id), (1, None, 7));
        c.apply::<()>(req.ticket(), Ok(page(vec![character(1), character(2)], true)))
            .unwrap();
        let next = c.next_request().unwrap();
        assert_eq!(next.page, 2);
        // Сменили роль, пока грузилась вторая страница.
        c.set_role(Some(CharacterRole::Main));
        assert!(
            c.apply::<()>(next.ticket(), Ok(page(vec![character(3)], false)))
                .unwrap()
                .is_empty()
        );
        let req = c.next_request().unwrap();
        assert_eq!((req.page, req.role), (1, Some(CharacterRole::Main)));
    }

    fn review(id: u64) -> Review {
        serde_json::from_value(json!({"id": id, "title": "t", "votes": {"up": 1, "down": 1, "user": 0}})).unwrap()
    }

    #[test]
    fn reviews_keep_filter_and_votes() {
        let mut r = extras().reviews;
        let req = r.next_request().unwrap();
        assert_eq!(req.filter.title, Some((Site::MangaLib, 7)));
        assert_eq!(req.filter.page, 1);
        r.apply::<()>(req.ticket(), Ok(page(vec![review(1), review(2)], false)))
            .unwrap();
        // Сам голосовал «против»: «за» заменяет его одним нажатием.
        let before = r.vote(1, Vote::Up).unwrap();
        let v = &r.items()[0].votes;
        assert_eq!((v.up, v.down, v.user), (2, 0, Some(Vote::Up)));
        r.restore_votes(1, before);
        assert_eq!(r.items()[0].votes.user, Some(Vote::Down));
        assert!(r.remove(2).is_some());

        r.set_filter(ReviewFilter {
            title: Some((Site::MangaLib, 7)),
            evaluation: Some("positive".into()),
            ..Default::default()
        });
        assert!(r.items().is_empty());
        assert_eq!(r.next_request().unwrap().filter.evaluation.as_deref(), Some("positive"));
    }
}
