//! Текст во весь экран поверх раздела: новость, статья справки, правила форума.
//! Экран, который открыл текст, сам грузит его и отдаёт сюда готовый документ;
//! ответ для текста, который уже закрыли или сменили, отбрасывается по номеру.

use libsocial::Site;
use libsocial::comments::Target;
use libsocial::rich::Doc;
use slint::{ComponentHandle, Image, ModelRc};

use super::images::ImageReq;
use super::rich::RichDoc;
use super::{App, AppWindow, DocState, app_do};

type Retry = Box<dyn FnOnce(&mut App)>;

pub struct DocView {
    serial: u64,
    pub(super) site: Site,
    doc: RichDoc,
    /// Комментарии к тексту и их заголовок.
    comments: Option<(Target, String)>,
    web: Option<String>,
    /// Что сделать по «Ещё раз».
    retry: Option<Retry>,
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<DocState>();
    s.on_close(|| app_do(close));
    s.on_retry(|| {
        app_do(|app| {
            if let Some(retry) = app.doc.as_mut().and_then(|d| d.retry.take()) {
                retry(app);
            }
        })
    });
    s.on_link(|url| app_do(move |app| app.open_link(&url)));
    s.on_image_clicked(|row| {
        app_do(move |app| {
            let Some(req) = app.doc.as_ref().and_then(|d| d.doc.req_of(row.max(0) as usize)) else {
                return;
            };
            let target = match req {
                ImageReq::Url { url, .. } => url.clone(),
                ImageReq::File(path) => path.display().to_string(),
                _ => return,
            };
            let _ = open::that_detached(target);
        })
    });
    s.on_comments(|| {
        app_do(|app| {
            let Some(d) = &app.doc else { return };
            let Some((target, heading)) = d.comments.clone() else {
                return;
            };
            let site = d.site;
            super::comments::open(app, site, target, None, heading);
        })
    });
    s.on_web(|| {
        app_do(|app| {
            if let Some(url) = app.doc.as_ref().and_then(|d| d.web.clone()) {
                let _ = open::that_detached(url);
            }
        })
    });
}

/// Открывает панель с заголовком и ожиданием. Возвращает номер, с которым
/// потом приходят текст или ошибка.
pub fn open_loading(app: &mut App, site: Site, heading: &str, web: Option<String>) -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    app.doc = Some(DocView {
        serial,
        site,
        doc: RichDoc::default(),
        comments: None,
        web: web.clone(),
        retry: None,
    });
    let s = app.ui.global::<DocState>();
    s.set_open(true);
    s.set_heading(heading.into());
    s.set_sub("".into());
    s.set_blocks(ModelRc::default());
    s.set_loading(true);
    s.set_error("".into());
    s.set_comments_label("".into());
    s.set_has_web(web.is_some());
    serial
}

/// Номер открытого сейчас текста.
pub fn current(app: &App) -> Option<u64> {
    app.doc.as_ref().map(|d| d.serial)
}

/// Текст пришёл. `comments` – куда ведёт кнопка комментариев и подпись на ней.
pub fn show(app: &mut App, serial: u64, heading: &str, sub: &str, doc: &Doc, comments: Option<(Target, String)>) {
    let Some(d) = app.doc.as_mut().filter(|d| d.serial == serial) else {
        return;
    };
    d.doc = RichDoc::new(doc, d.site);
    d.doc.load_images(&mut app.images);
    let label = comments.as_ref().map(|(_, label)| label.clone()).unwrap_or_default();
    d.comments = comments.map(|(target, _)| (target, format!("Комментарии · {heading}")));
    let s = app.ui.global::<DocState>();
    s.set_heading(heading.into());
    s.set_sub(sub.into());
    s.set_blocks(d.doc.rc());
    s.set_loading(false);
    s.set_error("".into());
    s.set_comments_label(label.into());
}

/// Текст не загрузился. `retry` повторяет загрузку.
pub fn failed(app: &mut App, serial: u64, error: &str, retry: impl FnOnce(&mut App) + 'static) {
    let Some(d) = app.doc.as_mut().filter(|d| d.serial == serial) else {
        return;
    };
    d.retry = Some(Box::new(retry));
    let s = app.ui.global::<DocState>();
    s.set_loading(false);
    s.set_error(error.into());
}

pub fn close(app: &mut App) {
    if app.doc.take().is_some() {
        super::comments::close(app);
    }
    app.ui.global::<DocState>().set_open(false);
}

pub fn image_ready(app: &mut App, key: &str, image: &Image) {
    if let Some(d) = &app.doc {
        d.doc.image_ready(key, image);
    }
}
