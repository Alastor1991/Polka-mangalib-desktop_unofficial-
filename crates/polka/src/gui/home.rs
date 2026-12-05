//! Главная, обновления, топ и новости выбранного сайта.

mod blocks;

use std::collections::HashMap;

use libsocial::Site;
use libsocial::comments::Target;
use libsocial::feeds::{TopGroup, TopTime};
use polka_core::config::Config;
use polka_core::feeds::{ArticlePage, FeedKind, Home, NewsFeed, TitleFeed};
use polka_core::paging::Listing;
use slint::{ComponentHandle, Image, ModelRc, VecModel};

use super::catalog::SITES;
use super::models::{self, CardList, ListStatus, RowList};
use super::{App, AppWindow, HomeState, HomeTab, ListState, Screen, app_do, docview, human_error, spawn};
use blocks::{Action, Block};

const PERIODS: [TopTime; 3] = [TopTime::Day, TopTime::Week, TopTime::Month];

pub struct HomeView {
    pub(super) site: Site,
    tab: HomeTab,
    time: TopTime,
    group: TopGroup,
    // Отметку принимает главная своего сайта, даже если читатель уже перешёл на другой.
    overviews: HashMap<Site, Home>,
    blocks: Vec<Block>,
    feed: TitleFeed,
    cards: CardList,
    updates: RowList,
    feed_error: Option<String>,
    news: NewsFeed,
    news_rows: RowList,
    news_error: Option<String>,
}

impl HomeView {
    pub fn new(site: Site, logged_in: bool) -> Self {
        Self {
            site,
            tab: HomeTab::Overview,
            time: TopTime::Day,
            group: TopGroup::for_site(site)[0],
            overviews: HashMap::from([(site, Home::new(site, logged_in))]),
            blocks: Vec::new(),
            feed: TitleFeed::new(site, FeedKind::Latest),
            cards: CardList::default(),
            updates: RowList::default(),
            feed_error: None,
            news: NewsFeed::new(site, Default::default()),
            news_rows: RowList::default(),
            news_error: None,
        }
    }

    fn set_feed(&mut self, kind: FeedKind) {
        let previous = self.feed.list().fresh_ticket();
        self.feed.set_kind(kind);
        if self.feed.list().fresh_ticket() == previous {
            return;
        }
        self.cards.clear();
        self.updates.clear();
        self.feed_error = None;
    }
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<HomeState>();
    s.set_sites(models::strings(SITES.map(Site::name)));
    s.on_site_chosen(|i| {
        app_do(move |app| {
            if let Some(&site) = SITES.get(i as usize)
                && site != app.home.site
            {
                let previous = std::mem::take(&mut app.home.overviews);
                let tab = app.home.tab;
                app.home = HomeView::new(site, app.me.is_some());
                app.home.overviews.extend(previous);
                app.core.config.home_site = site;
                if Config::load_file()
                    .and_then(|mut c| {
                        c.home_site = site;
                        c.save()
                    })
                    .is_err()
                {
                    app.toast("Не удалось запомнить сайт для главной");
                }
                select(app, tab);
            }
        })
    });
    s.on_tab_chosen(|tab| {
        app_do(move |app| {
            if tab != app.home.tab {
                select(app, tab);
            }
        })
    });
    s.on_time_chosen(|i| {
        app_do(move |app| {
            if let Some(&time) = PERIODS.get(i as usize)
                && time != app.home.time
            {
                app.home.time = time;
                select(app, HomeTab::Top);
            }
        })
    });
    s.on_group_chosen(|i| {
        app_do(move |app| {
            if let Some(&group) = TopGroup::for_site(app.home.site).get(i as usize)
                && group != app.home.group
            {
                app.home.group = group;
                select(app, HomeTab::Top);
            }
        })
    });
    s.on_more(|| app_do(load));
    s.on_open_block(|b, i| {
        app_do(move |app| {
            if let Some(action) = app
                .home
                .blocks
                .get(b as usize)
                .and_then(|b| b.actions.get(i as usize))
                .cloned()
            {
                open(app, action);
            }
        })
    });
    s.on_open(|i| {
        app_do(move |app| {
            let v = &app.home;
            let action = match v.tab {
                HomeTab::News => v.news.list().items().get(i as usize).map(Action::article),
                HomeTab::Overview => None,
                _ => v
                    .feed
                    .list()
                    .items()
                    .get(i as usize)
                    .map(|t| Action::title(v.site, &t.title)),
            };
            if let Some(action) = action {
                open(app, action);
            }
        })
    });
}

pub fn account_changed(app: &mut App) {
    let tab = app.home.tab;
    app.home = HomeView::new(app.home.site, app.me.is_some());
    if app.section == Screen::Home {
        if app.title.is_none() {
            docview::close(app);
        }
        select(
            app,
            if tab == HomeTab::Own && app.me.is_none() {
                HomeTab::Overview
            } else {
                tab
            },
        );
    }
}

fn select(app: &mut App, tab: HomeTab) {
    if tab == HomeTab::Own && app.me.is_none() {
        return;
    }
    let v = &mut app.home;
    v.tab = tab;
    match tab {
        HomeTab::Latest => v.set_feed(FeedKind::Latest),
        HomeTab::Own => v.set_feed(FeedKind::Own),
        HomeTab::Top => v.set_feed(FeedKind::Top(v.time, v.group)),
        _ => {}
    }
    show(app);
}

/// При возврате в раздел уже загруженный список остаётся на экране.
pub fn show(app: &mut App) {
    let v = &app.home;
    let s = app.ui.global::<HomeState>();
    s.set_site(SITES.iter().position(|&s| s == v.site).unwrap_or_default() as i32);
    s.set_logged_in(app.me.is_some());
    s.set_tab(v.tab);
    let groups = TopGroup::for_site(v.site);
    s.set_groups(models::strings(groups.iter().map(|g| g.label())));
    s.set_group(groups.iter().position(|&g| g == v.group).unwrap_or_default() as i32);
    s.set_time(PERIODS.iter().position(|&t| t == v.time).unwrap_or_default() as i32);
    if v.blocks.is_empty() {
        fill_blocks(app);
    }
    // В списке новостей тоже нужны отметки чтения из блоков главной.
    if matches!(app.home.tab, HomeTab::Overview | HomeTab::News) {
        load_home(app);
    }
    match app.home.tab {
        HomeTab::Latest | HomeTab::Own | HomeTab::Top if !app.home.feed.list().started() => load_titles(app),
        HomeTab::News if !app.home.news.list().started() => load_news(app),
        _ => {}
    }
    push(app);
}

fn load(app: &mut App) {
    if app.ui.global::<super::Nav>().get_screen() != Screen::Home {
        return;
    }
    match app.home.tab {
        HomeTab::Overview => load_home(app),
        HomeTab::News => load_news(app),
        _ => load_titles(app),
    }
    push(app);
}

fn load_home(app: &mut App) {
    let site = app.home.site;
    let Some((ticket, req)) = app.home.overviews.get_mut(&site).and_then(Home::start_load) else {
        return;
    };
    let client = app.core.client.clone();
    spawn(async move { req.run(&client).await }, move |app, result| {
        if let Some(home) = app.home.overviews.get_mut(&site) {
            let success = result.is_ok();
            home.loaded(ticket, result);
            if success && home.section().get().is_some() {
                polka_core::session::remember_mirror(&app.core.config, &app.core.client);
            }
            if site == app.home.site {
                fill_blocks(app);
                refresh_read_marks(app);
                push(app);
            }
        }
    });
}

fn fill_blocks(app: &mut App) {
    let v = &mut app.home;
    v.blocks = blocks::build(&v.overviews[&v.site], v.site, &mut app.images);
    let blocks: Vec<_> = v.blocks.iter().map(|b| b.data.clone()).collect();
    app.ui
        .global::<HomeState>()
        .set_blocks(ModelRc::new(VecModel::from(blocks)));
}

fn load_titles(app: &mut App) {
    let Some((ticket, req)) = app.home.feed.next_request() else {
        return;
    };
    app.home.feed_error = None;
    let top = app.home.tab == HomeTab::Top;
    let client = app.core.client.clone();
    spawn(async move { req.run(&client).await }, move |app, result| {
        let v = &mut app.home;
        if ticket != v.feed.list().fresh_ticket() {
            return;
        }
        v.feed_error = v.feed.apply(ticket, result).err().map(|e| human_error(&e));
        if top {
            for item in &v.feed.list().items()[v.cards.count()..] {
                let mut card = blocks::feed_card(item);
                if let Some(views) = item.views {
                    card.meta = format!("Просмотры: {views}").into();
                }
                let site = item.title.site().unwrap_or(v.site);
                v.cards
                    .push(&mut app.images, card, models::cover_req(site, &item.title));
            }
        } else {
            for item in &v.feed.list().items()[v.updates.count()..] {
                let cover = models::cover_req(item.title.site().unwrap_or(v.site), &item.title);
                v.updates.push(&mut app.images, blocks::update_row(item), cover);
            }
        }
        push(app);
    });
}

fn load_news(app: &mut App) {
    let Some((ticket, req)) = app.home.news.next_request() else {
        return;
    };
    app.home.news_error = None;
    let client = app.core.client.clone();
    spawn(async move { req.run(&client).await }, move |app, result| {
        let v = &mut app.home;
        if ticket != v.news.list().fresh_ticket() {
            return;
        }
        v.news_error = v.news.apply(ticket, result).err().map(|e| human_error(&e));
        for (item, visited) in v.news.items(&v.overviews[&v.site]).skip(v.news_rows.count()) {
            v.news_rows.push(&mut app.images, blocks::news_row(item, visited), None);
        }
        push(app);
    });
}

fn list_state<T>(list: &Listing<T>, error: Option<&str>, empty_text: &str) -> ListState {
    models::list_state(ListStatus {
        loading: list.is_loading(),
        has_more: list.has_next(),
        empty: list.items().is_empty(),
        empty_text,
        error,
    })
}

fn push(app: &App) {
    let s = app.ui.global::<HomeState>();
    let v = &app.home;
    let state = match v.tab {
        HomeTab::Overview => {
            let section = v.overviews[&v.site].section();
            let error = section.error().map(|e| human_error(&e));
            models::list_state(ListStatus {
                loading: section.is_loading(),
                error: error.as_deref(),
                has_more: false,
                empty: v.blocks.is_empty(),
                empty_text: "На главной пока ничего нет",
            })
        }
        HomeTab::News => {
            s.set_rows(v.news_rows.rc());
            list_state(v.news.list(), v.news_error.as_deref(), "Новостей пока нет")
        }
        _ => {
            s.set_rows(v.updates.rc());
            s.set_cards(v.cards.rc());
            list_state(v.feed.list(), v.feed_error.as_deref(), "В этой ленте пока ничего нет")
        }
    };
    s.set_state(state);
}

pub fn image_ready(app: &App, key: &str, image: &Image) {
    let v = &app.home;
    v.cards.image_ready(key, image);
    v.updates.image_ready(key, image);
    for block in &v.blocks {
        block.cards.image_ready(key, image);
        block.rows.image_ready(key, image);
    }
}

fn open(app: &mut App, action: Action) {
    match action {
        Action::Page(super::Route::Title(site, slug)) => app.open_title(site, slug),
        Action::Page(route) => app.open_route(route),
        Action::Article { slug, heading } => article(app, slug, heading),
        Action::Review { id, heading } => review(app, id, heading),
    }
}

fn byline(author: Option<&str>, date: Option<&str>) -> String {
    [author.map(str::to_owned), date.map(models::short_date)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

fn review(app: &mut App, id: u64, heading: String) {
    let serial = docview::open_loading(app, app.home.site, &heading, None);
    let client = app.core.client.clone();
    spawn(async move { client.review(id).await }, move |app, result| {
        if docview::current(app) != Some(serial) {
            return;
        }
        match result {
            Ok(r) => {
                let sub = byline(r.user.as_ref().map(|u| u.username.as_str()), r.created_at.as_deref());
                docview::show(
                    app,
                    serial,
                    blocks::review_heading(&r.title),
                    &sub,
                    &r.text(),
                    Some((Target::Review(id), "Комментарии".into())),
                );
            }
            Err(e) => docview::failed(app, serial, &human_error(&e), move |app| review(app, id, heading)),
        }
    });
}

fn article(app: &mut App, slug: String, heading: String) {
    let site = app.home.site;
    let serial = docview::open_loading(app, site, &heading, None);
    let mut page = ArticlePage::new(site, &slug);
    let Some((ticket, req)) = page.start_load() else { return };
    let client = app.core.client.clone();
    spawn(async move { req.run(&client).await }, move |app, result| {
        if docview::current(app) != Some(serial) {
            return;
        }
        let Some(home) = app.home.overviews.get_mut(&site) else {
            return;
        };
        let visit = page.loaded(ticket, result, home);
        let Some(article) = page.section().get() else {
            let error = human_error(&page.section().error().unwrap_or("Статья не загрузилась"));
            docview::failed(app, serial, &error, move |app| article(app, slug, heading));
            return;
        };
        let item = &article.item;
        let sub = byline(
            article.author.as_ref().map(|u| u.username.as_str()),
            item.created_at.as_deref(),
        );
        let comments = (item.metadata.comments.as_deref() != Some("disabled"))
            .then(|| (Target::Post(item.id), "Комментарии".into()));
        docview::show(app, serial, &item.title, &sub, &article.content, comments);
        if let Some((ticket, req)) = visit {
            let client = app.core.client.clone();
            spawn(async move { req.run(&client).await }, move |app, result| {
                let Some(home) = app.home.overviews.get_mut(&site) else {
                    return;
                };
                if let Err(e) = home.visit_finished(ticket, result) {
                    app.toast(format!("Не удалось отметить новость прочитанной: {}", human_error(&e)));
                }
                if app.home.site == site {
                    refresh_read_marks(app);
                    // Чтение блоков могло ждать, пока сайт подтвердит отметку.
                    if app.section == Screen::Home && matches!(app.home.tab, HomeTab::Overview | HomeTab::News) {
                        load_home(app);
                        push(app);
                    }
                }
            });
        }
    });
}

fn refresh_read_marks(app: &App) {
    let v = &app.home;
    let home = &v.overviews[&v.site];
    for (i, (_, visited)) in v.news.items(home).enumerate() {
        v.news_rows.update(i, |row| row.unread = !visited);
    }
    if let Some(block) = v
        .blocks
        .iter()
        .find(|b| matches!(b.actions.first(), Some(Action::Article { .. })))
        && let Some(page) = home.section().get()
    {
        for (i, item) in page.news.iter().enumerate() {
            block.rows.update(i, |row| row.unread = !home.is_visited(item));
        }
    }
}
