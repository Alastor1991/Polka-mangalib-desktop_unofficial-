//! Читалка манги: лента для вебтунов и постраничный режим, с диска или из сети.
//! Что открыть, откуда брать страницы и что записать, решает ядро
//! (`ReaderSession`), здесь – картинки, прокрутка и кнопки.
//!
//! Ранобэ открывается в своей читалке (`ranobe.rs`): у него текст, а не страницы.

use std::rc::Rc;

use libsocial::models::ChapterPages;
use polka_core::reader::{ChapterTicket, PageSrc, ReaderSession, ReaderStart, Source};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};

use super::images::ImageReq;
use super::{App, AppWindow, ReaderPage, ReaderState, Screen, app_do, human_error, spawn};

/// Сколько страниц вперёд держать загруженными.
const AHEAD: usize = 6;
/// Сколько страниц позади не выгружать.
const BEHIND: usize = 2;

pub struct Reader {
    session: ReaderSession,
    loading: bool,
    error: Option<String>,
    paged: bool,
    /// Куда перемотать, когда придут страницы из сети.
    saved_page: Option<usize>,
    server: String,
    model: Rc<VecModel<ReaderPage>>,
    jump_serial: i32,
}

impl Reader {
    pub fn close(&self, core: &polka_core::Core) {
        self.session.close(core);
    }

    fn req(&self, i: usize) -> Option<ImageReq> {
        Some(match self.session.pages.get(i)? {
            PageSrc::Local(path) => ImageReq::LocalPage(path.clone()),
            PageSrc::Remote(page) => ImageReq::Page {
                site: self.session.start.site,
                page: page.clone(),
                server: self.server.clone(),
            },
        })
    }
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<ReaderState>();
    s.on_close(|| app_do(close));
    s.on_page_shown(|i| {
        app_do(move |app| {
            let Some(reader) = &mut app.reader else { return };
            let page = i.max(0) as usize;
            if reader.paged || page == reader.session.page || page >= reader.session.pages.len() {
                return;
            }
            reader.session.page = page;
            reader.session.save(&app.core);
            ensure_window(app);
            push_counter(app);
        })
    });
    s.on_next_page(|| app_do(|app| step_page(app, 1)));
    s.on_prev_page(|| app_do(|app| step_page(app, -1)));
    s.on_next_chapter(|| app_do(|app| go_chapter(app, 1)));
    s.on_prev_chapter(|| app_do(|app| go_chapter(app, -1)));
    s.on_toggle_mode(|| {
        app_do(|app| {
            let Some(reader) = &mut app.reader else { return };
            reader.paged = !reader.paged;
            let page = reader.session.page;
            push(app);
            jump(app, page);
        })
    });
    s.on_retry(|| app_do(retry));
    s.on_like(|| app_do(like));
    s.on_comments(|| {
        app_do(|app| {
            let Some(reader) = &app.reader else { return };
            let session = &reader.session;
            let (site, target, title_id) = (session.start.site, session.chapter_comments(), session.start.title_id);
            let heading = format!("Комментарии · {}", session.chapter().title());
            super::comments::open(app, site, target, Some(title_id), heading);
        })
    });
}

/// Открывает читалку. Ранобэ уходит в свою читалку.
pub fn open(app: &mut App, start: ReaderStart) {
    if start.site.is_ranobe() {
        super::ranobe::open(app, start);
        return;
    }
    app.close_reader();
    app.reader = Some(Reader {
        session: ReaderSession::new(start),
        loading: false,
        error: None,
        paged: false,
        saved_page: None,
        server: app.core.config.image_server.clone(),
        model: Rc::new(VecModel::default()),
        jump_serial: 0,
    });
    app.show(Screen::Reader);
    load_chapter(app);
}

fn close(app: &mut App) {
    app.close_reader();
    app.show(Screen::Title);
    super::title::refresh_local(app);
}

fn load_chapter(app: &mut App) {
    app.images.forget_pages();
    let Some(reader) = &mut app.reader else { return };
    reader.error = None;
    reader.saved_page = None;
    reader.loading = false;
    let (source, resume) = reader.session.open_chapter(&app.core);
    match source {
        Source::Ready => {
            build_pages(app);
            // Лайк скачанной главы знает только сервер: спрашиваем, если есть сеть.
            if !app.reader.as_ref().is_some_and(|r| r.session.start.offline) {
                fetch(app);
            }
            jump(app, resume.unwrap_or(0));
        }
        Source::Unavailable(why) => reader.error = Some(why.into()),
        Source::Remote => {
            reader.loading = true;
            reader.saved_page = resume;
            fetch(app);
        }
    }
    push(app);
}

fn fetch(app: &mut App) {
    let Some(reader) = &app.reader else { return };
    let (ticket, future) = reader.session.fetch_chapter(&app.core);
    spawn(
        async move { future.await.map_err(|e| human_error(&e)) },
        move |app, result| fetched(app, ticket, result),
    );
}

fn fetched(app: &mut App, ticket: ChapterTicket, result: Result<ChapterPages, String>) {
    let Some(reader) = &mut app.reader else { return };
    match result {
        Ok(chapter) => {
            let had_pages = !reader.session.pages.is_empty();
            if !reader.session.take_chapter(ticket, chapter) {
                return;
            }
            reader.loading = false;
            if !had_pages {
                if reader.session.pages.is_empty() {
                    reader.error = Some("В главе нет страниц".into());
                } else {
                    let resume = reader.saved_page.take().unwrap_or(0);
                    build_pages(app);
                    jump(app, resume);
                }
            }
        }
        // Ошибка запроса скачанной главы (за лайком) читать не мешает.
        Err(e) if reader.loading => {
            reader.loading = false;
            reader.error = Some(e);
        }
        Err(_) => {}
    }
    push(app);
}

/// Заводит строки страниц: место под каждую известно до загрузки картинки.
fn build_pages(app: &mut App) {
    let Some(reader) = &app.reader else { return };
    let rows: Vec<ReaderPage> = reader
        .session
        .pages
        .iter()
        .map(|p| {
            let aspect = match p {
                PageSrc::Remote(p) => match (p.width, p.height) {
                    (Some(w), Some(h)) if w > 0 => h as f32 / w as f32,
                    _ => 1.42,
                },
                PageSrc::Local(_) => 1.42,
            };
            ReaderPage {
                tiles: ModelRc::default(),
                aspect,
                loaded: false,
                failed: "".into(),
            }
        })
        .collect();
    reader.model.set_vec(rows);
    ensure_window(app);
}

/// Грузит страницы вокруг текущей и выгружает далёкие.
fn ensure_window(app: &mut App) {
    let Some(reader) = &app.reader else { return };
    let current = reader.session.page;
    let count = reader.session.pages.len();
    let from = current.saturating_sub(BEHIND);
    let to = (current + AHEAD).min(count);
    for i in 0..count {
        let Some(req) = reader.req(i) else { continue };
        if (from..to).contains(&i) {
            if let Some(picture) = app.images.request(&req) {
                set_page(reader, i, Some(&picture), None);
            }
        } else if reader.model.row_data(i).is_some_and(|r| r.loaded) {
            app.images.drop_page(&req);
            set_page(reader, i, None, None);
        }
    }
}

fn set_page(reader: &Reader, i: usize, picture: Option<&super::images::Picture>, failed: Option<&str>) {
    let Some(mut row) = reader.model.row_data(i) else {
        return;
    };
    match picture {
        Some(p) => {
            row.tiles = ModelRc::new(VecModel::from(p.tiles.clone()));
            row.aspect = p.aspect();
            row.loaded = true;
            row.failed = "".into();
        }
        None => {
            row.tiles = ModelRc::new(VecModel::<Image>::default());
            row.loaded = false;
            row.failed = failed.unwrap_or_default().into();
        }
    }
    reader.model.set_row_data(i, row);
}

pub fn image_ready(app: &mut App, key: &str) {
    let Some(reader) = &app.reader else { return };
    for i in 0..reader.session.pages.len() {
        if reader.req(i).is_some_and(|r| r.key() == key) {
            let picture = app.images.get(key);
            set_page(reader, i, picture.as_ref(), None);
        }
    }
}

pub fn image_failed(app: &mut App, key: &str) {
    let Some(reader) = &app.reader else { return };
    for i in 0..reader.session.pages.len() {
        if reader.req(i).is_some_and(|r| r.key() == key) {
            set_page(reader, i, None, app.images.error(key));
        }
    }
}

fn jump(app: &mut App, page: usize) {
    let Some(reader) = &mut app.reader else { return };
    let page = page.min(reader.session.pages.len().saturating_sub(1));
    reader.session.page = page;
    reader.jump_serial += 1;
    let serial = reader.jump_serial;
    app.ui.global::<ReaderState>().set_current(page as i32);
    // Строки страниц могли только что появиться и ещё не разложены: просьба
    // прокрутить уходит на следующем обороте цикла событий, иначе её не заметят.
    slint::Timer::single_shot(std::time::Duration::from_millis(40), move || {
        app_do(move |app| {
            if app.reader.as_ref().is_none_or(|r| r.jump_serial != serial) {
                return;
            }
            let s = app.ui.global::<ReaderState>();
            s.set_jump_page(page as i32);
            s.set_jump_serial(serial);
        })
    });
    ensure_window(app);
    push_counter(app);
}

fn step_page(app: &mut App, delta: isize) {
    let Some(reader) = &mut app.reader else { return };
    let next = reader.session.page as isize + delta;
    if next < 0 {
        return;
    }
    if next as usize >= reader.session.pages.len() {
        if delta > 0 {
            go_chapter(app, 1);
        }
        return;
    }
    reader.session.page = next as usize;
    reader.session.save(&app.core);
    jump(app, next as usize);
}

fn go_chapter(app: &mut App, delta: isize) {
    let Some(reader) = &mut app.reader else { return };
    if reader.session.go(&app.core, delta) {
        load_chapter(app);
    }
}

fn retry(app: &mut App) {
    let Some(reader) = &app.reader else { return };
    if reader.session.pages.is_empty() {
        load_chapter(app);
        return;
    }
    let failed: Vec<ImageReq> = (0..reader.session.pages.len())
        .filter_map(|i| reader.req(i))
        .filter(|r| app.images.error(&r.key()).is_some())
        .collect();
    for req in failed {
        app.images.retry(&req);
    }
    ensure_window(app);
}

fn like(app: &mut App) {
    let Some(reader) = &mut app.reader else { return };
    let Some(reactions) = &mut reader.session.reactions else {
        return;
    };
    if app.core.user_id.is_none() {
        app.toast("Сказать спасибо можно после входа");
        return;
    }
    if !reactions.toggle_like() {
        return;
    }
    let chapter_id = reactions.chapter_id;
    let client = app.core.client.clone();
    push(app);
    spawn(
        async move { client.like_chapter(chapter_id).await.map_err(|e| human_error(&e)) },
        move |app, result| {
            let Some(reactions) = app.reader.as_mut().and_then(|r| r.session.reactions.as_mut()) else {
                return;
            };
            match result {
                Ok(()) => reactions.like_saved(chapter_id),
                Err(e) => {
                    reactions.like_failed(chapter_id);
                    app.toast(format!("Спасибо не ушло: {e}"));
                }
            }
            push(app);
        },
    );
}

fn push_counter(app: &App) {
    let Some(reader) = &app.reader else { return };
    let s = app.ui.global::<ReaderState>();
    let count = reader.session.pages.len();
    s.set_counter(if count == 0 {
        "".into()
    } else {
        format!("{} / {count}", reader.session.page + 1).into()
    });
    s.set_current(reader.session.page as i32);
}

fn push(app: &App) {
    let Some(reader) = &app.reader else { return };
    let s = app.ui.global::<ReaderState>();
    let session = &reader.session;
    s.set_title(session.start.title.clone().into());
    s.set_chapter(session.chapter().title().into());
    s.set_pages(ModelRc::from(reader.model.clone()));
    s.set_paged(reader.paged);
    s.set_has_prev(session.has_prev());
    s.set_has_next(session.has_next());
    s.set_loading(reader.loading);
    s.set_error(reader.error.clone().unwrap_or_default().into());
    match &session.reactions {
        Some(r) => {
            s.set_can_like(true);
            s.set_liked(r.liked);
            s.set_likes(
                if r.likes > 0 {
                    r.likes.to_string()
                } else {
                    String::new()
                }
                .into(),
            );
        }
        None => s.set_can_like(false),
    }
    push_counter(app);
}
