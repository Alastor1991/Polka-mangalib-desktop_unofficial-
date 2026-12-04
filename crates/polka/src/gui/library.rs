//! Библиотека. С входом это закладки аккаунта по папкам сайта («Читаю», «В планах»,
//! «Любимые» и свои), отдельно для манги и аниме. Раздел «На устройстве» показывает
//! тайтлы, добавленные без входа или со скачанным, и работает без сети.

use libsocial::{Bookmark, Page, Site};
use polka_core::shelf::{self, ShelfItem};
use slint::{ComponentHandle, Image, ModelRc, VecModel};

use super::images::ImageReq;
use super::models::{self, CardList, ListStatus};
use super::{App, AppWindow, LibraryState, SectionChip, SectionGroup, TitleCardData, human_error, spawn};

/// Номер раздела «На устройстве» в разметке. Папки идут с единицы.
const DEVICE: i32 = 0;

#[derive(Default)]
pub struct Library {
    /// Раздел: `None` – «На устройстве», иначе папка закладок.
    folder: Option<u64>,
    /// Раздел выбран пользователем, а не подставлен по умолчанию.
    chosen: bool,
    items: Vec<ShelfItem>,
    cards: CardList,
    /// Следующая страница закладок по каждому сайту папки, если она есть.
    next: Vec<(Site, u32)>,
    loading: bool,
    error: Option<String>,
    /// Номер загрузки. Ответы прежних загрузок отбрасываются, иначе после
    /// повторного открытия папки карточки задвоились бы.
    generation: u64,
    /// Папка у каждого номера раздела в разметке.
    sections: Vec<Option<u64>>,
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<LibraryState>();
    s.on_section_chosen(|i| {
        super::app_do(move |app| {
            let Some(&folder) = app.library.sections.get(i as usize) else {
                return;
            };
            app.library.folder = folder;
            app.library.chosen = true;
            reload(app);
        })
    });
    s.on_open(|i| {
        super::app_do(move |app| {
            let Some(item) = app.library.items.get(i as usize) else {
                return;
            };
            let (site, slug) = (item.site, item.slug.clone());
            app.open_title(site, slug);
        })
    });
    s.on_more(|| super::app_do(more));
    s.on_retry(|| super::app_do(reload));
}

/// Перечитывает выбранный раздел с начала.
pub fn reload(app: &mut App) {
    let user_id = app.core.user_id;
    let lib = &mut app.library;
    // С входом по умолчанию открываются закладки, без него – устройство.
    if !lib.chosen {
        lib.folder = app.core.folders.first().map(|f| f.id).filter(|_| user_id.is_some());
    }
    if lib
        .folder
        .is_some_and(|id| user_id.is_none() || !app.core.folders.iter().any(|f| f.id == id))
    {
        lib.folder = None;
    }
    lib.items.clear();
    lib.cards.clear();
    lib.next.clear();
    lib.error = None;
    lib.generation += 1;
    match (lib.folder, user_id) {
        (Some(folder), Some(user_id)) => {
            let sites = shelf::folder_sites(&app.core, folder);
            load(app, user_id, folder, sites.into_iter().map(|s| (s, 1)).collect());
        }
        _ => {
            lib.loading = false;
            match shelf::device(&app.core) {
                Ok(items) => add_items(app, items),
                Err(e) => app.library.error = Some(format!("{e:#}")),
            }
        }
    }
    push(app);
}

fn more(app: &mut App) {
    let (Some(folder), Some(user_id)) = (app.library.folder, app.core.user_id) else {
        return;
    };
    if app.library.loading || app.library.next.is_empty() {
        return;
    }
    let pages = std::mem::take(&mut app.library.next);
    load(app, user_id, folder, pages);
    push(app);
}

fn load(app: &mut App, user_id: u64, folder: u64, pages: Vec<(Site, u32)>) {
    app.library.loading = true;
    let generation = app.library.generation;
    let core = app.core.clone();
    spawn(
        async move {
            shelf::folder_pages(&core, user_id, folder, pages)
                .await
                .into_iter()
                .map(|p| (p.site, p.page, p.result.map_err(|e| human_error(&e))))
                .collect::<Vec<_>>()
        },
        move |app, results| loaded(app, generation, results),
    );
}

type SitePage = (Site, u32, Result<Page<Bookmark>, String>);

fn loaded(app: &mut App, generation: u64, results: Vec<SitePage>) {
    // Ответ прежней загрузки: папку успели сменить или перечитать.
    if generation != app.library.generation {
        return;
    }
    app.library.loading = false;
    let mut errors = Vec::new();
    let mut found_items = Vec::new();
    for (site, page, result) in results {
        match result {
            Ok(found) => {
                if found.has_next {
                    app.library.next.push((site, page + 1));
                }
                found_items.extend(found.items.iter().filter_map(|b| shelf::bookmark_item(site, b)));
            }
            Err(e) => errors.push(format!("{}: {e}", site.name())),
        }
    }
    app.library.error = (!errors.is_empty()).then(|| errors.join("; "));
    add_items(app, found_items);
    push(app);
}

fn add_items(app: &mut App, items: Vec<ShelfItem>) {
    for item in items {
        let mut meta = item.site.name().to_string();
        if let Some(note) = &item.note {
            meta = format!("{meta} · {note}");
        }
        let card = TitleCardData {
            name: item.name.as_str().into(),
            meta: meta.into(),
            badge: "".into(),
            cover: Image::default(),
            has_cover: false,
        };
        app.library.cards.push(&mut app.images, card, cover_req(&item));
        app.library.items.push(item);
    }
}

/// Обложка карточки: с диска, если тайтл скачивался, иначе из сети.
fn cover_req(item: &ShelfItem) -> Option<ImageReq> {
    match (&item.local_cover, &item.cover_url) {
        (Some(path), _) => Some(ImageReq::File(path.clone())),
        (None, Some(url)) => Some(ImageReq::Url {
            site: item.site,
            url: url.clone(),
        }),
        (None, None) => None,
    }
}

pub fn image_ready(app: &mut App, key: &str, image: &Image) {
    app.library.cards.image_ready(key, image);
}

/// Переключатель разделов: устройство и папки сайта. Манга, аниме и ранобэ идут
/// отдельными строками, потому что названия папок у них повторяются.
fn push(app: &mut App) {
    let mut sections = vec![None];
    let mut groups = vec![SectionGroup {
        label: "".into(),
        chips: ModelRc::new(VecModel::from(vec![SectionChip {
            label: "На устройстве".into(),
            id: DEVICE,
        }])),
    }];
    if app.core.user_id.is_some() {
        for (label, anime) in [("Манга", false), ("Аниме", true)] {
            let mut chips = Vec::new();
            for f in app.core.folders.iter().filter(|f| f.is_for(Site::AnimeLib) == anime) {
                chips.push(SectionChip {
                    label: f.name.as_str().into(),
                    id: sections.len() as i32,
                });
                sections.push(Some(f.id));
            }
            if !chips.is_empty() {
                groups.push(SectionGroup {
                    label: label.into(),
                    chips: ModelRc::new(VecModel::from(chips)),
                });
            }
        }
    }
    let lib = &mut app.library;
    let selected = sections.iter().position(|f| *f == lib.folder).unwrap_or(0) as i32;
    lib.sections = sections;
    let s = app.ui.global::<LibraryState>();
    s.set_groups(ModelRc::new(VecModel::from(groups)));
    s.set_section(selected);
    s.set_items(lib.cards.rc());
    let empty_text = if lib.folder.is_some() {
        "В этой папке пусто."
    } else {
        "Здесь появятся тайтлы, которые вы добавите в библиотеку или начнёте скачивать."
    };
    s.set_state(models::list_state(ListStatus {
        loading: lib.loading,
        error: lib.error.as_deref(),
        has_more: !lib.next.is_empty(),
        empty: lib.items.is_empty(),
        empty_text,
    }));
}
