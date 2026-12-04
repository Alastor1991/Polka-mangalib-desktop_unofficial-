//! Каталог: сайт, поиск, сортировка, все фильтры сайта и сетка тайтлов поверх
//! `polka_core::catalog::Catalog`.

use std::rc::Rc;
use std::sync::Arc;

use libsocial::Page;
use libsocial::Site;
use libsocial::catalog::{Bounds, CatalogFilter};
use libsocial::catalog_constants::CatalogConstants;
use libsocial::listing::SortOrder;
use libsocial::models::TitleShort;
use polka_core::catalog::{Catalog as CatalogCore, Ticket};
use slint::{ComponentHandle, Image, ModelRc, VecModel};

use super::models::{self, CardList, ListStatus};
use super::{App, AppWindow, CatalogState, FilterRow, RangeField, app_do, human_error, spawn};

/// Сайты в переключателе каталога.
pub(super) const SITES: [Site; 5] = [
    Site::MangaLib,
    Site::RanobeLib,
    Site::AnimeLib,
    Site::SlashLib,
    Site::HentaiLib,
];

// Группы пунктов панели фильтров.
const G_TYPES: i32 = 0;
const G_STATUS: i32 = 1;
const G_SCANLATE: i32 = 2;
const G_AGE: i32 = 3;
const G_FORMAT: i32 = 4;
const G_FLAGS: i32 = 5;
const G_GENRES: i32 = 10;
const G_TAGS: i32 = 11;

// Флажки в группе `G_FLAGS`.
const FLAG_CONTENT: i32 = 0;
const FLAG_LICENSED: i32 = 1;
const FLAG_NO_TRANSLATION: i32 = 2;
const FLAG_VOICE: i32 = 3;

pub struct Catalog {
    state: CatalogCore,
    cards: CardList,
    error: Option<String>,
    /// Фильтр, который правится в панели, пока его не применили.
    draft: CatalogFilter,
    constants: Option<Arc<CatalogConstants>>,
}

impl Catalog {
    pub fn new() -> Catalog {
        let filter = CatalogFilter {
            only_with_content: true,
            ..Default::default()
        };
        Catalog {
            state: CatalogCore::new(Site::MangaLib, filter.clone()),
            cards: CardList::default(),
            error: None,
            draft: filter,
            constants: None,
        }
    }
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<CatalogState>();
    s.set_sites(models::strings(SITES.iter().map(|s| s.name())));
    s.on_site_chosen(|i| {
        app_do(move |app| {
            let Some(&site) = SITES.get(i as usize) else { return };
            app.catalog.state.set_site(site);
            set_filter(app, |_| {});
        })
    });
    s.on_search(|| app_do(|app| set_filter(app, |_| {})));
    s.on_sort_chosen(|i| {
        app_do(move |app| {
            let Some(&sort) = app.catalog.state.sorts().get(i as usize) else {
                return;
            };
            set_filter(app, |f| f.sort = sort);
        })
    });
    s.on_toggle_order(|| {
        app_do(|app| {
            set_filter(app, |f| {
                f.order = match f.order {
                    SortOrder::Asc => SortOrder::Desc,
                    SortOrder::Desc => SortOrder::Asc,
                }
            })
        })
    });
    s.on_open(|i| {
        app_do(move |app| {
            let site = app.catalog.state.site();
            if let Some(t) = app.catalog.state.items().get(i as usize) {
                let slug = t.slug_url.clone();
                app.open_title(site, slug);
            }
        })
    });
    s.on_more(|| app_do(|app| load(app, true)));
    s.on_retry(|| app_do(|app| load(app, true)));
    s.on_open_filters(|| app_do(open_filters));
    s.on_filter_clicked(|group, index, exclude| app_do(move |app| filter_clicked(app, group, index, exclude)));
    s.on_range_edited(|i, from, to| app_do(move |app| range_edited(app, i, &from, &to)));
    s.on_set_any(|which, any| {
        app_do(move |app| {
            if which == 0 {
                app.catalog.draft.genres_any = any;
            } else {
                app.catalog.draft.tags_any = any;
            }
        })
    });
    s.on_tag_search(|| app_do(show_filters));
    s.on_apply_filters(|| {
        app_do(|app| {
            let draft = app.catalog.draft.clone();
            app.ui.global::<CatalogState>().set_filters_open(false);
            set_filter(app, move |f| {
                let (text, sort, order) = (f.text.clone(), f.sort, f.order);
                *f = draft;
                f.text = text;
                f.sort = sort;
                f.order = order;
            });
        })
    });
    s.on_reset_filters(|| {
        app_do(|app| {
            let current = app.catalog.state.filter();
            app.catalog.draft = CatalogFilter {
                text: current.text.clone(),
                sort: current.sort,
                order: current.order,
                only_with_content: true,
                ..Default::default()
            };
            show_filters(app);
        })
    });
}

/// Раздел открыт: показать, что уже есть.
pub fn show(app: &mut App) {
    push_header(app);
    if app.catalog.state.items().is_empty() && !app.catalog.state.is_loading() && app.catalog.state.has_next() {
        load(app, true);
    } else {
        push_state(app);
    }
}

/// Загружает первую страницу заново или следующую.
pub fn load(app: &mut App, next_page: bool) {
    let catalog = &mut app.catalog;
    if !next_page {
        catalog.state.reload();
        catalog.cards.clear();
    }
    let Some(request) = catalog.state.next_request() else {
        push_state(app);
        return;
    };
    catalog.error = None;
    let ticket = request.ticket();
    let client = app.core.client.clone();
    spawn(
        async move { request.run(&client).await.map_err(|e| human_error(&e)) },
        move |app, result| loaded(app, ticket, result),
    );
    push_state(app);
}

fn loaded(app: &mut App, ticket: Ticket, result: Result<Page<TitleShort>, String>) {
    let site = app.catalog.state.site();
    match app.catalog.state.apply(ticket, result) {
        Ok(added) => {
            if !added.is_empty() {
                // Каталог ответил: зеркало API рабочее, начнём с него в следующий раз.
                polka_core::session::remember_mirror(&app.core.config, &app.core.client);
            }
            let added: Vec<TitleShort> = added.to_vec();
            for t in &added {
                app.catalog
                    .cards
                    .push(&mut app.images, models::title_card(t), models::cover_req(site, t));
            }
        }
        Err(e) => app.catalog.error = Some(e),
    }
    push_state(app);
}

/// Меняет фильтр и грузит заново. Строка поиска берётся из поля, даже если её
/// не отправили: список всегда соответствует тому, что видно.
fn set_filter(app: &mut App, change: impl FnOnce(&mut CatalogFilter)) {
    let mut filter = app.catalog.state.filter().clone();
    filter.text = app.ui.global::<CatalogState>().get_query().trim().to_string();
    change(&mut filter);
    app.catalog.state.set_filter(filter);
    app.catalog.cards.clear();
    push_header(app);
    load(app, false);
}

fn push_header(app: &App) {
    let s = app.ui.global::<CatalogState>();
    let catalog = &app.catalog.state;
    let site = catalog.site();
    s.set_site(SITES.iter().position(|x| *x == site).unwrap_or(0) as i32);
    let sorts = catalog.sorts();
    s.set_sorts(models::strings(sorts.iter().map(|s| s.label())));
    s.set_sort(sorts.iter().position(|x| *x == catalog.filter().sort).unwrap_or(0) as i32);
    s.set_descending(catalog.filter().order == SortOrder::Desc);
    s.set_active_filters(active_filters(catalog.filter()) as i32);
}

fn push_state(app: &App) {
    let s = app.ui.global::<CatalogState>();
    let catalog = &app.catalog;
    s.set_items(catalog.cards.rc());
    s.set_state(models::list_state(ListStatus {
        loading: catalog.state.is_loading(),
        error: catalog.error.as_deref(),
        has_more: catalog.state.has_next(),
        empty: catalog.state.items().is_empty(),
        empty_text: "Ничего не нашлось. Попробуйте другое название или ослабьте фильтры.",
    }));
}

pub fn image_ready(app: &mut App, key: &str, image: &Image) {
    app.catalog.cards.image_ready(key, image);
}

/// Сколько фильтров включено помимо поиска и сортировки: число на кнопке.
fn active_filters(f: &CatalogFilter) -> usize {
    let lists = [
        &f.genres,
        &f.genres_exclude,
        &f.tags,
        &f.tags_exclude,
        &f.types,
        &f.statuses,
        &f.scanlate_statuses,
        &f.age_ratings,
        &f.formats,
        &f.formats_exclude,
    ];
    let ranges = [
        bounds_set(&f.years),
        bounds_set(&f.chapters),
        bounds_set(&f.episodes),
        f.rating.min.is_some() || f.rating.max.is_some(),
        bounds_set(&f.votes),
    ];
    lists.iter().map(|l| l.len()).sum::<usize>()
        + ranges.iter().filter(|r| **r).count()
        + [
            f.licensed.is_some(),
            f.long_no_translation,
            f.has_voice,
            !f.only_with_content,
        ]
        .iter()
        .filter(|x| **x)
        .count()
}

fn bounds_set(b: &Bounds<u32>) -> bool {
    b.min.is_some() || b.max.is_some()
}

// ---------------------------------------------------------------- фильтры

fn open_filters(app: &mut App) {
    let s = app.ui.global::<CatalogState>();
    if s.get_filters_open() {
        s.set_filters_open(false);
        return;
    }
    app.catalog.draft = app.catalog.state.filter().clone();
    s.set_filters_open(true);
    s.set_tag_query("".into());
    if app.catalog.constants.is_some() {
        show_filters(app);
        return;
    }
    s.set_filters_error("Загружаю справочник фильтров…".into());
    let (constants, client) = (app.core.constants.clone(), app.core.client.clone());
    spawn(
        async move { constants.get(&client).await.map_err(|e| human_error(&e)) },
        |app, result| match result {
            Ok(constants) => {
                app.catalog.constants = Some(constants);
                show_filters(app);
            }
            Err(e) => {
                app.ui
                    .global::<CatalogState>()
                    .set_filters_error(format!("Справочник фильтров не загрузился: {e}").into());
            }
        },
    );
}

fn tri(include: &[u64], exclude: &[u64], id: u64) -> i32 {
    if include.contains(&id) {
        1
    } else if exclude.contains(&id) {
        2
    } else {
        0
    }
}

fn header(label: &str) -> FilterRow {
    FilterRow {
        kind: 0,
        label: label.into(),
        state: 0,
        group: -1,
        index: -1,
    }
}

fn item(kind: i32, label: &str, state: i32, group: i32, index: u64) -> FilterRow {
    FilterRow {
        kind,
        label: label.into(),
        state,
        group,
        index: index as i32,
    }
}

/// Перерисовывает панель фильтров по черновику.
fn show_filters(app: &mut App) {
    let s = app.ui.global::<CatalogState>();
    let Some(c) = app.catalog.constants.clone() else { return };
    s.set_filters_error("".into());
    let site = app.catalog.state.site();
    let id = site.id();
    let f = &app.catalog.draft;
    let anime = site.is_anime();

    let mut main = Vec::new();
    main.push(header("Тип"));
    for t in c.types_for(id) {
        main.push(item(2, &t.label, f.types.contains(&t.id) as i32, G_TYPES, t.id));
    }
    main.push(header("Статус тайтла"));
    for t in c.statuses_for(id) {
        main.push(item(2, &t.label, f.statuses.contains(&t.id) as i32, G_STATUS, t.id));
    }
    if !anime {
        main.push(header("Статус перевода"));
        for t in c.scanlate_statuses_for(id) {
            main.push(item(
                2,
                &t.label,
                f.scanlate_statuses.contains(&t.id) as i32,
                G_SCANLATE,
                t.id,
            ));
        }
    }
    main.push(header("Возрастной рейтинг"));
    for t in c.age_ratings_for(id) {
        main.push(item(2, &t.label, f.age_ratings.contains(&t.id) as i32, G_AGE, t.id));
    }
    // Для RanobeLib фильтр по формату через API не работает.
    if !anime && !site.is_ranobe() {
        main.push(header("Формат выпуска"));
        for t in c.formats_for(id).into_iter().filter(|t| t.is_filterable()) {
            main.push(item(
                1,
                &t.name,
                tri(&f.formats, &f.formats_exclude, t.id),
                G_FORMAT,
                t.id,
            ));
        }
    }
    main.push(header("Ещё"));
    main.push(item(
        2,
        "Только с главами или сериями",
        f.only_with_content as i32,
        G_FLAGS,
        FLAG_CONTENT as u64,
    ));
    main.push(item(
        2,
        "Только лицензированные",
        (f.licensed == Some(true)) as i32,
        G_FLAGS,
        FLAG_LICENSED as u64,
    ));
    if !anime {
        main.push(item(
            2,
            "Нет перевода больше двух месяцев",
            f.long_no_translation as i32,
            G_FLAGS,
            FLAG_NO_TRANSLATION as u64,
        ));
        main.push(item(2, "Есть озвучка", f.has_voice as i32, G_FLAGS, FLAG_VOICE as u64));
    }

    let genres: Vec<FilterRow> = c
        .genres_for(id)
        .into_iter()
        .map(|t| item(1, &t.name, tri(&f.genres, &f.genres_exclude, t.id), G_GENRES, t.id))
        .collect();
    let query = s.get_tag_query().to_lowercase();
    let tags: Vec<FilterRow> = c
        .tags_for(id)
        .into_iter()
        .filter(|t| {
            query.is_empty()
                || t.name.to_lowercase().contains(&query)
                || t.alt_names.iter().any(|a| a.to_lowercase().contains(&query))
        })
        .map(|t| item(1, &t.name, tri(&f.tags, &f.tags_exclude, t.id), G_TAGS, t.id))
        .collect();

    let range = |label: &str, from: Option<String>, to: Option<String>| RangeField {
        label: label.into(),
        from: from.unwrap_or_default().into(),
        to: to.unwrap_or_default().into(),
    };
    let s32 = |v: Option<u32>| v.map(|v| v.to_string());
    let ranges = vec![
        range("Год выпуска", s32(f.years.min), s32(f.years.max)),
        if anime {
            range("Серий", s32(f.episodes.min), s32(f.episodes.max))
        } else {
            range("Глав", s32(f.chapters.min), s32(f.chapters.max))
        },
        range(
            "Оценка",
            f.rating.min.map(|v| v.to_string()),
            f.rating.max.map(|v| v.to_string()),
        ),
        range("Голосов", s32(f.votes.min), s32(f.votes.max)),
    ];

    s.set_main_filters(ModelRc::new(VecModel::from(main)));
    s.set_genres(ModelRc::new(VecModel::from(genres)));
    s.set_tags(ModelRc::new(VecModel::from(tags)));
    s.set_ranges(ModelRc::new(Rc::new(VecModel::from(ranges))));
    s.set_genres_any(f.genres_any);
    s.set_tags_any(f.tags_any);
}

/// Пункт с тремя состояниями: щелчок включает или снимает, «исключить» –
/// исключает или снимает.
fn toggle_tri(include: &mut Vec<u64>, exclude: &mut Vec<u64>, id: u64, to_exclude: bool) {
    let (target, other) = if to_exclude {
        (exclude, include)
    } else {
        (include, exclude)
    };
    other.retain(|x| *x != id);
    if let Some(pos) = target.iter().position(|x| *x == id) {
        target.remove(pos);
    } else {
        target.push(id);
    }
}

fn toggle(list: &mut Vec<u64>, id: u64) {
    if let Some(pos) = list.iter().position(|x| *x == id) {
        list.remove(pos);
    } else {
        list.push(id);
    }
}

fn filter_clicked(app: &mut App, group: i32, index: i32, exclude: bool) {
    let Ok(id) = u64::try_from(index) else { return };
    let f = &mut app.catalog.draft;
    match group {
        G_TYPES => toggle(&mut f.types, id),
        G_STATUS => toggle(&mut f.statuses, id),
        G_SCANLATE => toggle(&mut f.scanlate_statuses, id),
        G_AGE => toggle(&mut f.age_ratings, id),
        G_FORMAT => toggle_tri(&mut f.formats, &mut f.formats_exclude, id, exclude),
        G_GENRES => toggle_tri(&mut f.genres, &mut f.genres_exclude, id, exclude),
        G_TAGS => toggle_tri(&mut f.tags, &mut f.tags_exclude, id, exclude),
        G_FLAGS => match index {
            FLAG_CONTENT => f.only_with_content = !f.only_with_content,
            FLAG_LICENSED => f.licensed = if f.licensed == Some(true) { None } else { Some(true) },
            FLAG_NO_TRANSLATION => f.long_no_translation = !f.long_no_translation,
            FLAG_VOICE => f.has_voice = !f.has_voice,
            _ => {}
        },
        _ => {}
    }
    show_filters(app);
}

fn parse_u32(s: &str) -> Option<u32> {
    s.trim().parse().ok()
}

fn parse_rating(s: &str) -> Option<f32> {
    s.trim()
        .replace(',', ".")
        .parse::<f32>()
        .ok()
        .map(|v| v.clamp(0.0, 10.0))
}

fn range_edited(app: &mut App, index: i32, from: &str, to: &str) {
    let anime = app.catalog.state.site().is_anime();
    let f = &mut app.catalog.draft;
    let bounds = |from: &str, to: &str| Bounds {
        min: parse_u32(from),
        max: parse_u32(to),
    };
    match index {
        0 => f.years = bounds(from, to),
        1 if anime => f.episodes = bounds(from, to),
        1 => f.chapters = bounds(from, to),
        2 => {
            f.rating = Bounds {
                min: parse_rating(from),
                max: parse_rating(to),
            }
        }
        3 => f.votes = bounds(from, to),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tri_state_moves_between_lists() {
        let (mut inc, mut exc) = (vec![], vec![]);
        toggle_tri(&mut inc, &mut exc, 5, false);
        assert_eq!((inc.clone(), exc.clone()), (vec![5], vec![]));
        toggle_tri(&mut inc, &mut exc, 5, true);
        assert_eq!((inc.clone(), exc.clone()), (vec![], vec![5]));
        toggle_tri(&mut inc, &mut exc, 5, true);
        assert_eq!((inc, exc), (vec![], vec![]));
    }

    #[test]
    fn counts_active_filters() {
        let mut f = CatalogFilter {
            only_with_content: true,
            ..Default::default()
        };
        assert_eq!(active_filters(&f), 0);
        f.genres = vec![1, 2];
        f.years.min = Some(2000);
        f.only_with_content = false;
        assert_eq!(active_filters(&f), 4);
    }

    #[test]
    fn rating_accepts_comma() {
        assert_eq!(parse_rating("7,5"), Some(7.5));
        assert_eq!(parse_rating("15"), Some(10.0));
        assert_eq!(parse_rating(""), None);
    }
}
