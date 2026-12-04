//! Поиск по сети сайтов. Каждый каталог листается со своим Site-Id.
use std::time::Duration;

use libsocial::Site;
use libsocial::catalog::CatalogFilter;
use libsocial::listing::SortOrder;
use libsocial::search::{EntityCard, EntityKind, EntityQuery, EntitySort, MIN_QUERY_CHARS, UserQuery};
use polka_core::catalog::Catalog;
use polka_core::search::{EntitySearch, UserSearch};
use slint::{ComponentHandle, Image, Timer, TimerMode};

use super::images::ImageReq;
use super::models::{self, CardList, ListStatus, RowList};
use super::{App, AppWindow, Nav, RowData, Screen, SearchState, SearchTab, TitleCardData, app_do, human_error, spawn};

const SORTS: [(EntitySort, &str); 4] = [
    (EntitySort::Name, "По имени"),
    (EntitySort::TitlesCount, "По тайтлам"),
    (EntitySort::Subscribers, "По подписчикам"),
    (EntitySort::Likes, "По лайкам"),
];

impl SearchTab {
    fn kind(self) -> Option<EntityKind> {
        match self {
            Self::Titles | Self::Users => None,
            Self::People => Some(EntityKind::People),
            Self::Characters => Some(EntityKind::Character),
            Self::Teams => Some(EntityKind::Team),
            Self::Publishers => Some(EntityKind::Publisher),
            Self::Franchises => Some(EntityKind::Franchise),
        }
    }

    fn sorts(self) -> &'static [(EntitySort, &'static str)] {
        match self {
            Self::Teams => &SORTS,
            Self::Users | Self::Titles => &[],
            _ => &SORTS[..3],
        }
    }
}

struct SiteResults {
    catalog: Catalog,
    error: Option<String>,
}

#[derive(Default)]
enum Results {
    #[default]
    Idle,
    Titles(Vec<SiteResults>),
    Entities(EntitySearch),
    Users(UserSearch),
}

#[derive(Default)]
pub(super) struct SearchView {
    tab: SearchTab,
    sort: Option<EntitySort>,
    query: String,
    serial: u64,
    timer: Timer,
    interrupted: bool,
    results: Results,
    error: Option<String>,
    cards: CardList,
    rows: RowList,
    // Ответы сайтов приходят независимо. Адреса идут в том же порядке, что карточки.
    titles: Vec<(Site, String)>,
}

impl SearchView {
    fn reset(&mut self) {
        self.interrupted = false;
        self.serial += 1;
        self.timer.stop();
        self.results = Results::Idle;
        self.error = None;
        self.cards.clear();
        self.rows.clear();
        self.titles.clear();
    }

    fn loading(&self) -> bool {
        match &self.results {
            Results::Titles(sites) => sites.iter().any(|s| s.catalog.is_loading()),
            Results::Entities(search) => search.list().is_loading(),
            Results::Users(search) => search.list().is_loading(),
            Results::Idle => false,
        }
    }

    pub(super) fn preview(&self, kind: EntityKind, slug: &str) -> Option<&EntityCard> {
        let Results::Entities(search) = &self.results else {
            return None;
        };
        (self.tab.kind() == Some(kind)).then_some(())?;
        search
            .list()
            .items()
            .iter()
            .find(|c| c.slug_url == slug || slug.parse() == Ok(c.id))
    }
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<SearchState>();
    s.on_edited(|| app_do(|app| change_query(app, true)));
    s.on_submit(|| app_do(|app| change_query(app, false)));
    s.on_tab_chosen(|tab| {
        app_do(move |app| {
            if app.search.tab != tab {
                app.search.tab = tab;
                app.search.sort = tab.kind().map(EntityKind::site_default_sort);
                app.search.reset();
                show(app);
            }
        })
    });
    s.on_sort_chosen(|i| {
        app_do(move |app| {
            if let Some(&(sort, _)) = app.search.tab.sorts().get(i as usize)
                && app.search.sort != Some(sort)
            {
                app.search.sort = Some(sort);
                app.search.reset();
                show(app);
            }
        })
    });
    s.on_more(|| app_do(|app| load(app, false)));
    s.on_retry(|| app_do(|app| load(app, true)));
    s.on_open(|i| app_do(move |app| open(app, i as usize)));
}

fn change_query(app: &mut App, delay: bool) {
    let query = app.ui.global::<SearchState>().get_query().trim().to_owned();
    if query != app.search.query {
        app.search.reset();
        app.search.query = query;
    }
    if delay && app.search.query.chars().count() >= MIN_QUERY_CHARS {
        app.search
            .timer
            .start(TimerMode::SingleShot, Duration::from_millis(500), || app_do(show));
        push(app);
    } else {
        app.search.timer.stop();
        show(app);
    }
}

pub fn show(app: &mut App) {
    let v = &mut app.search;
    if v.interrupted {
        v.reset();
    }
    if matches!(v.results, Results::Idle) && v.query.chars().count() >= MIN_QUERY_CHARS {
        v.results = if let Some(kind) = v.tab.kind() {
            Results::Entities(EntitySearch::new(
                kind,
                EntityQuery {
                    sort: v.sort,
                    order: if v.sort == Some(EntitySort::Name) {
                        SortOrder::Asc
                    } else {
                        SortOrder::Desc
                    },
                    ..EntityQuery::search(&v.query)
                },
            ))
        } else if v.tab == SearchTab::Users {
            Results::Users(UserSearch::new(UserQuery::search(&v.query)))
        } else {
            Results::Titles(
                Site::ALL
                    .into_iter()
                    .map(|site| SiteResults {
                        catalog: Catalog::new(site, CatalogFilter::search(&v.query)),
                        error: None,
                    })
                    .collect(),
            )
        };
        load(app, false);
    } else {
        push(app);
    }
}

pub fn leave(app: &mut App) {
    if app.ui.global::<Nav>().get_screen() == Screen::Search {
        app.search.timer.stop();
        if app.search.loading() {
            app.search.serial += 1;
            app.search.interrupted = true;
        }
    }
}

pub fn account_changed(app: &mut App) {
    app.search.reset();
    if app.ui.global::<Nav>().get_screen() == Screen::Search {
        show(app);
    }
}

fn load(app: &mut App, retry: bool) {
    let v = &mut app.search;
    if v.loading() {
        return;
    }
    let serial = v.serial;
    let client = app.core.client.clone();
    v.error = None;
    match &mut v.results {
        Results::Idle => return,
        Results::Titles(sites) => {
            for (index, source) in sites.iter_mut().enumerate() {
                if source.error.is_some() != retry {
                    continue;
                }
                let Some(req) = source.catalog.next_request() else {
                    continue;
                };
                source.error = None;
                let ticket = req.ticket();
                let site = req.site;
                let client = client.clone();
                spawn(async move { req.run(&client).await }, move |app, result| {
                    let v = &mut app.search;
                    if serial != v.serial {
                        return;
                    }
                    let Results::Titles(sites) = &mut v.results else { return };
                    let source = &mut sites[index];
                    match source.catalog.apply(ticket, result) {
                        Ok(items) => {
                            for t in items {
                                let site = t.site().unwrap_or(site);
                                let mut card = models::title_card(t);
                                card.meta = site.name().into();
                                v.cards.push(&mut app.images, card, models::cover_req(site, t));
                                v.titles.push((site, t.slug_url.clone()));
                            }
                        }
                        Err(e) => source.error = Some(format!("{}: {}", site.name(), human_error(&e))),
                    }
                    push(app);
                });
            }
        }
        Results::Entities(search) => match search.next_request() {
            Ok(Some((ticket, req))) => spawn(async move { req.run(&client).await }, move |app, result| {
                let v = &mut app.search;
                if serial != v.serial {
                    return;
                }
                let Results::Entities(search) = &mut v.results else {
                    return;
                };
                v.error = search.apply(ticket, result).err().map(|e| human_error(&e));
                for c in &search.list().items()[v.cards.count()..] {
                    let card = TitleCardData {
                        name: c.display_name().into(),
                        meta: stats(c, false).into(),
                        ..Default::default()
                    };
                    let cover = c.cover.as_ref().and_then(|c| c.thumbnail.as_deref().or(c.best()));
                    v.cards.push(&mut app.images, card, url_image(Site::MangaLib, cover));
                }
                push(app);
            }),
            Ok(None) => return,
            Err(e) => v.error = Some(human_error(&e)),
        },
        Results::Users(search) => {
            let Some((ticket, req)) = search.next_request() else {
                return;
            };
            spawn(async move { req.run(&client).await }, move |app, result| {
                let v = &mut app.search;
                if serial != v.serial {
                    return;
                }
                let Results::Users(search) = &mut v.results else { return };
                v.error = search.apply(ticket, result).err().map(|e| human_error(&e));
                for user in &search.list().items()[v.rows.count()..] {
                    let row = RowData {
                        title: user.username.as_str().into(),
                        sub: user
                            .points_info
                            .as_ref()
                            .map(|p| format!("Уровень {} · Очки: {}", p.level, p.total_points))
                            .unwrap_or_default()
                            .into(),
                        shape: 1,
                        ..Default::default()
                    };
                    let avatar = user.avatar.as_ref().map(|a| a.url.as_str());
                    v.rows.push(&mut app.images, row, url_image(Site::MangaLib, avatar));
                }
                push(app);
            });
        }
    }
    push(app);
}

pub(super) fn url_image(site: Site, url: Option<&str>) -> Option<ImageReq> {
    let url = url.filter(|url| url.starts_with("https://") || url.starts_with("http://"))?;
    Some(ImageReq::Url {
        site,
        url: url.to_owned(),
    })
}

pub(super) fn stats(card: &EntityCard, all: bool) -> String {
    card.stats
        .iter()
        .filter(|s| all || matches!(s.tag.as_str(), "titles" | "subscribes"))
        .map(|s| {
            format!(
                "{} {}",
                if s.short.is_empty() {
                    s.value.to_string()
                } else {
                    s.short.clone()
                },
                s.label.to_lowercase()
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn open(app: &mut App, i: usize) {
    let v = &app.search;
    match &v.results {
        Results::Titles(_) => {
            if let Some((site, slug)) = v.titles.get(i) {
                app.open_title(*site, slug.clone());
            }
        }
        Results::Entities(search) => {
            if let Some(c) = search.list().items().get(i)
                && let Some(kind) = v.tab.kind()
            {
                app.open_entity(Site::MangaLib, kind, super::extras::entity_slug(&c.slug_url, c.id));
            }
        }
        Results::Users(search) => {
            if let Some(u) = search.list().items().get(i) {
                app.open_link(&format!("{}/ru/user/{}", Site::MangaLib.origin(), u.id));
            }
        }
        Results::Idle => {}
    }
}

fn push(app: &App) {
    let v = &app.search;
    let s = app.ui.global::<SearchState>();
    let sorts = v.tab.sorts();
    s.set_tab(v.tab);
    s.set_sorts(models::strings(sorts.iter().map(|p| p.1)));
    s.set_sort(sorts.iter().position(|p| Some(p.0) == v.sort).map_or(-1, |i| i as i32));
    s.set_cards(v.cards.rc());
    s.set_rows(v.rows.rc());
    let mut error = v.error.as_deref();
    let more = match &v.results {
        Results::Titles(sites) => {
            error = sites.iter().find_map(|s| s.error.as_deref());
            sites.iter().any(|s| s.catalog.has_next())
        }
        Results::Entities(search) => search.list().has_next(),
        Results::Users(search) => search.list().has_next(),
        Results::Idle => false,
    };
    s.set_state(models::list_state(ListStatus {
        loading: v.loading() || v.timer.running(),
        error,
        has_more: more,
        empty: v.cards.count() + v.rows.count() == 0,
        empty_text: if matches!(v.results, Results::Idle) {
            "Введите хотя бы два символа"
        } else {
            "Ничего не найдено"
        },
    }));
}

pub fn image_ready(app: &App, key: &str, image: &Image) {
    app.search.cards.image_ready(key, image);
    app.search.rows.image_ready(key, image);
}
