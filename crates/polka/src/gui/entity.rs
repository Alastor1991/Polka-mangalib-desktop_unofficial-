//! Карточка сущности, её тайтлы по сайтам и участники команды.
use libsocial::Site;
use libsocial::catalog::CatalogFilter;
use libsocial::media::TeamMember;
use libsocial::search::{EntityCard, EntityKind};
use polka_core::catalog::Catalog;
use polka_core::paging::Section;
use polka_core::search::EntityPage;
use slint::{ComponentHandle, Image};

use super::images::ImageReq;
use super::models::{self, CardList, ListStatus, RowList};
use super::rich::RichDoc;
use super::search::{stats, url_image};
use super::{App, AppWindow, EntityState, RowData, app_do, human_error};

pub(super) struct EntityView {
    pub site: Site,
    kind: EntityKind,
    page: EntityPage,
    // Гость видит общедоступные сведения из выдачи. Признаки аккаунта берём только из полной карточки.
    preview: Option<EntityCard>,
    doc: RichDoc,
    cover: Option<String>,
    links: Vec<(&'static str, String)>,
    sites: Vec<Site>,
    catalog: Option<Catalog>,
    titles: CardList,
    titles_error: Option<String>,
    members_tab: bool,
    members: Section<Vec<TeamMember>>,
    rows: RowList,
    ignored: bool,
    saving_ignore: bool,
}

impl EntityView {
    fn card(&self) -> Option<&EntityCard> {
        self.page.section().get().or(self.preview.as_ref())
    }
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<EntityState>();
    s.on_reload(|| app_do(load_card));
    s.on_toggle_star(|| app_do(toggle_star));
    s.on_toggle_ignore(|| app_do(toggle_ignore));
    s.on_tab_chosen(|members| {
        app_do(move |app| {
            let Some(v) = &mut app.entity else { return };
            v.members_tab = members;
            if members {
                load_members(app);
            }
            push(app);
        })
    });
    s.on_site_chosen(|i| {
        app_do(move |app| {
            let Some(v) = &mut app.entity else { return };
            let Some(&site) = v.sites.get(i as usize) else { return };
            let Some(catalog) = &mut v.catalog else { return };
            if catalog.site() != site {
                catalog.set_site(site);
                v.titles.clear();
                v.titles_error = None;
                load_titles(app);
            }
        })
    });
    s.on_more(|| {
        app_do(|app| {
            if app.entity.as_ref().is_some_and(|v| v.members_tab) {
                load_members(app);
            } else {
                load_titles(app);
            }
        })
    });
    s.on_open(|i| app_do(move |app| open_item(app, i as usize)));
    s.on_link(|url| app_do(move |app| app.open_link(&url)));
    s.on_team_link(|i| {
        app_do(move |app| {
            if let Some((_, url)) = app.entity.as_ref().and_then(|v| v.links.get(i as usize))
                && let Err(e) = open::that_detached(url)
            {
                app.toast(format!("Не открылась ссылка: {e}"));
            }
        })
    });
    s.on_picture(|i| {
        app_do(move |app| {
            if let Some(ImageReq::Url { url, .. }) = app.entity.as_ref().and_then(|v| v.doc.req_of(i as usize))
                && let Err(e) = open::that_detached(url)
            {
                app.toast(format!("Не открылась картинка: {e}"));
            }
        })
    });
}

pub fn open(app: &mut App, site: Site, kind: EntityKind, slug: String) {
    let logged_in = app.core.user_id.is_some();
    let preview = if logged_in {
        None
    } else {
        app.search.preview(kind, &slug).cloned()
    };
    app.entity = Some(EntityView {
        site,
        kind,
        page: EntityPage::new(kind, slug, logged_in),
        preview,
        doc: RichDoc::default(),
        cover: None,
        links: Vec::new(),
        sites: Vec::new(),
        catalog: None,
        titles: CardList::default(),
        titles_error: None,
        members_tab: false,
        members: Section::new(),
        rows: RowList::default(),
        ignored: false,
        saving_ignore: false,
    });
    if logged_in {
        load_card(app);
    } else {
        present(app);
    }
}

fn load_card(app: &mut App) {
    let Some(v) = &mut app.entity else { return };
    let Some((ticket, req)) = v.page.start_load() else {
        return;
    };
    let client = app.core.client.clone();
    app.spawn_for_page(async move { req.run(&client).await }, move |app, result| {
        let Some(v) = &mut app.entity else { return };
        v.page.loaded(ticket, result);
        present(app);
    });
    push(app);
}

fn present(app: &mut App) {
    let Some(v) = &mut app.entity else { return };
    let Some(card) = v.page.section().get().or(v.preview.as_ref()) else {
        push(app);
        return;
    };
    let s = app.ui.global::<EntityState>();
    s.set_name(card.display_name().into());
    s.set_alt(card.alt_names().join(" · ").into());
    s.set_stats(stats(card, true).into());
    v.doc = RichDoc::new(&card.description(), v.site);
    v.doc.load_images(&mut app.images);
    s.set_description(v.doc.rc());
    let req = url_image(v.site, card.cover.as_ref().and_then(|c| c.best()));
    let picture = req.as_ref().and_then(|r| app.images.request(r));
    s.set_has_cover(picture.is_some());
    s.set_cover(picture.map(|p| p.image()).unwrap_or_default());
    v.cover = req.map(|r| r.key());
    v.links = [("Сайт", &card.website), ("VK", &card.vk), ("Discord", &card.discord)]
        .into_iter()
        .filter_map(|(name, url)| {
            let url = url.as_deref()?.trim();
            (url.starts_with("https://") || url.starts_with("http://")).then(|| (name, url.to_owned()))
        })
        .collect();
    s.set_links(models::strings(v.links.iter().map(|p| p.0)));
    v.ignored = card.ignored_by_user.unwrap_or(false);
    v.sites = card.sites_with_titles().into_iter().filter_map(Site::from_id).collect();
    v.sites.sort_by_key(|s| std::cmp::Reverse(card.titles_on(s.id())));
    if v.sites.is_empty() {
        v.sites.push(v.site);
    }
    s.set_sites(models::strings(v.sites.iter().map(|site| site.name())));
    if v.catalog.is_none() {
        v.catalog = Some(Catalog::new(v.sites[0], CatalogFilter::of(v.kind.target(), card.id)));
        load_titles(app);
    }
    push(app);
}

fn toggle_star(app: &mut App) {
    let Some(v) = &mut app.entity else { return };
    if v.saving_ignore {
        return;
    }
    let Some((ticket, req)) = v.page.toggle() else { return };
    let client = app.core.client.clone();
    app.spawn_for_page(async move { req.run(&client).await }, move |app, result| {
        let Some(v) = &mut app.entity else { return };
        if let Err(e) = v.page.toggle_finished(ticket, result) {
            app.toast(human_error(&e));
            load_card(app);
        }
        push(app);
    });
    push(app);
}

fn toggle_ignore(app: &mut App) {
    let Some(v) = &mut app.entity else { return };
    if v.kind != EntityKind::Team || v.saving_ignore || v.page.is_busy() || v.page.needs_login() {
        return;
    }
    let Some(card) = v.page.section().get() else { return };
    let (id, ignore) = (card.id, !v.ignored);
    v.saving_ignore = true;
    v.ignored = ignore;
    let client = app.core.client.clone();
    app.spawn_for_page(
        async move { client.ignore_team(id, ignore).await },
        move |app, result| {
            let Some(v) = &mut app.entity else { return };
            v.saving_ignore = false;
            if let Err(e) = result {
                v.ignored = !ignore;
                app.toast(human_error(&e));
            }
            push(app);
        },
    );
    push(app);
}

fn load_titles(app: &mut App) {
    let Some(v) = &mut app.entity else { return };
    let Some(req) = v.catalog.as_mut().and_then(Catalog::next_request) else {
        return;
    };
    let ticket = req.ticket();
    let site = req.site;
    v.titles_error = None;
    let client = app.core.client.clone();
    app.spawn_for_page(async move { req.run(&client).await }, move |app, result| {
        let Some(v) = &mut app.entity else { return };
        let Some(catalog) = &mut v.catalog else { return };
        match catalog.apply(ticket, result) {
            Ok(items) => {
                for t in items {
                    v.titles.push(
                        &mut app.images,
                        models::title_card(t),
                        models::cover_req(t.site().unwrap_or(site), t),
                    );
                }
            }
            Err(e) => v.titles_error = Some(human_error(&e)),
        }
        push(app);
    });
    push(app);
}

fn load_members(app: &mut App) {
    let Some(v) = &mut app.entity else { return };
    let Some(id) = v.card().map(|c| c.id) else { return };
    let Some(ticket) = v.members.start() else { return };
    let client = app.core.client.clone();
    app.spawn_for_page(async move { client.team_members(id).await }, move |app, result| {
        let Some(v) = &mut app.entity else { return };
        v.members.finish(ticket, result.map_err(|e| human_error(&e)));
        if let Some(members) = v.members.get_mut() {
            members.retain(|m| m.user.as_ref().is_some_and(|u| u.id != 0));
            for m in members {
                let Some(u) = &m.user else { continue };
                let row = RowData {
                    title: u.username.as_str().into(),
                    sub: m.roles_string.as_str().into(),
                    shape: 1,
                    ..Default::default()
                };
                let avatar = u.avatar.as_ref().and_then(|a| a.url.as_deref());
                v.rows.push(&mut app.images, row, url_image(v.site, avatar));
            }
        }
        push(app);
    });
    push(app);
}

fn open_item(app: &mut App, index: usize) {
    let Some(v) = &app.entity else { return };
    if v.members_tab {
        if let Some(user) = v.members.get().and_then(|list| list.get(index)?.user.as_ref()) {
            app.open_link(&format!("{}/ru/user/{}", v.site.origin(), user.id));
        }
    } else if let Some(catalog) = &v.catalog
        && let Some(t) = catalog.items().get(index)
    {
        app.open_title(t.site().unwrap_or(catalog.site()), t.slug_url.clone());
    }
}

fn push(app: &App) {
    let Some(v) = &app.entity else { return };
    let s = app.ui.global::<EntityState>();
    s.set_ready(v.card().is_some());
    s.set_guest(v.page.needs_login());
    s.set_error(
        v.page
            .section()
            .error()
            .map(|error| human_error(&error))
            .unwrap_or_default()
            .into(),
    );
    s.set_team(v.kind == EntityKind::Team);
    s.set_members_tab(v.members_tab);
    s.set_ignored(v.ignored);
    s.set_busy(v.page.is_busy() || v.saving_ignore);
    let star = v.page.section().get().and_then(|c| c.subscription.as_ref());
    s.set_has_star(star.is_some());
    s.set_subscribed(star.is_some_and(|s| s.is_subscribed != v.page.is_busy()));
    s.set_members(v.rows.rc());
    s.set_titles(v.titles.rc());
    let status = if v.members_tab {
        ListStatus {
            loading: v.members.is_loading(),
            error: v.members.error(),
            empty: v.rows.count() == 0,
            has_more: false,
            empty_text: "Участников нет",
        }
    } else if let Some(catalog) = &v.catalog {
        s.set_site(v.sites.iter().position(|&s| s == catalog.site()).unwrap_or_default() as i32);
        ListStatus {
            loading: catalog.is_loading(),
            error: v.titles_error.as_deref(),
            empty: v.titles.count() == 0,
            has_more: catalog.has_next(),
            empty_text: "На этом сайте тайтлов нет",
        }
    } else {
        return;
    };
    s.set_state(models::list_state(status));
}

pub fn image_ready(app: &App, key: &str, image: &Image) {
    let Some(v) = &app.entity else { return };
    v.doc.image_ready(key, image);
    v.titles.image_ready(key, image);
    v.rows.image_ready(key, image);
    if v.cover.as_deref() == Some(key) {
        let s = app.ui.global::<EntityState>();
        s.set_cover(image.clone());
        s.set_has_cover(true);
    }
}
