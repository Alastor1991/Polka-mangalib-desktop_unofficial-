//! Страница тайтла: рисует то, что посчитало ядро (`polka_core::title`), и передаёт
//! ему действия пользователя.

use std::path::PathBuf;

use libsocial::Site;
use libsocial::bookmarks::format_timecode;
use libsocial::models::{Episode, EpisodeDetails, PlayerKind};
use polka_core::db::{DownloadRow, DownloadState};
use polka_core::downloads::DownloadEvent;
use polka_core::library::{self, Job, episode_key};
use polka_core::title::{self, Read, Resume, TitleData, TitlePage};
use polka_core::titles::title_row;
use slint::{ComponentHandle, Image, ModelRc, VecModel};

use super::images::ImageReq;
use super::models::{self, clock, short_date};
use super::{App, AppWindow, ItemRow, TitleState, app_do, human_error, spawn_blocking};

pub struct TitleView {
    pub site: Site,
    pub slug: String,
    pub(super) linked_chapter: Option<super::links::ChapterLink>,
    pub page: Option<TitlePage>,
    error: Option<String>,
    busy: Option<String>,
    cover_key: Option<String>,
    /// Вкладки кроме глав. `None` без сети и до загрузки страницы.
    pub extras: Option<super::extras::ExtrasView>,
}

/// Что делать с серией, когда подгрузятся её плееры.
#[derive(Debug, Clone, Copy)]
enum EpisodeAction {
    Teams,
    Watch,
    Download,
    Kodik,
    /// Отметить на сайте просмотренной: для этого нужен id плеера.
    MarkViewed,
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<TitleState>();
    s.on_retry(|| {
        app_do(|app| {
            if let Some(view) = &mut app.title {
                view.error = None;
            }
            load(app);
        })
    });
    s.on_folder_chosen(|i| app_do(move |app| folder_chosen(app, i)));
    s.on_toggle_library(|| {
        on_page(|app, page| match page.toggle_local_library(&app.core) {
            Ok(_) => {}
            Err(e) => app.toast(format!("Не сохранилось: {e:#}")),
        })
    });
    s.on_open_site(|| {
        app_do(|app| {
            if let Some(view) = &app.title {
                let _ = open::that_detached(view.site.title_url(&view.slug));
            }
        })
    });
    s.on_resume(|| app_do(resume));
    s.on_read_first(|| {
        app_do(|app| {
            let target = page(app).and_then(|p| p.continue_target().and_then(|id| p.index_of_chapter(id)));
            if let Some(index) = target {
                read(app, index);
            }
        })
    });
    s.on_download_all(|| {
        app_do(|app| {
            let Some(page) = page(app) else { return };
            let chapters = page.chapters();
            let (jobs, locked) = page.chapter_jobs(&chapters);
            enqueue(app, jobs, locked);
        })
    });
    s.on_export(|| app_do(export));
    s.on_toggle_order(|| on_page(|_, page| page.newest_first = !page.newest_first));
    s.on_variant_chosen(|i| {
        on_page(move |_, page| {
            let i = i as usize;
            if page.site.is_anime() {
                page.team = page.teams.get(i).map(|t| t.id);
            } else {
                page.branch = page.branch_choices().get(i).map(|(id, _)| *id);
            }
        })
    });
    s.on_read(|i| {
        app_do(move |app| {
            if app.title.as_ref().is_some_and(|v| v.site.is_anime()) {
                episode_action(app, i as usize, EpisodeAction::Watch);
            } else {
                read(app, i as usize);
            }
        })
    });
    s.on_mark(|i, done| {
        app_do(move |app| {
            let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) else {
                return;
            };
            // Плееры серии ещё не загружены: без них сайт отметку не примет.
            if let Some(id) = page.mark_read(&app.core, i as usize, done) {
                load_episode(app, id, EpisodeAction::MarkViewed);
            }
            push(app);
        })
    });
    s.on_download(|i| {
        app_do(move |app| {
            if app.title.as_ref().is_some_and(|v| v.site.is_anime()) {
                episode_action(app, i as usize, EpisodeAction::Download);
                return;
            }
            let Some(page) = page(app) else { return };
            let Some(chapter) = page.chapter_at(i as usize) else {
                return;
            };
            let (jobs, locked) = page.chapter_jobs(&[chapter]);
            enqueue(app, jobs, locked);
        })
    });
    s.on_remove(|i| app_do(move |app| remove(app, i as usize)));
    s.on_kodik(|i| app_do(move |app| episode_action(app, i as usize, EpisodeAction::Kodik)));
    s.on_comments(|| {
        app_do(|app| {
            let Some(view) = &app.title else { return };
            let Some(page) = &view.page else { return };
            let id = page.title_id();
            let target = if view.site.is_anime() {
                libsocial::comments::Target::Anime(id)
            } else {
                libsocial::comments::Target::Manga(id)
            };
            let heading = format!("Комментарии · {}", page.data.details.short.display_name());
            super::comments::open(app, view.site, target, Some(id), heading);
        })
    });
}

fn page(app: &App) -> Option<&TitlePage> {
    app.title.as_ref()?.page.as_ref()
}

/// Действие над загруженной страницей с перерисовкой после него.
fn on_page(f: impl FnOnce(&mut App, &mut TitlePage) + 'static) {
    app_do(move |app| {
        let Some(mut page) = app.title.as_mut().and_then(|v| v.page.take()) else {
            return;
        };
        f(app, &mut page);
        if let Some(view) = app.title.as_mut() {
            view.page = Some(page);
        }
        push(app);
    });
}

pub fn open(app: &mut App, site: Site, slug: String) {
    let local_cover = local_cover(app, site, &slug);
    app.title = Some(TitleView {
        site,
        slug,
        page: None,
        error: None,
        busy: None,
        linked_chapter: None,
        cover_key: None,
        extras: None,
    });
    super::extras::reset(app);
    let s = app.ui.global::<TitleState>();
    s.set_loaded(false);
    s.set_error("".into());
    s.set_has_cover(false);
    s.set_cover(Image::default());
    s.set_banner(Image::default());
    if let Some(path) = local_cover {
        set_cover(app, ImageReq::File(path));
    }
    load(app);
}

fn load(app: &mut App) {
    let Some(view) = &app.title else { return };
    let (site, slug, core) = (view.site, view.slug.clone(), app.core.clone());
    push(app);
    app.spawn_for_page(
        {
            let slug = slug.clone();
            async move { title::load(&core, site, &slug).await.map_err(|e| human_error(&e)) }
        },
        move |app, result| loaded(app, site, slug, result),
    );
}

fn loaded(app: &mut App, site: Site, slug: String, result: Result<TitleData, String>) {
    let data = match result {
        Ok(data) => data,
        Err(e) => {
            if let Some(view) = &mut app.title {
                view.error = Some(e);
            }
            push(app);
            return;
        }
    };
    let page = TitlePage::new(&app.core, site, slug, data);
    let cover = page.data.details.short.cover.best().map(|u| ImageReq::Url {
        site,
        url: u.to_string(),
    });
    let online = !page.data.offline;
    // Для аниме команды берём из первой серии: у какой есть свой плеер.
    let first = page.data.episodes.first().map(|e| e.id);
    if let Some(view) = &mut app.title {
        view.error = None;
        view.page = Some(page);
    }
    super::extras::attach(app);
    let has_local =
        app.title.as_ref().is_some_and(|v| v.cover_key.is_some()) && app.ui.global::<TitleState>().get_has_cover();
    if let Some(req) = cover.filter(|_| !has_local) {
        set_cover(app, req);
    }
    if online {
        load_bookmark(app);
        if site.is_anime()
            && let Some(id) = first
        {
            load_episode(app, id, EpisodeAction::Teams);
        }
    }
    push(app);
    if let Some(view) = &mut app.title
        && let Some(chapter) = view.linked_chapter.take()
        && let Some(page) = &mut view.page
    {
        if let Some(branch) = chapter.branch {
            page.branch = Some(branch);
        }
        let index = page.chapters().iter().position(|c| {
            c.volume == chapter.volume
                && c.number == chapter.number
                && chapter
                    .branch
                    .is_none_or(|id| c.branches.iter().any(|b| b.branch_id == Some(id)))
        });
        push(app);
        if let Some(index) = index {
            read(app, index);
        } else {
            app.toast("В этой ветке больше нет указанной главы");
        }
    } else if let Some(n) = app.take_dev_read() {
        read(app, n);
    }
}

fn set_cover(app: &mut App, req: ImageReq) {
    let key = req.key();
    let ready = app.images.request(&req);
    if let Some(view) = &mut app.title {
        view.cover_key = Some(key);
    }
    if let Some(picture) = ready {
        show_cover(app, &picture.image());
    }
}

pub fn image_ready(app: &mut App, key: &str, image: &Image) {
    if app.title.as_ref().and_then(|v| v.cover_key.as_deref()) == Some(key) {
        show_cover(app, image);
    }
}

fn show_cover(app: &App, image: &Image) {
    let state = app.ui.global::<TitleState>();
    state.set_cover(image.clone());
    state.set_has_cover(true);
    // Для фона достаточно маленькой копии. Одна и та же картинка работает и без видеокарты.
    if app.ui.global::<super::Theme>().get_look() == super::Look::Site
        && let Some(pixels) = image.to_rgba8()
        && let Some(source) =
            image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(pixels.width(), pixels.height(), pixels.as_bytes())
    {
        let height = (source.width() * 360 / 1170).clamp(1, source.height());
        let crop = image::imageops::crop_imm(&source, 0, (source.height() - height) / 2, source.width(), height);
        let small = image::imageops::thumbnail(&*crop, 96, 30);
        let blurred = image::imageops::blur(&small, 2.0);
        let buffer = slint::SharedPixelBuffer::clone_from_slice(blurred.as_raw(), blurred.width(), blurred.height());
        state.set_banner(Image::from_rgba8(buffer));
    }
}

/// Перечитывает из базы загрузки, прогресс и библиотеку.
pub fn refresh_local(app: &mut App) {
    if let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) {
        page.refresh_local(&app.core);
        push(app);
    }
}

pub fn on_download_event(app: &mut App, e: &DownloadEvent) {
    if let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) {
        page.on_download_event(e);
        push(app);
    }
}

/// Пришли данные аккаунта: если страницу открыли раньше, догружаем закладку.
pub fn on_account(app: &mut App) {
    let need = page(app).is_some_and(|p| !p.data.offline && !p.bookmark_known);
    if need {
        load_bookmark(app);
    }
    push(app);
    super::extras::on_account(app);
}

fn load_bookmark(app: &mut App) {
    if app.core.user_id.is_none() {
        return;
    }
    let Some(view) = &app.title else { return };
    let (site, slug, client) = (view.site, view.slug.clone(), app.core.client.clone());
    app.spawn_for_page(
        async move { client.bookmark(site, &slug).await.map_err(|e| human_error(&e)) },
        move |app, result| match result {
            Ok(bookmark) => {
                if let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) {
                    page.bookmark_loaded(&app.core, bookmark);
                }
                push(app);
            }
            Err(e) => app.toast(format!("Закладка не загрузилась: {e}")),
        },
    );
}

fn folder_chosen(app: &mut App, index: i32) {
    let Some(view) = &app.title else { return };
    if view.busy.is_some() {
        return;
    }
    let Some(page) = &view.page else { return };
    let folders = app.core.folders_for(view.site);
    // Если закладка не в известной папке, первым пунктом стоит «+ В закладки»
    // (его выбор ничего не меняет), и номера папок сдвинуты на один. Последний
    // пункт – «Убрать из закладок», если закладка есть.
    let placeholder = !page
        .bookmark
        .as_ref()
        .is_some_and(|b| folders.iter().any(|f| f.id == b.status));
    let index = if placeholder { index - 1 } else { index };
    if index < 0 {
        return;
    }
    let folder = match folders.get(index as usize) {
        Some(f) => Some(f.id),
        None if page.bookmark.is_some() && index as usize == folders.len() => None,
        None => return,
    };
    if page.bookmark.as_ref().map(|b| b.status) == folder {
        return;
    }
    let (site, slug, core) = (view.site, view.slug.clone(), app.core.clone());
    let current = page.bookmark.as_ref().map(|b| b.id);
    set_busy(app, Some("Сохраняю закладку…"));
    app.spawn_for_page(
        async move {
            title::set_folder(&core, site, &slug, folder, current)
                .await
                .map_err(|e| human_error(&e))
        },
        move |app, result| {
            set_busy(app, None);
            match result {
                Ok(bookmark) => {
                    if let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) {
                        page.bookmark_saved(&app.core, bookmark);
                    }
                }
                Err(e) => app.toast(format!("Закладка не сохранилась: {e}")),
            }
            push(app);
        },
    );
}

fn set_busy(app: &mut App, text: Option<&str>) {
    if let Some(view) = &mut app.title {
        view.busy = text.map(str::to_string);
    }
    push(app);
}

/// Экспорт и плеер могут закончить работу уже после перехода к другому тайтлу.
fn clear_busy(app: &mut App, serial: u64) {
    if app.navigation.serial == serial {
        set_busy(app, None);
    }
}

fn resume(app: &mut App) {
    let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) else {
        return;
    };
    let Some(resume) = page.resume() else { return };
    let Some(index) = page.prepare_resume(&app.core, &resume) else {
        return;
    };
    match resume {
        Resume::Chapter { .. } => read(app, index),
        Resume::Episode { .. } => episode_action(app, index, EpisodeAction::Watch),
    }
}

fn read(app: &mut App, index: usize) {
    let Some(start) = page(app).and_then(|p| p.reader_start(&app.core, index)) else {
        return;
    };
    super::reader::open(app, start);
}

/// Ставит задания в очередь одной транзакцией в фоне: на сотнях глав запись в
/// базу иначе подвесила бы окно.
fn enqueue(app: &mut App, jobs: Vec<(String, Job)>, locked: usize) {
    let Some(view) = &app.title else { return };
    let Some(page) = &view.page else { return };
    let title = title_row(view.site, &page.data.details);
    let downloader = app.core.downloader.clone();
    spawn_blocking(
        move || downloader.enqueue_many(&title, jobs).map_err(|e| format!("{e:#}")),
        move |app, result| {
            refresh_local(app);
            match result {
                Ok(added) if added + locked > 1 || locked > 0 => {
                    let mut text = format!("В очередь добавлено: {added}");
                    if locked > 0 {
                        text.push_str(&format!(", закрытых глав пропущено: {locked}"));
                    }
                    app.toast(text);
                }
                Ok(_) => {}
                Err(e) => app.toast(format!("Не поставилось в очередь: {e}")),
            }
        },
    );
}

fn remove(app: &mut App, index: usize) {
    let Some(view) = &mut app.title else { return };
    let Some(page) = &mut view.page else { return };
    let key = if view.site.is_anime() {
        page.episode_at(index).map(|e| episode_key(e.id))
    } else {
        page.chapter_at(index).map(|c| page.chapter_key_of(c))
    };
    let Some(key) = key else { return };
    if let Err(e) = app.core.downloader.remove(view.site, &view.slug, &key) {
        app.toast(format!("Не удалилось: {e:#}"));
        return;
    }
    page.downloads.remove(&key);
    push(app);
}

/// CBZ по томам для манги, EPUB для ранобэ. Собирается только скачанное.
fn export(app: &mut App) {
    let Some(view) = &app.title else { return };
    if view.busy.is_some() {
        return;
    }
    let Some(page) = &view.page else { return };
    let name = page.data.details.short.display_name().to_string();
    let out_dir = app.core.library.root().join("export");
    let serial = app.navigation.serial;
    if view.site.is_ranobe() {
        if page.epub_chapters() == 0 {
            app.toast("Сначала скачайте главы: EPUB собирается из скачанного.");
            return;
        }
        let (db, lib, slug, branch) = (
            app.core.db.clone(),
            app.core.library.clone(),
            view.slug.clone(),
            page.branch,
        );
        let file = out_dir.join(format!("{}.epub", library::safe(&name)));
        set_busy(app, Some("Собираю EPUB…"));
        spawn_blocking(
            move || {
                polka_core::epub::export_downloaded_branch(&db, &lib, &slug, branch, &file)
                    .map(|report| (file, report.skipped_images))
                    .map_err(|e| format!("{e:#}"))
            },
            move |app, result| {
                let skipped = result.as_ref().map_or(0, |(_, n)| *n);
                exported(app, serial, result.map(|(file, _)| file));
                if skipped > 0 {
                    app.toast(format!("EPUB собран без {skipped} иллюстраций: их не удалось скачать."));
                }
            },
        );
        return;
    }
    let plan = page.export_plan();
    if plan.is_empty() {
        app.toast("Сначала скачайте главы: экспорт собирает CBZ из скачанного.");
        return;
    }
    let out_dir = out_dir.join(library::safe(&name));
    set_busy(app, Some("Собираю CBZ…"));
    spawn_blocking(
        move || {
            for (volume, chapters) in plan {
                // Расширение дописывается после обрезки длинного имени.
                let file = out_dir.join(format!("{}.cbz", library::safe(&format!("{name} – Том {volume}"))));
                library::export_cbz(&name, &chapters, &file).map_err(|e| format!("{e:#}"))?;
            }
            Ok::<PathBuf, String>(out_dir)
        },
        move |app, result| exported(app, serial, result),
    );
}

fn exported(app: &mut App, serial: u64, result: Result<PathBuf, String>) {
    clear_busy(app, serial);
    match result {
        Ok(path) => {
            let folder = if path.is_dir() {
                path.clone()
            } else {
                path.parent().map(PathBuf::from).unwrap_or_default()
            };
            let _ = open::that_detached(&folder);
            app.toast(format!("Сохранено в {}", path.display()));
        }
        Err(e) => app.toast(format!("Экспорт не удался: {e}")),
    }
}

// ---------------------------------------------------------------- серии

fn load_episode(app: &mut App, id: u64, action: EpisodeAction) {
    let client = app.core.client.clone();
    app.spawn_for_page(
        async move { client.episode(id).await.map_err(|e| human_error(&e)) },
        move |app, result| episode_loaded(app, id, action, result),
    );
}

fn episode_action(app: &mut App, index: usize, action: EpisodeAction) {
    let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) else {
        return;
    };
    let Some(episode) = page.episode_at(index).cloned() else {
        return;
    };
    // Скачанную серию смотрим с диска, сеть не нужна.
    if matches!(action, EpisodeAction::Watch)
        && let Some((path, player_id)) = page.downloaded_player(episode.id)
    {
        let player = page
            .episodes
            .get(&episode.id)
            .and_then(|d| d.players.iter().find(|p| p.id == player_id))
            .cloned();
        let start = page.resume_at(episode.id);
        page.mark_started(&app.core, episode.id);
        let mut track = page.track(&app.core, &episode, player.as_ref());
        track.player_id = track.player_id.or(Some(player_id));
        watch_player(
            app.navigation.serial,
            polka_core::player::play_file(path, start, episode.title()),
            track,
        );
        return;
    }
    match page.episodes.get(&episode.id).cloned() {
        Some(details) => run_episode_action(app, &episode, &details, action),
        None => {
            set_busy(app, Some("Загружаю серию…"));
            load_episode(app, episode.id, action);
        }
    }
}

fn episode_loaded(app: &mut App, id: u64, action: EpisodeAction, result: Result<EpisodeDetails, String>) {
    // Ответ мог прийти от серии другого тайтла, если страницу успели сменить.
    let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) else {
        return;
    };
    let Some(episode) = page.data.episodes.iter().find(|e| e.id == id).cloned() else {
        return;
    };
    let details = match result {
        Ok(d) => d,
        Err(e) => {
            set_busy(app, None);
            app.toast(format!("Серия не загрузилась: {e}"));
            return;
        }
    };
    page.add_episode(details.clone());
    if let Some(view) = &mut app.title {
        view.busy = None;
    }
    run_episode_action(app, &episode, &details, action);
    push(app);
}

fn run_episode_action(app: &mut App, episode: &Episode, details: &EpisodeDetails, action: EpisodeAction) {
    let Some(site) = app.title.as_ref().map(|v| v.site) else {
        return;
    };
    let Some(page) = app.title.as_mut().and_then(|v| v.page.as_mut()) else {
        return;
    };
    match action {
        EpisodeAction::Teams => {}
        EpisodeAction::MarkViewed => {
            if let Some(index) = page.episodes_shown().iter().position(|e| e.id == episode.id) {
                page.push_view_mark(&app.core, index);
            }
        }
        EpisodeAction::Kodik => {
            // Открываем в браузере только https: адрес пришёл с сервера.
            match page
                .kodik_player(details)
                .and_then(|p| p.embed_url())
                .filter(|u| u.starts_with("https://"))
            {
                Some(url) => {
                    let _ = open::that_detached(url);
                }
                None => app.toast("У этой серии нет плеера Kodik"),
            }
        }
        EpisodeAction::Watch => {
            let Some(player) = page.own_player(details).cloned() else {
                let has_kodik = details.players.iter().any(|p| p.kind() == PlayerKind::Kodik);
                app.toast(if has_kodik {
                    "Своего плеера AnimeLib у серии нет. Можно открыть Kodik в браузере."
                } else {
                    "Видео AnimeLib доступно после входа (Настройки → Войти)."
                });
                return;
            };
            let start = page.resume_at(episode.id);
            page.mark_started(&app.core, episode.id);
            let track = page.track(&app.core, episode, Some(&player));
            let client = app.core.client.clone();
            let quality = app.core.config.max_quality;
            let title = format!("{} – {}", page.data.details.short.display_name(), episode.title());
            set_busy(app, Some("Запускаю плеер…"));
            watch_player(
                app.navigation.serial,
                async move {
                    let video = client
                        .resolve_video(&player, quality, None, true)
                        .await
                        .map_err(|e| human_error(&e))?;
                    polka_core::player::play_stream(video, start, title).await
                },
                track,
            );
        }
        EpisodeAction::Download => {
            let Some(player) = page.own_player(details) else {
                app.toast("Скачать можно только серии с плеером AnimeLib");
                return;
            };
            let title = title_row(site, &page.data.details);
            let label = format!("{} ({})", episode.title(), player.team_name());
            let job = Job::episode(episode, player, app.core.config.max_quality);
            match app.core.downloader.enqueue(&title, &label, job) {
                Ok(_) => refresh_local(app),
                Err(e) => app.toast(format!("Не поставилось в очередь: {e:#}")),
            }
        }
    }
}

/// Запускает плеер и следит за ним в фоне: сначала сообщает о запуске, а после
/// закрытия плеера перечитывает прогресс.
fn watch_player(
    serial: u64,
    launch: impl Future<Output = Result<polka_core::player::Playback, String>> + Send + 'static,
    track: polka_core::player::Track,
) {
    tokio::spawn(async move {
        match launch.await {
            Ok(playback) => {
                let message = playback.message.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    app_do(move |app| {
                        clear_busy(app, serial);
                        app.toast(message);
                    })
                });
                playback.track(track).await;
                let _ = slint::invoke_from_event_loop(|| app_do(refresh_local));
            }
            Err(e) => {
                let _ = slint::invoke_from_event_loop(move || {
                    app_do(move |app| {
                        clear_busy(app, serial);
                        app.toast(e);
                    })
                });
            }
        }
    });
}

// ---------------------------------------------------------------- отрисовка

/// Кладёт состояние страницы в разметку.
pub fn push(app: &App) {
    let s = app.ui.global::<TitleState>();
    let Some(view) = &app.title else { return };
    s.set_busy(view.busy.clone().unwrap_or_default().into());
    let Some(page) = &view.page else {
        s.set_loaded(false);
        s.set_error(view.error.clone().unwrap_or_default().into());
        return;
    };
    let d = &page.data.details;
    s.set_loaded(true);
    s.set_error("".into());
    s.set_name(d.short.display_name().into());
    let alt = d.short.eng_name.as_deref().unwrap_or(&d.short.name);
    s.set_alt_name(if alt == d.short.display_name() { "" } else { alt }.into());
    let mut facts = Vec::new();
    let mut fact_rows = Vec::new();
    let mut fact = |label: &str, value: &str| {
        facts.push(value.to_owned());
        fact_rows.push(super::TitleFact {
            label: label.into(),
            value: value.into(),
        });
    };
    if let Some(k) = &d.short.kind {
        fact("Тип", &k.label);
    }
    if let Some(st) = &d.short.status {
        fact("Статус", &st.label);
    }
    if let Some(y) = &d.short.release_date {
        fact("Дата выхода", y);
    }
    if let Some(a) = &d.short.age_restriction {
        fact("Возраст", &a.label);
    }
    if let Some(r) = d.short.rating.as_ref().filter(|r| r.average > 0.0) {
        fact("Оценка", &format!("★ {:.1} ({} голосов)", r.average, r.votes));
    }
    s.set_facts(facts.join(" · ").into());
    s.set_fact_rows(ModelRc::new(VecModel::from(fact_rows)));
    s.set_genres(
        d.genres
            .iter()
            .map(|g| g.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
            .into(),
    );
    s.set_summary(d.summary_text().into());
    s.set_offline(page.data.offline);
    s.set_is_anime(view.site.is_anime());
    s.set_is_ranobe(view.site.is_ranobe());

    // С входом библиотека – это закладки сайта с его папками.
    let folders = app.core.folders_for(view.site);
    let use_folders = page.bookmark_known && !folders.is_empty() && !page.data.offline;
    s.set_use_folders(use_folders);
    if use_folders {
        let mut labels: Vec<String> = folders.iter().map(|f| f.name.clone()).collect();
        if page.bookmark.is_some() {
            labels.push("Убрать из закладок".into());
        }
        let selected = page
            .bookmark
            .as_ref()
            .and_then(|b| folders.iter().position(|f| f.id == b.status));
        if selected.is_none() {
            labels.insert(0, "+ В закладки".into());
        }
        let plans = page
            .bookmark
            .is_none()
            .then(|| labels.iter().position(|label| label == "В планах"))
            .flatten();
        s.set_plans_index(plans.map_or(-1, |index| index as i32));
        s.set_folders(models::strings(labels));
        // Без закладки первым идёт «+ В закладки», и номера папок сдвинуты на один.
        s.set_folder(selected.map(|i| i as i32).unwrap_or(0));
    }
    s.set_in_library(page.in_library);
    s.set_resume_label(
        page.resume()
            .and_then(|r| resume_label(page, &r))
            .unwrap_or_default()
            .into(),
    );
    s.set_newest_first(page.newest_first);

    if view.site.is_anime() {
        s.set_count_label(format!("Серий: {}", page.data.episodes.len()).into());
        s.set_variant_label("Озвучка".into());
        s.set_variants(models::strings(
            page.teams.iter().map(|t| format!("{} ({})", t.name, t.translation)),
        ));
        s.set_variant(page.teams.iter().position(|t| Some(t.id) == page.team).unwrap_or(0) as i32);
        let rows: Vec<ItemRow> = page.episode_rows().into_iter().map(|r| episode_row(&r)).collect();
        s.set_rows(ModelRc::new(VecModel::from(rows)));
    } else {
        s.set_count_label(format!("Глав: {}", page.chapters_asc().len()).into());
        s.set_variant_label("Перевод".into());
        let branches = page.branch_choices();
        s.set_variant(
            branches
                .iter()
                .position(|(id, _)| Some(*id) == page.branch)
                .unwrap_or(0) as i32,
        );
        s.set_variants(models::strings(branches.into_iter().map(|(_, label)| label)));
        let ranobe = view.site.is_ranobe();
        let rows: Vec<ItemRow> = page
            .chapter_rows()
            .into_iter()
            .map(|r| chapter_row(&r, ranobe))
            .collect();
        s.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}

/// Порядок в списке после смены ветки: номера колбэков индексируют то же, что `push`.
fn chapter_row(r: &title::ChapterRow<'_>, ranobe: bool) -> ItemRow {
    let mut status = Vec::new();
    if !r.open {
        status.push(match r.opens_at.map(short_date) {
            Some(d) => format!("откроется {d}"),
            None => "платная".into(),
        });
    }
    match r.read {
        Read::Finished => status.push("прочитано".into()),
        Read::Started { position, total } if total > 0 && ranobe => {
            status.push(format!("абзац {position} из {total}"));
        }
        Read::Started { position, total } if total > 0 => status.push(format!("стр. {}/{}", position + 1, total)),
        _ => {}
    }
    if let Some(row) = r.download {
        status.push(download_label(row));
    }
    ItemRow {
        title: r.chapter.title().into(),
        sub: r.info.and_then(|b| b.translator()).unwrap_or("").into(),
        status: status.join(" · ").into(),
        done: r.read == Read::Finished,
        open: r.open,
        downloaded: r.download.is_some(),
    }
}

fn episode_row(r: &title::EpisodeRow<'_>) -> ItemRow {
    let mut status = Vec::new();
    match r.read {
        Read::Finished => status.push("просмотрено".to_string()),
        Read::Started { position, .. } if position > 0 => status.push(format!("остановились на {}", clock(position))),
        Read::Started { .. } => status.push("начато".to_string()),
        Read::None => {}
    }
    if let Some(row) = r.download {
        status.push(download_label(row));
    }
    ItemRow {
        title: r.episode.title().into(),
        sub: "".into(),
        status: status.join(" · ").into(),
        done: r.read == Read::Finished,
        open: true,
        downloaded: r.download.is_some(),
    }
}

/// Подпись кнопки «Продолжить».
fn resume_label(page: &TitlePage, resume: &Resume) -> Option<String> {
    match *resume {
        Resume::Chapter {
            chapter_id, page: p, ..
        } => {
            let chapter = page.data.chapters.iter().find(|c| c.id == chapter_id)?;
            let place = match p {
                Some(p) if page.site.is_ranobe() => format!(", абзац {p}"),
                Some(p) => format!(", стр. {p}"),
                None => String::new(),
            };
            Some(format!(
                "Продолжить: том {} глава {}{place}",
                chapter.volume, chapter.number
            ))
        }
        Resume::Episode { episode_id, secs, .. } => {
            let episode = page.data.episodes.iter().find(|e| e.id == episode_id)?;
            Some(match secs {
                Some(secs) => format!("Продолжить: {}, {}", episode.title(), format_timecode(secs)),
                None => format!("Продолжить: {}", episode.title()),
            })
        }
    }
}

fn download_label(row: &DownloadRow) -> String {
    match row.state {
        DownloadState::Done => "скачано".into(),
        DownloadState::Queued => "в очереди".into(),
        DownloadState::Paused => "пауза".into(),
        DownloadState::Failed => "ошибка загрузки".into(),
        DownloadState::Running if row.total > 10_000 => format!("качается {}%", row.done * 100 / row.total),
        DownloadState::Running if row.total > 0 => format!("качается {}/{}", row.done, row.total),
        DownloadState::Running => "качается…".into(),
    }
}

fn local_cover(app: &App, site: Site, slug: &str) -> Option<PathBuf> {
    let path = app.core.library.cover_path(site, slug);
    path.is_file().then_some(path)
}
