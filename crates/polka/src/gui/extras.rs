//! Вкладки страницы тайтла кроме глав: о тайтле (своя оценка, подписки,
//! статистика, авторы), связанные, похожие, персонажи, отзывы, обложки.
//!
//! Состояние разделов ведёт ядро (`polka_core::extras::Extras`): каждый раздел
//! грузится, когда его вкладку открыли, правки видны сразу и откатываются при
//! ошибке. Здесь только запросы, карточки с картинками и отрисовка.

use std::collections::HashSet;
use std::future::Future;

use libsocial::comments::{Target, Vote, Votes};
use libsocial::media::{CharacterRole, ReviewDraft, StatBlock, TitleCharacter, VoiceSubscription};
use libsocial::rich::Doc;
use libsocial::search::EntityKind;
use libsocial::{Client, Site};
use polka_core::extras::Extras;
use polka_core::paging::{Section, SectionState};
use polka_core::title::TitlePage;
use slint::{ComponentHandle, Image, ModelRc, VecModel};

use super::images::ImageReq;
use super::models::{self, CardList, ListStatus, title_card};
use super::{
    App, AppWindow, ExtrasState, ListState, PeopleGroup, ReviewRow, StatLine, TitleCardData, ToggleLine, VoteInfo,
    app_do, human_error, spawn,
};

/// Вкладки по порядку. Нулевая – главы или серии, её рисует `title`.
const ABOUT: i32 = 1;
const RELATED: i32 = 2;
const SIMILAR: i32 = 3;
const CHARACTERS: i32 = 4;
const REVIEWS: i32 = 5;
const COVERS: i32 = 6;

const ROLES: [(Option<CharacterRole>, &str); 4] = [
    (None, "Все"),
    (Some(CharacterRole::Main), "Главные"),
    (Some(CharacterRole::Supporting), "Второстепенные"),
    (Some(CharacterRole::Background), "Фоновые"),
];
const REVIEW_SORTS: [(&str, &str); 4] = [
    ("newest", "Сначала новые"),
    ("oldest", "Сначала старые"),
    ("votes", "По голосам"),
    ("views", "По просмотрам"),
];
const EVALUATIONS: [(&str, &str); 3] = [
    ("positive", "Положительное"),
    ("neutral", "Нейтральное"),
    ("negative", "Отрицательное"),
];
/// Начало длинного отзыва в списке, в символах.
const PREVIEW: usize = 600;

pub struct ExtrasView {
    pub extras: Extras,
    tab: i32,
    related: CardList,
    /// Куда ведёт карточка связанного тайтла: сайт и адрес.
    related_links: Vec<(Site, String)>,
    similar: CardList,
    characters: CardList,
    /// Сколько персонажей уже в карточках.
    characters_shown: usize,
    characters_error: Option<String>,
    covers: CardList,
    reviews_error: Option<String>,
    /// Отзывы, развёрнутые целиком.
    expanded: HashSet<u64>,
    /// Люди тайтла по группам, как в разметке: вид и адрес страницы.
    people: Vec<Vec<(EntityKind, String)>>,
    /// Подписки на озвучку, как они идут в разметке.
    voice_lines: Vec<(String, VoiceSubscription)>,
    rating_busy: bool,
    /// Отзыв, удаление которого надо подтвердить вторым нажатием.
    confirm_delete: Option<u64>,
    form_open: bool,
    sending: bool,
    /// Открытая обложка: ключ картинки и адрес оригинала.
    viewer: Option<(String, String)>,
}

fn view_mut(app: &mut App) -> Option<&mut ExtrasView> {
    app.title.as_mut()?.extras.as_mut()
}

fn view(app: &App) -> Option<&ExtrasView> {
    app.title.as_ref()?.extras.as_ref()
}

fn title_page(app: &App) -> Option<&TitlePage> {
    app.title.as_ref()?.page.as_ref()
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<ExtrasState>();
    s.set_roles(models::strings(ROLES.iter().map(|(_, l)| *l)));
    s.set_review_sorts(models::strings(REVIEW_SORTS.iter().map(|(_, l)| *l)));
    s.set_evaluations(models::strings(EVALUATIONS.iter().map(|(_, l)| *l)));
    s.set_scores(models::strings((1..=10).rev().map(|n| n.to_string())));

    s.on_tab_chosen(|i| {
        app_do(move |app| {
            // Без разделов (страница без сети) есть только главы.
            if let Some(v) = view_mut(app) {
                v.tab = i;
            }
            ensure(app);
            push(app);
        })
    });
    s.on_retry_about(|| app_do(|app| retry(app, ABOUT)));
    s.on_retry_related(|| app_do(|app| retry(app, RELATED)));
    s.on_retry_similar(|| app_do(|app| retry(app, SIMILAR)));
    s.on_retry_covers(|| app_do(|app| retry(app, COVERS)));
    s.on_rate(|score| app_do(move |app| rate(app, score.clamp(0, 10) as u8)));
    s.on_person(|g, n| {
        app_do(move |app| {
            let Some(target) = view(app).and_then(|v| v.people.get(g as usize)?.get(n as usize).cloned()) else {
                return;
            };
            let site = view(app).map(|v| v.extras.site).unwrap_or(Site::MangaLib);
            app.open_entity(site, target.0, target.1);
        })
    });
    s.on_branch_sub(|i| app_do(move |app| toggle_branch(app, i as usize)));
    s.on_voice_sub(|i| app_do(move |app| toggle_voice(app, i as usize)));
    s.on_open_related(|i| {
        app_do(move |app| {
            if let Some((site, slug)) = view(app).and_then(|v| v.related_links.get(i as usize).cloned()) {
                app.open_title(site, slug);
            }
        })
    });
    s.on_open_similar(|i| {
        app_do(move |app| {
            let Some(v) = view(app) else { return };
            let Some(s) = v.extras.similar.get().and_then(|l| l.get(i as usize)) else {
                return;
            };
            let site = s.media.site().unwrap_or(v.extras.site);
            let slug = s.media.slug_url.clone();
            app.open_title(site, slug);
        })
    });
    s.on_vote_similar(|i, up| app_do(move |app| vote_similar(app, i as usize, up)));
    s.on_role_chosen(|i| {
        app_do(move |app| {
            let Some(&(role, _)) = ROLES.get(i as usize) else {
                return;
            };
            let Some(v) = view_mut(app) else { return };
            if v.extras.characters.role() == role {
                return;
            }
            v.extras.characters.set_role(role);
            v.characters.clear();
            v.characters_shown = 0;
            v.characters_error = None;
            load_characters(app);
        })
    });
    s.on_character(|i| {
        app_do(move |app| {
            let Some(v) = view(app) else { return };
            let Some(c) = v.extras.characters.items().get(i as usize) else {
                return;
            };
            let (site, slug) = (v.extras.site, entity_slug(&c.card.slug_url, c.card.id));
            app.open_entity(site, EntityKind::Character, slug);
        })
    });
    s.on_characters_more(|| app_do(load_characters));
    s.on_characters_retry(|| {
        app_do(|app| {
            if let Some(v) = view_mut(app) {
                v.characters_error = None;
            }
            load_characters(app);
        })
    });
    s.on_review_sort_chosen(|i| {
        app_do(move |app| {
            let Some(&(sort, _)) = REVIEW_SORTS.get(i as usize) else {
                return;
            };
            let Some(v) = view_mut(app) else { return };
            let mut filter = v.extras.reviews.filter().clone();
            filter.sort = Some(sort.to_string());
            v.extras.reviews.set_filter(filter);
            v.reviews_error = None;
            load_reviews(app);
        })
    });
    s.on_reviews_more(|| app_do(load_reviews));
    s.on_reviews_retry(|| {
        app_do(|app| {
            if let Some(v) = view_mut(app) {
                v.reviews_error = None;
            }
            load_reviews(app);
        })
    });
    s.on_review_expand(|i| {
        app_do(move |app| {
            let Some(v) = view_mut(app) else { return };
            let Some(id) = v.extras.reviews.items().get(i as usize).map(|r| r.id) else {
                return;
            };
            if !v.expanded.remove(&id) {
                v.expanded.insert(id);
            }
            push(app);
        })
    });
    s.on_review_vote(|i, up| app_do(move |app| vote_review(app, i as usize, up)));
    s.on_review_comments(|i| {
        app_do(move |app| {
            let Some(v) = view(app) else { return };
            let Some(r) = v.extras.reviews.items().get(i as usize) else {
                return;
            };
            let (site, id, title_id) = (v.extras.site, r.id, v.extras.title_id);
            let heading = format!("Комментарии · {}", r.title);
            super::comments::open(app, site, Target::Review(id), Some(title_id), heading);
        })
    });
    s.on_review_delete(|i| app_do(move |app| delete_review(app, i as usize)));
    s.on_write_review(|| {
        app_do(|app| {
            if app.core.user_id.is_none() {
                app.toast("Писать отзывы можно после входа (Настройки → Войти).");
                return;
            }
            let Some(v) = view_mut(app) else { return };
            v.form_open = true;
            let s = app.ui.global::<ExtrasState>();
            s.set_form_title("".into());
            s.set_form_text("".into());
            s.set_form_evaluation(0);
            s.set_form_score(0);
            s.set_form_full(false);
            push(app);
        })
    });
    s.on_form_cancel(|| {
        app_do(|app| {
            if let Some(v) = view_mut(app)
                && !v.sending
            {
                v.form_open = false;
            }
            push(app);
        })
    });
    s.on_form_send(|draft| app_do(move |app| send_review(app, draft)));
    s.on_cover(|i| app_do(move |app| open_cover(app, i as usize)));
    s.on_viewer_close(|| {
        app_do(|app| {
            if let Some(v) = view_mut(app) {
                v.viewer = None;
            }
            push(app);
        })
    });
    s.on_viewer_browser(|| {
        app_do(|app| {
            if let Some((_, url)) = view(app).and_then(|v| v.viewer.as_ref())
                && url.starts_with("https://")
            {
                let _ = open::that_detached(url);
            }
        })
    });
}

/// Страница тайтла открыта заново: разделов ещё нет, видны главы.
pub fn reset(app: &mut App) {
    let s = app.ui.global::<ExtrasState>();
    s.set_tabs(models::strings(Vec::<String>::new()));
    s.set_tab(0);
    s.set_form_open(false);
    s.set_viewer_open(false);
}

/// Страница загрузилась. Без сети разделов нет: только скачанные главы.
pub fn attach(app: &mut App) {
    let Some(page) = title_page(app) else { return };
    let created = (!page.data.offline).then(|| ExtrasView {
        extras: Extras::of(page),
        tab: 0,
        related: CardList::default(),
        related_links: Vec::new(),
        similar: CardList::default(),
        characters: CardList::default(),
        characters_shown: 0,
        characters_error: None,
        covers: CardList::default(),
        reviews_error: None,
        expanded: HashSet::new(),
        people: Vec::new(),
        voice_lines: Vec::new(),
        rating_busy: false,
        confirm_delete: None,
        form_open: false,
        sending: false,
        viewer: None,
    });
    let anime = page.site.is_anime();
    if let Some(title) = &mut app.title {
        title.extras = created;
    }
    let s = app.ui.global::<ExtrasState>();
    let tabs: Vec<&str> = if view(app).is_some() {
        vec![
            if anime { "Серии" } else { "Главы" },
            "О тайтле",
            "Связанное",
            "Похожее",
            "Персонажи",
            "Отзывы",
            "Обложки",
        ]
    } else {
        Vec::new()
    };
    s.set_tabs(models::strings(tabs));
    s.set_related(ModelRc::default());
    s.set_similar(ModelRc::default());
    s.set_characters(ModelRc::default());
    s.set_covers(ModelRc::default());
    if let Some(v) = view(app) {
        s.set_related(v.related.rc());
        s.set_similar(v.similar.rc());
        s.set_characters(v.characters.rc());
        s.set_covers(v.covers.rc());
    }
    fill_about(app);
    push(app);
}

/// Пришли данные аккаунта: подписки и оценка зависят от входа.
pub fn on_account(app: &mut App) {
    if view(app).is_some_and(|v| v.tab == ABOUT) {
        ensure(app);
    }
    push(app);
}

/// Грузит то, что нужно открытой вкладке и ещё не загружено.
fn ensure(app: &mut App) {
    let Some(tab) = view(app).map(|v| v.tab) else { return };
    let logged_in = app.core.user_id.is_some();
    match tab {
        ABOUT => {
            section(
                app,
                |e| &mut e.stats,
                |c, site, slug, _| async move { c.title_stats(site, &slug).await },
            );
            if logged_in {
                let site = view(app).map(|v| v.extras.site).unwrap_or(Site::MangaLib);
                if !site.is_anime() {
                    section(
                        app,
                        |e| &mut e.branches,
                        |c, site, _, id| async move { c.branches(site, id).await },
                    );
                }
                if !site.is_ranobe() {
                    section(
                        app,
                        |e| &mut e.voices,
                        |c, site, slug, _| async move { c.voice_subscriptions(site, &slug).await },
                    );
                }
            }
        }
        RELATED => section(
            app,
            |e| &mut e.relations,
            |c, site, slug, _| async move { c.relations(site, &slug).await },
        ),
        SIMILAR => section(
            app,
            |e| &mut e.similar,
            |c, site, slug, _| async move { c.similar(site, &slug).await },
        ),
        COVERS => section(
            app,
            |e| &mut e.covers,
            |c, site, slug, _| async move { c.covers(site, &slug).await },
        ),
        CHARACTERS
            if view(app).is_some_and(|v| v.extras.characters.items().is_empty() && v.characters_error.is_none()) =>
        {
            load_characters(app)
        }
        REVIEWS if view(app).is_some_and(|v| v.extras.reviews.items().is_empty() && v.reviews_error.is_none()) => {
            load_reviews(app)
        }
        _ => {}
    }
}

/// «Ещё раз» у раздела, который не загрузился.
fn retry(app: &mut App, tab: i32) {
    if let Some(v) = view_mut(app) {
        v.tab = tab;
    }
    ensure(app);
    push(app);
}

/// Запрашивает раздел, если он ещё не загружен и не грузится. Ответ на запрос
/// прежней страницы ядро отбросит по метке.
fn section<T, F>(
    app: &mut App,
    get: fn(&mut Extras) -> &mut Section<T>,
    request: impl FnOnce(Client, Site, String, u64) -> F,
) where
    T: Send + 'static,
    F: Future<Output = libsocial::Result<T>> + Send + 'static,
{
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    let Some(ticket) = get(&mut v.extras).start() else {
        return;
    };
    let future = request(client, v.extras.site, v.extras.slug.clone(), v.extras.title_id);
    spawn(
        async move { future.await.map_err(|e| human_error(&e)) },
        move |app, result| {
            let Some(v) = view_mut(app) else { return };
            get(&mut v.extras).finish(ticket, result);
            fill_section(app);
            push(app);
        },
    );
}

/// Раздел загрузился: карточки с картинками строятся один раз.
fn fill_section(app: &mut App) {
    let App { title, images, .. } = app;
    let Some(v) = title.as_mut().and_then(|t| t.extras.as_mut()) else {
        return;
    };
    let site = v.extras.site;
    if let Some(list) = v.extras.relations.get()
        && v.related_links.len() != list.len()
    {
        v.related.clear();
        v.related_links.clear();
        for r in list {
            let rsite = r.media.site().unwrap_or(site);
            let mut card = title_card(&r.media);
            let kind = r.related_type.as_ref().map(|l| l.label.as_str()).unwrap_or("");
            card.meta = if rsite == site {
                kind.to_string()
            } else {
                format!("{kind} · {}", rsite.name())
            }
            .trim_start_matches(" · ")
            .into();
            v.related.push(images, card, models::cover_req(rsite, &r.media));
            v.related_links.push((rsite, r.media.slug_url.clone()));
        }
    }
    if let Some(list) = v.extras.similar.get()
        && v.similar.count() != list.len()
    {
        v.similar.clear();
        for s in list {
            let ssite = s.media.site().unwrap_or(site);
            let mut card = title_card(&s.media);
            let kind = s.media.kind.as_ref().map(|k| k.label.as_str()).unwrap_or("");
            card.meta = [s.similar.as_str(), kind]
                .into_iter()
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
                .into();
            v.similar.push(images, card, models::cover_req(ssite, &s.media));
        }
    }
    if let Some(list) = v.extras.covers.get()
        && v.covers.count() != list.len()
    {
        v.covers.clear();
        for (n, c) in list.iter().enumerate() {
            let small = c
                .cover
                .as_ref()
                .and_then(|f| f.md.as_deref().or(f.default.as_deref()).or(f.thumbnail.as_deref()));
            let card = TitleCardData {
                name: c.info.clone().unwrap_or_else(|| format!("Обложка {}", n + 1)).into(),
                meta: "".into(),
                badge: "".into(),
                cover: Image::default(),
                has_cover: false,
            };
            let req = small.map(|url| ImageReq::Url {
                site,
                url: url.to_string(),
            });
            v.covers.push(images, card, req);
        }
    }
}

// ---------------------------------------------------------------- о тайтле

/// Авторы, художники, издатели, франшиза и команды из карточки тайтла.
fn fill_about(app: &mut App) {
    let Some(page) = title_page(app) else { return };
    let d = &page.data.details;
    let groups = [
        ("Автор", &d.authors),
        ("Художник", &d.artists),
        ("Издатель", &d.publisher),
        ("Франшиза", &d.franchise),
    ];
    let mut labels = Vec::new();
    let mut targets = Vec::new();
    for (label, list) in groups {
        let items: Vec<_> = list
            .iter()
            .filter_map(|e| {
                let kind = entity_kind(&e.model)?;
                Some((
                    e.display_name().to_string(),
                    kind,
                    entity_slug(e.slug_url.as_deref().unwrap_or(""), e.id),
                ))
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        labels.push(PeopleGroup {
            label: label.into(),
            names: models::strings(items.iter().map(|(n, _, _)| n.clone())),
        });
        targets.push(items.into_iter().map(|(_, k, s)| (k, s)).collect::<Vec<_>>());
    }
    let teams: Vec<_> = d
        .teams
        .iter()
        .filter(|t| t.slug_url.is_some())
        .map(|t| (t.name.clone(), t.slug_url.clone().unwrap_or_default()))
        .collect();
    if !teams.is_empty() {
        labels.push(PeopleGroup {
            label: if page.site.is_anime() {
                "Озвучка и субтитры"
            } else {
                "Переводчики"
            }
            .into(),
            names: models::strings(teams.iter().map(|(n, _)| n.clone())),
        });
        targets.push(teams.into_iter().map(|(_, s)| (EntityKind::Team, s)).collect());
    }

    let mut details = Vec::new();
    if let Some(s) = &d.scanlate_status {
        details.push(format!("Перевод: {}", s.label.to_lowercase()));
    }
    if let Some(v) = &d.views {
        details.push(format!(
            "Просмотров: {}",
            v.short.clone().unwrap_or_else(|| v.total.to_string())
        ));
    }
    let other = d.other_names.join(" · ");
    let tags = d.tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", ");
    let voice_lines = voice_lines(page);

    let s = app.ui.global::<ExtrasState>();
    s.set_people(ModelRc::new(VecModel::from(labels)));
    s.set_details(details.join(" · ").into());
    s.set_other_names(other.into());
    s.set_tags(tags.into());
    if let Some(v) = view_mut(app) {
        v.people = targets;
        v.voice_lines = voice_lines;
    }
}

/// Подписки на озвучку, которые можно включить. У аниме – любая озвучка, любые
/// субтитры и каждая команда; у манги – новые озвучки глав.
fn voice_lines(page: &TitlePage) -> Vec<(String, VoiceSubscription)> {
    let sub = |team_id, translation_type| VoiceSubscription {
        team_id,
        translation_type,
    };
    if page.site.is_ranobe() {
        return Vec::new();
    }
    if !page.site.is_anime() {
        return vec![("Новые озвучки глав".into(), sub(0, None))];
    }
    let mut lines = vec![
        ("Новые серии в любой озвучке".to_string(), sub(0, Some(2))),
        ("Новые серии с любыми субтитрами".to_string(), sub(0, Some(1))),
    ];
    for t in &page.data.details.teams {
        let kind = t
            .details
            .as_ref()
            .and_then(|d| d.get("branch_id"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if kind != 1 {
            lines.push((format!("{} – озвучка", t.name), sub(t.id, Some(2))));
        }
        if kind != 2 {
            lines.push((format!("{} – субтитры", t.name), sub(t.id, Some(1))));
        }
    }
    lines
}

fn rate(app: &mut App, score: u8) {
    if app.core.user_id.is_none() {
        app.toast("Оценивать можно после входа (Настройки → Войти).");
        return;
    }
    let client = app.core.client.clone();
    let Some(title) = app.title.as_mut() else { return };
    let Some(page) = title.page.as_mut() else { return };
    if !page.rate(score) {
        return;
    }
    let (site, slug, id) = (page.site, page.slug.clone(), page.title_id());
    if let Some(v) = title.extras.as_mut() {
        v.rating_busy = true;
    }
    super::title::push(app);
    push(app);
    spawn(
        async move { client.rate_title(site, id, score).await.map_err(|e| human_error(&e)) },
        move |app, result| {
            let Some(title) = app.title.as_mut().filter(|t| t.site == site && t.slug == slug) else {
                return;
            };
            if let Some(v) = title.extras.as_mut() {
                v.rating_busy = false;
            }
            let Some(page) = title.page.as_mut() else { return };
            match result {
                Ok(rating) => page.rating_saved(rating),
                Err(e) => {
                    page.rating_failed();
                    app.toast(format!("Оценка не сохранилась: {e}"));
                }
            }
            super::title::push(app);
            push(app);
        },
    );
}

fn toggle_branch(app: &mut App, index: usize) {
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    let Some(id) = v.extras.branches.get().and_then(|l| l.get(index)).map(|b| b.id) else {
        return;
    };
    if !v.extras.toggle_branch(id) {
        return;
    }
    let site = v.extras.site;
    push(app);
    spawn(
        async move {
            client
                .toggle_branch_subscription(site, id)
                .await
                .map_err(|e| human_error(&e))
        },
        move |app, result| {
            let Some(v) = view_mut(app) else { return };
            match result {
                Ok(branch) => v.extras.branch_saved(branch),
                Err(e) => {
                    v.extras.branch_failed(id);
                    app.toast(format!("Подписка не сохранилась: {e}"));
                }
            }
            push(app);
        },
    );
}

fn toggle_voice(app: &mut App, index: usize) {
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    let Some(&(_, sub)) = v.voice_lines.get(index) else {
        return;
    };
    let Some(list) = v.extras.toggle_voice(sub) else {
        return;
    };
    let (site, id) = (v.extras.site, v.extras.title_id);
    push(app);
    spawn(
        async move {
            client
                .set_voice_subscriptions(site, id, &list)
                .await
                .map_err(|e| human_error(&e))
        },
        move |app, result| {
            let Some(v) = view_mut(app).filter(|v| v.extras.title_id == id) else {
                return;
            };
            match result {
                Ok(list) => v.extras.voices_saved(list),
                Err(e) => {
                    v.extras.voices_failed();
                    app.toast(format!("Подписка не сохранилась: {e}"));
                }
            }
            push(app);
        },
    );
}

// ---------------------------------------------------------------- похожие

fn vote_similar(app: &mut App, index: usize, up: bool) {
    if app.core.user_id.is_none() {
        app.toast("Голосовать можно после входа (Настройки → Войти).");
        return;
    }
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    let Some(id) = v.extras.similar.get().and_then(|l| l.get(index)).map(|s| s.id) else {
        return;
    };
    let vote = if up { Vote::Up } else { Vote::Down };
    let Some(before) = v.extras.vote_similar(id, vote) else {
        return;
    };
    let title_id = v.extras.title_id;
    push(app);
    spawn(
        async move { client.vote_similar(id, vote).await.map_err(|e| human_error(&e)) },
        move |app, result| {
            if let Err(e) = result {
                if let Some(v) = view_mut(app).filter(|v| v.extras.title_id == title_id) {
                    v.extras.restore_similar_votes(id, before);
                }
                app.toast(format!("Голос не учёлся: {e}"));
            }
            push(app);
        },
    );
}

// ---------------------------------------------------------------- персонажи

fn load_characters(app: &mut App) {
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    let Some(request) = v.extras.characters.next_request() else {
        return;
    };
    push(app);
    spawn(
        {
            let request = request.clone();
            async move { request.run(&client).await.map_err(|e| human_error(&e)) }
        },
        move |app, result| {
            let App { title, images, .. } = &mut *app;
            let Some(v) = title.as_mut().and_then(|t| t.extras.as_mut()) else {
                return;
            };
            match v.extras.characters.apply(request.ticket(), result) {
                Ok(items) => {
                    v.characters_error = None;
                    for c in items.iter().skip(v.characters_shown) {
                        let (card, req) = character_card(request.site, c);
                        v.characters.push(images, card, req);
                    }
                    v.characters_shown = v.extras.characters.items().len();
                }
                Err(e) => v.characters_error = Some(e),
            }
            push(app);
        },
    );
}

fn character_card(site: Site, c: &TitleCharacter) -> (TitleCardData, Option<ImageReq>) {
    let role = c
        .details
        .as_ref()
        .and_then(|d| d.get("position"))
        .and_then(|p| p.get("label"))
        .and_then(|l| l.as_str())
        .unwrap_or("");
    let name = c
        .card
        .rus_name
        .as_deref()
        .filter(|n| !n.is_empty())
        .unwrap_or(&c.card.name);
    let req = c
        .card
        .cover
        .as_ref()
        .and_then(|cv| cv.thumbnail.as_deref().or(cv.best()))
        .map(|url| ImageReq::Url {
            site,
            url: url.to_string(),
        });
    let card = TitleCardData {
        name: name.into(),
        meta: role.into(),
        badge: "".into(),
        cover: Image::default(),
        has_cover: false,
    };
    (card, req)
}

// ---------------------------------------------------------------- отзывы

fn load_reviews(app: &mut App) {
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    let Some(request) = v.extras.reviews.next_request() else {
        return;
    };
    push(app);
    spawn(
        {
            let request = request.clone();
            async move { request.run(&client).await.map_err(|e| human_error(&e)) }
        },
        move |app, result| {
            let Some(v) = view_mut(app) else { return };
            match v.extras.reviews.apply(request.ticket(), result) {
                Ok(_) => v.reviews_error = None,
                Err(e) => v.reviews_error = Some(e),
            }
            push(app);
        },
    );
}

fn vote_review(app: &mut App, index: usize, up: bool) {
    if app.core.user_id.is_none() {
        app.toast("Голосовать можно после входа (Настройки → Войти).");
        return;
    }
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    let Some(id) = v.extras.reviews.items().get(index).map(|r| r.id) else {
        return;
    };
    let vote = if up { Vote::Up } else { Vote::Down };
    let Some(before) = v.extras.reviews.vote(id, vote) else {
        return;
    };
    let title_id = v.extras.title_id;
    push(app);
    spawn(
        async move { client.vote_review(id, vote).await.map_err(|e| human_error(&e)) },
        move |app, result| {
            if let Err(e) = result {
                if let Some(v) = view_mut(app).filter(|v| v.extras.title_id == title_id) {
                    v.extras.reviews.restore_votes(id, before);
                }
                app.toast(format!("Голос не учёлся: {e}"));
            }
            push(app);
        },
    );
}

/// Удаление своего отзыва: первое нажатие спрашивает, второе удаляет.
fn delete_review(app: &mut App, index: usize) {
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    let Some(id) = v.extras.reviews.items().get(index).map(|r| r.id) else {
        return;
    };
    let title_id = v.extras.title_id;
    if v.confirm_delete != Some(id) {
        v.confirm_delete = Some(id);
        app.toast("Нажмите «Удалить» ещё раз, чтобы удалить отзыв.");
        return;
    }
    v.confirm_delete = None;
    spawn(
        async move { client.delete_review(id).await.map_err(|e| human_error(&e)) },
        move |app, result| {
            match result {
                Ok(()) => {
                    if let Some(v) = view_mut(app).filter(|v| v.extras.title_id == title_id) {
                        v.extras.reviews.remove(id);
                    }
                    app.toast("Отзыв удалён");
                }
                Err(e) => app.toast(format!("Отзыв не удалился: {e}")),
            }
            push(app);
        },
    );
}

fn send_review(app: &mut App, draft: bool) {
    let s = app.ui.global::<ExtrasState>();
    let title = s.get_form_title().trim().to_string();
    let text = s.get_form_text().trim().to_string();
    let evaluation = EVALUATIONS
        .get(s.get_form_evaluation().max(0) as usize)
        .map(|(k, _)| *k)
        .unwrap_or("neutral");
    let score = (10 - s.get_form_score().clamp(0, 9)) as u8;
    let full = s.get_form_full();
    if title.is_empty() || text.is_empty() {
        app.toast("Нужны заголовок и текст отзыва.");
        return;
    }
    let client = app.core.client.clone();
    let Some(v) = view_mut(app) else { return };
    if v.sending {
        return;
    }
    v.sending = true;
    let review = ReviewDraft {
        site: v.extras.site,
        title_id: v.extras.title_id,
        title,
        text: Doc::from_plain(&text),
        evaluation: evaluation.to_string(),
        score,
        full,
        draft,
    };
    let title_id = v.extras.title_id;
    push(app);
    spawn(
        async move { client.create_review(&review).await.map_err(|e| human_error(&e)) },
        move |app, result| {
            let Some(v) = view_mut(app).filter(|v| v.extras.title_id == title_id) else {
                return;
            };
            v.sending = false;
            match result {
                Ok(_) => {
                    v.form_open = false;
                    v.reviews_error = None;
                    v.extras.reviews.reload();
                    app.toast(if draft {
                        "Черновик сохранён"
                    } else {
                        "Отзыв опубликован"
                    });
                    load_reviews(app);
                }
                Err(e) => app.toast(format!("Отзыв не отправился: {e}")),
            }
            push(app);
        },
    );
}

// ---------------------------------------------------------------- обложки

fn open_cover(app: &mut App, index: usize) {
    let Some(v) = view(app) else { return };
    let site = v.extras.site;
    let Some(c) = v.extras.covers.get().and_then(|l| l.get(index)) else {
        return;
    };
    let Some(full) = c.cover.as_ref() else { return };
    let Some(url) = full
        .orig
        .as_deref()
        .or(full.default.as_deref())
        .or(full.md.as_deref())
        .map(str::to_string)
    else {
        return;
    };
    let caption = c.info.clone().unwrap_or_default();
    let req = ImageReq::Url { site, url: url.clone() };
    let key = req.key();
    let ready = app.images.request(&req);
    if let Some(v) = view_mut(app) {
        v.viewer = Some((key, url));
    }
    let s = app.ui.global::<ExtrasState>();
    s.set_viewer_caption(caption.into());
    s.set_viewer_loaded(ready.is_some());
    s.set_viewer_image(ready.map(|p| p.image()).unwrap_or_default());
    push(app);
}

pub fn image_ready(app: &mut App, key: &str, image: &Image) {
    let Some(v) = view(app) else { return };
    v.related.image_ready(key, image);
    v.similar.image_ready(key, image);
    v.characters.image_ready(key, image);
    v.covers.image_ready(key, image);
    if v.viewer.as_ref().is_some_and(|(k, _)| k == key) {
        let s = app.ui.global::<ExtrasState>();
        s.set_viewer_image(image.clone());
        s.set_viewer_loaded(true);
    }
}

// ---------------------------------------------------------------- отрисовка

fn section_state<T>(section: &Section<T>, empty: impl Fn(&T) -> bool, empty_text: &str) -> ListState {
    models::list_state(ListStatus {
        loading: section.is_loading(),
        error: section.error(),
        has_more: false,
        empty: match section.state() {
            SectionState::Ready(v) => empty(v),
            _ => false,
        },
        empty_text,
    })
}

fn stat_lines(block: &StatBlock, label: impl Fn(&str) -> String) -> Vec<StatLine> {
    block
        .stats
        .iter()
        .map(|r| StatLine {
            label: label(&r.label).into(),
            value: r.value.to_string().into(),
            share: (r.percent / 100.0).clamp(0.0, 1.0),
        })
        .collect()
}

fn vote_info(v: &Votes) -> VoteInfo {
    VoteInfo {
        up: v.up as i32,
        down: v.down as i32,
        mine: match v.user {
            Some(Vote::Up) => 1,
            Some(Vote::Down) => -1,
            None => 0,
        },
    }
}

/// Кладёт состояние вкладок в разметку. Карточки с картинками живут в своих
/// моделях и здесь не пересобираются.
pub fn push(app: &mut App) {
    let s = app.ui.global::<ExtrasState>();
    let logged_in = app.core.user_id.is_some();
    let my_id = app.core.user_id;
    let rating = title_page(app).map(|p| p.rating());
    let Some(v) = view(app) else {
        s.set_tab(0);
        return;
    };
    let e = &v.extras;
    s.set_tab(v.tab);
    s.set_can_vote(logged_in);

    // О тайтле.
    s.set_can_rate(logged_in);
    s.set_rating_busy(v.rating_busy);
    if let Some(r) = rating {
        s.set_my_rating(r.user as i32);
        let votes = r.votes_formatted.clone().unwrap_or_else(|| r.votes.to_string());
        s.set_rating_text(
            if r.votes > 0 {
                format!("★ {:.1} · оценок: {votes}", r.average)
            } else {
                "Оценок пока нет".to_string()
            }
            .into(),
        );
    }
    s.set_stats_loading(e.stats.is_loading());
    s.set_stats_error(e.stats.error().unwrap_or_default().into());
    let (bookmarks, ratings) = match e.stats.get() {
        Some(st) => (
            stat_lines(&st.bookmarks, str::to_string),
            stat_lines(&st.rating, |l| format!("★ {l}")),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let stats = e.stats.get();
    s.set_bookmarks_total(
        stats
            .filter(|st| st.bookmarks.count > 0)
            .map(|st| format!("В закладках у {} читателей", st.bookmarks.count))
            .unwrap_or_default()
            .into(),
    );
    s.set_ratings_total(
        stats
            .filter(|st| st.rating.count > 0)
            .map(|st| format!("Оценили {} читателей", st.rating.count))
            .unwrap_or_default()
            .into(),
    );
    s.set_bookmark_stats(ModelRc::new(VecModel::from(bookmarks)));
    s.set_rating_stats(ModelRc::new(VecModel::from(ratings)));

    s.set_subs_visible(logged_in);
    let mut branch_lines = Vec::new();
    if let Some(list) = e.branches.get() {
        let several = list.len() > 1;
        for b in list {
            let who = b.teams.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", ");
            let label = match (several, who.is_empty()) {
                (true, false) => format!("Новые главы в переводе {who}"),
                (true, true) => format!(
                    "Новые главы: {}",
                    b.name.clone().unwrap_or_else(|| format!("ветка {}", b.id))
                ),
                (false, _) => "Новые главы".to_string(),
            };
            branch_lines.push(ToggleLine {
                label: label.into(),
                on: b.notify,
            });
        }
    }
    s.set_branch_subs(ModelRc::new(VecModel::from(branch_lines)));
    let voice_lines: Vec<ToggleLine> = if e.voices.get().is_some() {
        v.voice_lines
            .iter()
            .map(|(label, sub)| ToggleLine {
                label: label.as_str().into(),
                on: e.voice_subscribed(*sub),
            })
            .collect()
    } else {
        Vec::new()
    };
    s.set_voice_subs(ModelRc::new(VecModel::from(voice_lines)));
    s.set_subs_error(e.branches.error().or(e.voices.error()).unwrap_or_default().into());

    // Связанное, похожее, обложки.
    s.set_related_state(section_state(&e.relations, Vec::is_empty, "Связанных тайтлов нет."));
    s.set_similar_state(section_state(&e.similar, Vec::is_empty, "Похожих пока не предложили."));
    s.set_covers_state(section_state(&e.covers, Vec::is_empty, "Других обложек нет."));
    let votes: Vec<VoteInfo> = e
        .similar
        .get()
        .map(|l| l.iter().map(|s| vote_info(&s.votes)).collect())
        .unwrap_or_default();
    s.set_similar_votes(ModelRc::new(VecModel::from(votes)));

    // Персонажи.
    let role = ROLES.iter().position(|(r, _)| *r == e.characters.role()).unwrap_or(0);
    s.set_role(role as i32);
    s.set_characters_state(models::list_state(ListStatus {
        loading: e.characters.is_loading(),
        error: v.characters_error.as_deref(),
        has_more: e.characters.has_next(),
        empty: e.characters.items().is_empty() && !e.characters.has_next(),
        empty_text: "Персонажей нет.",
    }));

    // Отзывы.
    let sort = e.reviews.filter().sort.as_deref().unwrap_or("newest");
    s.set_review_sort(REVIEW_SORTS.iter().position(|(k, _)| *k == sort).unwrap_or(0) as i32);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let rows: Vec<ReviewRow> = e
        .reviews
        .items()
        .iter()
        .map(|r| {
            let full = r.text().plain_text();
            let expanded = v.expanded.contains(&r.id);
            let long = full.chars().count() > PREVIEW + 100;
            let text = if long && !expanded {
                let cut: String = full.chars().take(PREVIEW).collect();
                format!("{}…", cut.trim_end())
            } else {
                full
            };
            let mut meta = vec![
                r.kind
                    .as_ref()
                    .map(|k| k.label.clone())
                    .unwrap_or_else(|| "Отзыв".into()),
            ];
            if let Some(ev) = &r.evaluation {
                meta.push(ev.label.to_lowercase());
            }
            if let Some(score) = r.rating.first().filter(|s| s.value > 0) {
                meta.push(format!("★ {}", score.value));
            }
            ReviewRow {
                author: r.user.as_ref().map(|u| u.username.clone()).unwrap_or_default().into(),
                date: r
                    .created_at
                    .as_deref()
                    .map(|d| models::ago(d, now))
                    .unwrap_or_default()
                    .into(),
                heading: r.title.as_str().into(),
                meta: meta.join(" · ").into(),
                evaluation: match r.evaluation.as_ref().map(|l| l.id.as_str()) {
                    Some("positive") => 1,
                    Some("negative") => -1,
                    _ => 0,
                },
                text: text.into(),
                long,
                expanded,
                votes: vote_info(&r.votes),
                comments: r.comments_count as i32,
                own: my_id.is_some() && r.user.as_ref().map(|u| u.id) == my_id,
                draft: r.status.as_ref().is_some_and(|s| s.id == "draft"),
            }
        })
        .collect();
    s.set_reviews(ModelRc::new(VecModel::from(rows)));
    s.set_reviews_state(models::list_state(ListStatus {
        loading: e.reviews.is_loading(),
        error: v.reviews_error.as_deref(),
        has_more: e.reviews.has_next(),
        empty: e.reviews.items().is_empty() && !e.reviews.has_next(),
        empty_text: "Отзывов пока нет.",
    }));
    s.set_form_open(v.form_open);
    s.set_form_sending(v.sending);
    s.set_viewer_open(v.viewer.is_some());
}

/// Вид сущности по полю `model` карточки.
fn entity_kind(model: &str) -> Option<EntityKind> {
    EntityKind::ALL.into_iter().find(|k| k.model() == model)
}

/// Адрес страницы сущности: `slug_url`, а без него число.
fn entity_slug(slug_url: &str, id: u64) -> String {
    if slug_url.is_empty() {
        id.to_string()
    } else {
        slug_url.to_string()
    }
}

#[cfg(test)]
mod tests {
    use libsocial::media::ReviewFilter;

    use super::*;

    #[test]
    fn entity_helpers() {
        assert_eq!(entity_kind("people"), Some(EntityKind::People));
        assert_eq!(entity_kind("team"), Some(EntityKind::Team));
        assert_eq!(entity_kind("что-то"), None);
        assert_eq!(entity_slug("", 7), "7");
        assert_eq!(entity_slug("7--x", 7), "7--x");
    }

    #[test]
    fn review_filter_starts_with_title() {
        let e = Extras::new(Site::MangaLib, "7--t", 7);
        let ReviewFilter { title, .. } = e.reviews.filter().clone();
        assert_eq!(title, Some((Site::MangaLib, 7)));
    }
}
