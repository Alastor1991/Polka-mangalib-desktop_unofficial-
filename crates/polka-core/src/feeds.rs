//! Ленты сайта и новости. Главная хранит отметки чтения для текущего зрителя,
//! чтобы закрытие статьи и переход между списками не теряли ответ на запись.

use std::collections::HashSet;

use libsocial::feeds::{FeedTitle, HomePage, NewsArticle, NewsFilter, NewsItem, TopGroup, TopTime, TopViews};
use libsocial::{Client, Error, Page, Site};

use crate::paging::{Busy, Listing, Section, Ticket};

/// Все блоки главной зависят от выбранного сайта.
#[derive(Debug)]
pub struct HomeRequest(Site);

impl HomeRequest {
    /// Блоки и отметки чтения приходят одним снимком.
    pub async fn run(self, client: &Client) -> libsocial::Result<HomePage> {
        client.home(self.0).await
    }
}

/// Главная одного сайта. При смене аккаунта оболочка создаёт новую главную,
/// поскольку отметки принадлежат зрителю.
#[derive(Debug, Clone)]
pub struct Home {
    site: Site,
    logged_in: bool,
    section: Section<HomePage>,
    visited: HashSet<String>,
    visits: Busy<String>,
}

impl Home {
    /// Отметки можно принимать и до первой загрузки блоков.
    pub fn new(site: Site, logged_in: bool) -> Self {
        Self {
            site,
            logged_in,
            section: Section::new(),
            visited: HashSet::new(),
            visits: Busy::new(),
        }
    }

    /// Раздел позволяет отдельно показать ожидание, ошибку и готовые блоки.
    pub fn section(&self) -> &Section<HomePage> {
        &self.section
    }

    /// Перечитывание блоков сохраняет уже подтверждённые версии новостей.
    pub fn reload(&mut self) {
        self.section.reset();
    }

    /// Пока отметка в пути, оболочка откладывает чтение блоков до ответа на запись.
    pub fn start_load(&mut self) -> Option<(Ticket, HomeRequest)> {
        if self.visits.entries().next().is_some() {
            return None;
        }
        Some((self.section.start()?, HomeRequest(self.site)))
    }

    /// Запоздалый снимок сервера может ещё не содержать отметку открытой статьи.
    pub fn loaded(&mut self, ticket: Ticket, result: libsocial::Result<HomePage>) {
        if !self.section.is_loading() {
            return;
        }
        self.section.finish(ticket, result);
        if let Some(page) = self.section.get_mut() {
            for key in &self.visited {
                if !page.visited_news.contains(key) {
                    page.visited_news.push(key.clone());
                }
            }
            self.visited.extend(page.visited_news.iter().cloned());
        }
    }

    /// Исправленный текст той же новости считается непрочитанным до нового открытия.
    pub fn is_visited(&self, item: &NewsItem) -> bool {
        self.visited.contains(&item.visited_key())
    }

    /// Ответ на отметку приходит сюда даже после закрытия статьи. Чужая метка
    /// не может ни добавить ключ, ни снять ожидание своей записи.
    pub fn visit_finished(&mut self, ticket: Ticket, result: libsocial::Result<()>) -> libsocial::Result<()> {
        let Some((_, key)) = self.visits.end_ticket(ticket) else {
            return Ok(());
        };
        result?;
        if self.visited.insert(key.clone())
            && let Some(page) = self.section.get_mut()
        {
            page.visited_news.push(key);
        }
        Ok(())
    }
}

/// Эти ленты показывают одинаковые карточки и различаются условиями выборки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedKind {
    /// Общие обновления доступны и гостю.
    Latest,
    /// Набор обновлений зависит от закладок вошедшего.
    Own,
    /// Пустой ответ для новинок допустим.
    HotNewest,
    /// Период и группа вместе определяют порядок страниц.
    Top(TopTime, TopGroup),
}

/// Страница запоминает выбор, действовавший до следующего переключения вкладки.
#[derive(Debug)]
pub struct FeedRequest(Site, FeedKind, u32);

impl FeedRequest {
    /// Период и группа уходят в запрос вместе, чтобы сохранить выбор пользователя.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<FeedTitle>> {
        let Self(site, kind, page) = self;
        match kind {
            FeedKind::Latest => client.latest_updates(site, page).await,
            FeedKind::Own => client.user_latest_updates(site, page).await,
            FeedKind::HotNewest => client.hot_newest(site, page).await,
            FeedKind::Top(time, group) => client.top_views_page(site, time, group, page).await,
        }
    }
}

/// Лента тайтлов одного сайта с самостоятельным листанием выбранной группы топа.
#[derive(Debug, Clone)]
pub struct TitleFeed {
    site: Site,
    kind: FeedKind,
    list: Listing<FeedTitle>,
}

impl TitleFeed {
    /// Сайт фиксирован, поскольку у аниме свои группы топа.
    pub fn new(site: Site, kind: FeedKind) -> Self {
        Self {
            site,
            kind,
            list: Listing::new(),
        }
    }

    /// Выбор прежнего периода и группы сохраняет место в ленте.
    pub fn set_kind(&mut self, kind: FeedKind) {
        if self.kind != kind {
            self.kind = kind;
            self.list.reset();
        }
    }

    /// По состоянию списка оболочка видит, доступно ли продолжение.
    pub fn list(&self) -> &Listing<FeedTitle> {
        &self.list
    }

    /// Оболочке не нужен свой счётчик страниц.
    pub fn next_request(&mut self) -> Option<(Ticket, FeedRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((ticket, FeedRequest(self.site, self.kind, page)))
    }

    /// Тайтл, сдвинувшийся на соседнюю страницу, остаётся в списке один раз.
    pub fn apply(&mut self, ticket: Ticket, result: libsocial::Result<Page<FeedTitle>>) -> libsocial::Result<()> {
        self.list.apply(ticket, result, |row| row.title.id).map(|_| ())
    }
}

/// Сводка топа приходит сразу по всем группам выбранного периода.
#[derive(Debug)]
pub struct TopRequest(Site, TopTime);

impl TopRequest {
    /// Для сводки сайт отдаёт короткие группы без разбиения на страницы.
    pub async fn run(self, client: &Client) -> libsocial::Result<TopViews> {
        client.top_views(self.0, self.1).await
    }
}

/// Короткий топ для выбора группы, которую затем можно открыть в `TitleFeed`.
#[derive(Debug, Clone)]
pub struct GroupedTop {
    site: Site,
    time: TopTime,
    section: Section<TopViews>,
}

impl GroupedTop {
    /// Границы групп задаёт сайт, период выбирает зритель.
    pub fn new(site: Site, time: TopTime) -> Self {
        Self {
            site,
            time,
            section: Section::new(),
        }
    }

    /// Группы старого периода нельзя показать под новым заголовком.
    pub fn set_time(&mut self, time: TopTime) {
        if self.time != time {
            self.time = time;
            self.section.reset();
        }
    }

    /// Пустые группы в готовом ответе отличаются от ожидания ответа.
    pub fn section(&self) -> &Section<TopViews> {
        &self.section
    }

    /// Один запрос обслуживает все группы периода.
    pub fn start_load(&mut self) -> Option<(Ticket, TopRequest)> {
        Some((self.section.start()?, TopRequest(self.site, self.time)))
    }

    /// Сводка прежнего периода не заменяет текущую.
    pub fn loaded(&mut self, ticket: Ticket, result: libsocial::Result<TopViews>) {
        self.section.finish(ticket, result);
    }
}

/// Отбор относится ко всей цепочке страниц новостей.
#[derive(Debug)]
pub struct NewsRequest(Site, NewsFilter, u32);

impl NewsRequest {
    /// Оболочка может менять фильтр, пока запрос выполняется со старым.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<NewsItem>> {
        client.news(self.0, &self.1, self.2).await
    }
}

/// Список получает отметки чтения от главной того же сайта и зрителя.
#[derive(Debug, Clone)]
pub struct NewsFeed {
    site: Site,
    filter: NewsFilter,
    list: Listing<NewsItem>,
}

impl NewsFeed {
    /// Пустой фильтр подходит для общего списка.
    pub fn new(site: Site, filter: NewsFilter) -> Self {
        Self {
            site,
            filter,
            list: Listing::new(),
        }
    }

    /// Страницы двух разных выборок нельзя склеить.
    pub fn set_filter(&mut self, filter: NewsFilter) {
        if self.filter != filter {
            self.filter = filter;
            self.list.reset();
        }
    }

    /// Состояние листания доступно и до первой строки.
    pub fn list(&self) -> &Listing<NewsItem> {
        &self.list
    }

    /// Признак чтения вычисляется при показе, чтобы открытая статья сразу
    /// изменила строку и на уже загруженной странице.
    pub fn items<'a>(&'a self, home: &'a Home) -> impl Iterator<Item = (&'a NewsItem, bool)> {
        self.list
            .items()
            .iter()
            .map(move |item| (item, self.site == home.site && home.is_visited(item)))
    }

    /// После сетевой ошибки список снова выдаст ту же страницу.
    pub fn next_request(&mut self) -> Option<(Ticket, NewsRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((ticket, NewsRequest(self.site, self.filter.clone(), page)))
    }

    /// Порядок новостей сохраняется при пересечении соседних страниц.
    pub fn apply(&mut self, ticket: Ticket, result: libsocial::Result<Page<NewsItem>>) -> libsocial::Result<()> {
        self.list.apply(ticket, result, |item| item.id).map(|_| ())
    }
}

/// Полный текст сайт находит по адресу новости из списка.
#[derive(Debug)]
pub struct ArticleRequest(Site, String);

impl ArticleRequest {
    /// Ссылки вложений в тексте разрешает клиент выбранного сайта.
    pub async fn run(self, client: &Client) -> libsocial::Result<NewsArticle> {
        client.news_article(self.0, &self.1).await
    }
}

/// Для записи сайт принимает id, а версию подтверждённого текста помнит главная.
#[derive(Debug)]
pub struct VisitRequest(Site, u64);

impl VisitRequest {
    /// Клиент проверяет вход перед отправкой отметки.
    pub async fn run(self, client: &Client) -> libsocial::Result<()> {
        client.mark_news_visited(self.0, self.1).await
    }
}

/// Одно открытие статьи. Повторное открытие после ошибки отметки безопасно.
#[derive(Debug, Clone)]
pub struct ArticlePage {
    site: Site,
    slug_url: String,
    section: Section<NewsArticle>,
}

impl ArticlePage {
    /// Адрес берётся из новости, поскольку по голому id текст недоступен.
    pub fn new(site: Site, slug_url: impl Into<String>) -> Self {
        Self {
            site,
            slug_url: slug_url.into(),
            section: Section::new(),
        }
    }

    /// Текст доступен независимо от результата записи отметки.
    pub fn section(&self) -> &Section<NewsArticle> {
        &self.section
    }

    /// Повтор чтения нужен только после неудачной загрузки текста.
    pub fn start_load(&mut self) -> Option<(Ticket, ArticleRequest)> {
        Some((self.section.start()?, ArticleRequest(self.site, self.slug_url.clone())))
    }

    /// Только принятый текст даёт право отметить его версию. Ответ на запись
    /// оболочка передаёт в `Home::visit_finished`, даже если статью уже закрыли.
    pub fn loaded(
        &mut self,
        ticket: Ticket,
        result: libsocial::Result<NewsArticle>,
        home: &mut Home,
    ) -> Option<(Ticket, VisitRequest)> {
        if !self.section.is_loading() {
            return None;
        }
        self.section.finish(
            ticket,
            result.and_then(|article| {
                if article.item.id != 0 && article.item.slug_url == self.slug_url {
                    Ok(article)
                } else {
                    Err(Error::Other("Пришла другая новость. Откройте статью ещё раз.".into()))
                }
            }),
        );
        let item = &self.section.get()?.item;
        if home.site != self.site || !home.logged_in || home.is_visited(item) {
            return None;
        }
        let ticket = home.visits.begin(item.id, item.visited_key())?;
        Some((ticket, VisitRequest(self.site, item.id)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsocial::feeds::NewsPlatform;
    use serde_json::json;

    const SITE: Site = Site::MangaLib;
    const SLUG: &str = "7--novost";

    fn news(version: u32) -> NewsItem {
        serde_json::from_value(json!({"id": 7, "slug_url": SLUG, "metadata": {"contentVersion": version}})).unwrap()
    }

    fn article(version: u32) -> NewsArticle {
        NewsArticle {
            item: news(version),
            content: Default::default(),
            content_raw: Default::default(),
            author: None,
            attachments: vec![],
        }
    }

    fn open(home: &mut Home, version: u32) -> Option<(Ticket, VisitRequest)> {
        let mut page = ArticlePage::new(SITE, SLUG);
        let (ticket, _) = page.start_load().unwrap();
        page.loaded(ticket, Ok(article(version)), home)
    }

    #[test]
    fn home_reload_drops_stale_snapshot_and_its_visits() {
        let mut home = Home::new(SITE, true);
        let (old, _) = home.start_load().unwrap();
        home.reload();
        let (own, _) = home.start_load().unwrap();
        home.loaded(
            old,
            Ok(HomePage {
                visited_news: vec![news(1).visited_key()],
                ..Default::default()
            }),
        );
        assert!(home.section().is_loading());
        assert!(!home.is_visited(&news(1)));
        home.loaded(
            own,
            Ok(HomePage {
                news: vec![news(2)],
                visited_news: vec![news(2).visited_key()],
                ..Default::default()
            }),
        );
        assert!(home.is_visited(&home.section().get().unwrap().news[0]));
    }

    #[test]
    fn title_feed_deduplicates_overlapping_pages() {
        let mut feed = TitleFeed::new(SITE, FeedKind::Latest);
        for (page, ids, has_next) in [(1, [7, 8], true), (2, [8, 9], false)] {
            let (ticket, request) = feed.next_request().unwrap();
            assert_eq!(request.2, page);
            let items = ids
                .into_iter()
                .map(|id| serde_json::from_value(json!({"id": id, "slug_url": format!("{id}--")})).unwrap())
                .collect();
            feed.apply(
                ticket,
                Ok(Page {
                    items,
                    has_next,
                    ..Page::empty()
                }),
            )
            .unwrap();
        }
        let ids: Vec<_> = feed.list().items().iter().map(|row| row.title.id).collect();
        assert_eq!(ids, [7, 8, 9]);
        assert!(feed.next_request().is_none());
    }

    #[test]
    fn title_feed_period_and_group_each_restart_at_one() {
        let mut feed = TitleFeed::new(SITE, FeedKind::Latest);
        for kind in [
            FeedKind::Latest,
            FeedKind::Own,
            FeedKind::HotNewest,
            FeedKind::Top(TopTime::Week, TopGroup::Popular),
            FeedKind::Top(TopTime::Day, TopGroup::Popular),
            FeedKind::Top(TopTime::Day, TopGroup::New),
        ] {
            feed.set_kind(kind);
            let (ticket, FeedRequest(site, selected, page)) = feed.next_request().unwrap();
            assert_eq!((site, selected, page), (SITE, kind, 1));
            feed.apply(
                ticket,
                Ok(Page {
                    has_next: true,
                    ..Page::empty()
                }),
            )
            .unwrap();
            feed.set_kind(kind);
            assert_eq!(feed.next_request().unwrap().1.2, 2);
        }
    }

    #[tokio::test]
    async fn own_updates_refuse_guest_before_network() {
        let client = Client::new(Default::default()).unwrap();
        let mut feed = TitleFeed::new(SITE, FeedKind::Own);
        let (ticket, request) = feed.next_request().unwrap();
        assert!(matches!(
            feed.apply(ticket, request.run(&client).await),
            Err(Error::Unauthorized)
        ));
        assert!(!feed.list().is_loading());
    }

    #[test]
    fn grouped_top_keeps_only_requested_period() {
        let mut top = GroupedTop::new(SITE, TopTime::Day);
        let (old, _) = top.start_load().unwrap();
        top.set_time(TopTime::Week);
        let (own, req) = top.start_load().unwrap();
        assert_eq!((req.0, req.1), (SITE, TopTime::Week));
        top.loaded(old, Err(Error::NotFound));
        assert!(top.section().is_loading());
        top.loaded(own, Ok(TopViews::default()));
        assert!(top.section().get().unwrap().groups.is_empty());
    }

    fn web_filter() -> NewsFilter {
        NewsFilter {
            platforms: vec![NewsPlatform::Web],
            ..Default::default()
        }
    }

    #[test]
    fn news_filter_restarts_paging() {
        let mut feed = NewsFeed::new(SITE, NewsFilter::default());
        let (first, _) = feed.next_request().unwrap();
        feed.apply(
            first,
            Ok(Page {
                items: vec![news(1)],
                has_next: true,
                ..Page::empty()
            }),
        )
        .unwrap();
        assert_eq!(feed.next_request().unwrap().1.2, 2);
        feed.set_filter(web_filter());
        assert!(feed.list().items().is_empty());
        let (_, NewsRequest(site, filter, page)) = feed.next_request().unwrap();
        assert_eq!((site, filter, page), (SITE, web_filter(), 1));
    }

    #[test]
    fn late_page_after_news_filter_change_is_dropped() {
        let mut feed = NewsFeed::new(SITE, NewsFilter::default());
        let (old, _) = feed.next_request().unwrap();
        feed.set_filter(web_filter());
        let (own, _) = feed.next_request().unwrap();
        feed.apply(
            old,
            Ok(Page {
                items: vec![news(1)],
                ..Page::empty()
            }),
        )
        .unwrap();
        assert!(feed.list().is_loading() && feed.list().items().is_empty());
        feed.apply(own, Ok(Page::empty())).unwrap();
        assert!(!feed.list().has_next());
    }

    #[test]
    fn foreign_article_ticket_cannot_mark_visited() {
        let mut home = Home::new(SITE, true);
        let mut first = ArticlePage::new(SITE, SLUG);
        let mut second = first.clone();
        let (foreign, _) = first.start_load().unwrap();
        let (own, _) = second.start_load().unwrap();
        assert!(second.loaded(foreign, Ok(article(1)), &mut home).is_none());
        assert!(second.section().is_loading());
        assert!(second.loaded(own, Ok(article(1)), &mut home).is_some());
    }

    #[test]
    fn matching_ticket_for_wrong_article_ends_load() {
        let mut home = Home::new(SITE, true);
        let mut page = ArticlePage::new(SITE, "8--drugaya");
        let (own, _) = page.start_load().unwrap();
        assert!(page.loaded(own, Ok(article(1)), &mut home).is_none());
        assert!(page.section().error().is_some());
        assert!(page.start_load().is_some());
    }

    #[test]
    fn visit_once_updates_list_and_home_after_close() {
        let mut home = Home::new(SITE, true);
        let (ticket, _) = home.start_load().unwrap();
        home.loaded(
            ticket,
            Ok(HomePage {
                news: vec![news(1)],
                ..Default::default()
            }),
        );
        let mut list = NewsFeed::new(SITE, NewsFilter::default());
        let (ticket, _) = list.next_request().unwrap();
        list.apply(
            ticket,
            Ok(Page {
                items: vec![news(1)],
                ..Page::empty()
            }),
        )
        .unwrap();
        let (own, VisitRequest(site, id)) = open(&mut home, 1).unwrap();
        assert_eq!((site, id), (SITE, 7));
        assert!(open(&mut home, 1).is_none());
        assert!(!list.items(&home).next().unwrap().1);
        home.visit_finished(own, Ok(())).unwrap();
        assert!(list.items(&home).next().unwrap().1);
        let blocks = home.section().get().unwrap();
        assert!(home.is_visited(&blocks.news[0]));
        assert_eq!(blocks.visited_news, [news(1).visited_key()]);
        assert!(open(&mut home, 1).is_none());
        assert!(!home.is_visited(&news(2)));
    }

    #[test]
    fn visit_error_retries_only_on_next_open() {
        let mut home = Home::new(SITE, true);
        let mut page = ArticlePage::new(SITE, SLUG);
        let (ticket, _) = page.start_load().unwrap();
        let (visit, _) = page.loaded(ticket, Ok(article(1)), &mut home).unwrap();
        assert!(home.visit_finished(visit, Err(Error::NotFound)).is_err());
        assert!(!home.is_visited(&news(1)));
        assert_eq!(page.section().get().unwrap().item.id, 7);
        assert!(page.start_load().is_none());
        assert!(open(&mut home, 1).is_some());
    }

    #[test]
    fn home_clone_drops_load_and_visit() {
        let mut home = Home::new(SITE, true);
        let (load, _) = home.start_load().unwrap();
        let (visit, _) = open(&mut home, 1).unwrap();
        let mut copy = home.clone();
        let (own, _) = copy.start_load().unwrap();
        let (mark, _) = open(&mut copy, 1).unwrap();
        copy.loaded(load, Ok(HomePage::default()));
        copy.visit_finished(visit, Ok(())).unwrap();
        assert!(copy.section().is_loading() && !copy.is_visited(&news(1)));
        copy.visit_finished(mark, Ok(())).unwrap();
        copy.loaded(own, Ok(HomePage::default()));
        assert_eq!(copy.section().get().unwrap().visited_news, [news(1).visited_key()]);
    }

    #[test]
    fn guest_reads_article_without_marking() {
        let mut home = Home::new(SITE, false);
        let mut page = ArticlePage::new(SITE, SLUG);
        let (ticket, _) = page.start_load().unwrap();
        assert!(page.loaded(ticket, Ok(article(1)), &mut home).is_none());
        assert!(page.section().get().is_some() && !home.is_visited(&news(1)));
    }

    #[test]
    fn home_reread_waits_for_visit_answer() {
        let mut home = Home::new(SITE, true);
        let (visit, _) = open(&mut home, 1).unwrap();
        home.reload();
        assert!(home.start_load().is_none());
        home.visit_finished(visit, Ok(())).unwrap();
        assert!(home.start_load().is_some());
    }

    #[tokio::test]
    async fn top_group_from_other_site_ends_page_with_error() {
        let client = Client::new(Default::default()).unwrap();
        let mut feed = TitleFeed::new(Site::AnimeLib, FeedKind::Top(TopTime::Day, TopGroup::New));
        let (ticket, request) = feed.next_request().unwrap();
        assert!(matches!(
            feed.apply(ticket, request.run(&client).await),
            Err(Error::Other(_))
        ));
        assert!(!feed.list().is_loading());
        feed.set_kind(FeedKind::Top(TopTime::Day, TopGroup::Ongoing));
        let (_, FeedRequest(_, _, page)) = feed.next_request().unwrap();
        assert_eq!(page, 1);
    }
}
