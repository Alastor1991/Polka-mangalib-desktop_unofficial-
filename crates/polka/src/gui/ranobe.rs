//! Читалка ранобэ: текст главы колонкой, место хранится в абзацах. Что открыть и
//! что записать, решает ядро (`RanobeSession`), здесь – разметка и прокрутка.

use std::time::Duration;

use libsocial::Site;
use libsocial::ranobe::RanobeChapter;
use polka_core::config::Config;
use polka_core::ranobe::RanobeSession;
use polka_core::reader::{ReaderStart, Source};
use slint::{ComponentHandle, Image, Model};

use super::images::ImageReq;
use super::rich::{KIND_TEXT, RichDoc};
use super::{App, AppWindow, RanobeState, Screen, app_do, human_error, spawn};

const FONT_MIN: u32 = 12;
const FONT_MAX: u32 = 32;

pub struct Ranobe {
    session: RanobeSession,
    title: String,
    title_id: u64,
    doc: RichDoc,
    loading: bool,
    error: Option<String>,
    /// Абзац, к которому прокрутить, когда придёт текст из сети.
    resume: Option<u32>,
    /// Номер открытой главы и их число: для кнопок соседних глав.
    index: usize,
    count: usize,
    offline: bool,
    /// Номер открытия главы: ответы о прежней главе отбрасываются.
    generation: u64,
    liked: bool,
    likes: u64,
    /// Лайк в пути: второй запрос вернул бы его обратно.
    like_pending: bool,
    jump_serial: i32,
    /// Абзац, который сейчас у верхней трети экрана.
    paragraph: Option<u32>,
}

impl Ranobe {
    pub fn close(&self, core: &polka_core::Core) {
        self.session.close(core);
    }

    fn text(&self) -> Option<&RanobeChapter> {
        self.session.text()
    }
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<RanobeState>();
    s.on_close(|| app_do(close));
    s.on_row_shown(|row| {
        app_do(move |app| {
            if let Some(p) = paragraph_of_row(app, row.max(0) as usize) {
                record(app, p);
            }
        })
    });
    s.on_reached_end(|| {
        app_do(|app| {
            let Some(total) = app.ranobe.as_ref().and_then(|r| r.text()).map(|t| t.paragraph_count()) else {
                return;
            };
            if total > 0 {
                record(app, total);
            }
        })
    });
    s.on_next_chapter(|| app_do(|app| go_chapter(app, 1)));
    s.on_prev_chapter(|| app_do(|app| go_chapter(app, -1)));
    s.on_font_step(|delta| app_do(move |app| font_step(app, delta)));
    s.on_retry(|| app_do(load_chapter));
    s.on_like(|| app_do(like));
    s.on_comments(|| {
        app_do(|app| {
            let Some(r) = &app.ranobe else { return };
            let Some(text) = r.text() else { return };
            let target = libsocial::comments::Target::Chapter {
                chapter_id: text.id,
                page: None,
            };
            let (title_id, heading) = (r.title_id, format!("Комментарии · {}", text.title()));
            super::comments::open(app, Site::RanobeLib, target, Some(title_id), heading);
        })
    });
    s.on_link(|url| {
        // Таймкоды бывают только в комментариях к видео, здесь им некуда вести.
        if !url.starts_with("polka-time:") {
            let _ = open::that_detached(url.as_str());
        }
    });
    s.on_image_clicked(|row| {
        app_do(move |app| {
            let Some(req) = app.ranobe.as_ref().and_then(|r| r.doc.req_of(row.max(0) as usize)) else {
                return;
            };
            let target = match req {
                ImageReq::Url { url, .. } => url.clone(),
                ImageReq::LocalPage(path) | ImageReq::File(path) => path.display().to_string(),
                ImageReq::Page { .. } => return,
            };
            if let Err(e) = open::that_detached(&target) {
                app.toast(format!("Картинка не открылась: {e}"));
            }
        })
    });
}

/// Открывает читалку ранобэ с выбранной главы.
pub fn open(app: &mut App, start: ReaderStart) {
    app.close_reader();
    let (index, count, offline) = (start.index, start.chapters.len(), start.offline);
    let (title, title_id) = (start.title.clone(), start.title_id);
    let Some(session) = RanobeSession::new(start) else {
        app.toast("Эту главу не получается открыть");
        return;
    };
    app.ui
        .global::<RanobeState>()
        .set_font_size(app.core.config.ranobe_font_size as i32);
    app.ranobe = Some(Ranobe {
        session,
        title,
        title_id,
        doc: RichDoc::default(),
        loading: false,
        error: None,
        resume: None,
        index,
        count,
        offline,
        generation: 0,
        liked: false,
        likes: 0,
        like_pending: false,
        jump_serial: 0,
        paragraph: None,
    });
    app.show(Screen::Ranobe);
    load_chapter(app);
}

fn close(app: &mut App) {
    app.close_reader();
    app.show(Screen::Title);
    super::title::refresh_local(app);
}

fn load_chapter(app: &mut App) {
    let Some(r) = &mut app.ranobe else { return };
    let (source, resume) = r.session.open_chapter(&app.core);
    show_chapter(app, source, resume);
}

/// Глава открыта ядром: показываем текст, ждём его из сети или объясняем, почему нельзя.
fn show_chapter(app: &mut App, source: Source, resume: Option<u32>) {
    app.images.forget_pages();
    let Some(r) = &mut app.ranobe else { return };
    r.generation += 1;
    r.error = None;
    r.loading = false;
    r.resume = None;
    r.paragraph = None;
    r.like_pending = false;
    r.doc = RichDoc::default();
    match source {
        Source::Ready => {
            build(app, resume);
            return;
        }
        Source::Unavailable(why) => r.error = Some(why.into()),
        Source::Remote => {
            r.loading = true;
            r.resume = resume;
            let generation = r.generation;
            let (ticket, future) = r.session.fetch_chapter(&app.core);
            spawn(
                async move { future.await.map_err(|e| human_error(&e)) },
                move |app, result| {
                    let Some(r) = &mut app.ranobe else { return };
                    if r.generation != generation {
                        return;
                    }
                    r.loading = false;
                    match result {
                        Ok(chapter) => {
                            if r.session.take_chapter(ticket, chapter) {
                                let resume = r.resume.take();
                                build(app, resume);
                                return;
                            }
                        }
                        Err(e) => r.error = Some(format!("Глава не загрузилась: {e}")),
                    }
                    push(app);
                },
            );
        }
    }
    push(app);
    scroll_to(app, None);
}

/// Текст главы готов: строим разметку и прокручиваем к сохранённому абзацу.
fn build(app: &mut App, resume: Option<u32>) {
    let Some(r) = &mut app.ranobe else { return };
    let Some(text) = r.session.text() else { return };
    r.doc = RichDoc::new(&text.doc, Site::RanobeLib);
    r.liked = text.is_liked;
    r.likes = text.likes_count;
    if text.paragraph_count() == 0 && text.doc.blocks.is_empty() {
        r.error = Some("В главе нет текста".into());
    }
    let row = resume
        .and_then(|p| text.block_of_paragraph(p))
        .and_then(|block| r.doc.row_of(block));
    r.doc.load_images(&mut app.images);
    push(app);
    scroll_to(app, row);
}

/// Просит разметку прокрутить к строке или к началу. Строки только что созданы и
/// ещё не разложены, поэтому просьба уходит на следующем обороте цикла событий.
fn scroll_to(app: &mut App, row: Option<usize>) {
    let Some(r) = &mut app.ranobe else { return };
    r.jump_serial += 1;
    let serial = r.jump_serial;
    let target = row.map_or(-1, |n| n as i32);
    slint::Timer::single_shot(Duration::from_millis(40), move || {
        app_do(move |app| {
            if app.ranobe.as_ref().is_none_or(|r| r.jump_serial != serial) {
                return;
            }
            let s = app.ui.global::<RanobeState>();
            s.set_jump_row(target);
            s.set_jump_serial(serial);
        })
    });
}

/// Номер абзаца у строки разметки. Цитата и список – один блок с несколькими
/// абзацами: k-я текстовая строка блока считается его k-м абзацем.
fn paragraph_of_row(app: &App, row: usize) -> Option<u32> {
    let r = app.ranobe.as_ref()?;
    let text = r.text()?;
    let source = r.doc.source_of(row)?;
    let span = text.spans.get(source)?;
    if span.count == 0 {
        return None;
    }
    let before = (0..row)
        .rev()
        .take_while(|&i| r.doc.source_of(i) == Some(source))
        .filter(|&i| r.doc.model.row_data(i).is_some_and(|b| b.kind == KIND_TEXT))
        .count() as u32;
    Some(span.first + before.min(span.count - 1))
}

fn record(app: &mut App, paragraph: u32) {
    let Some(r) = &mut app.ranobe else { return };
    if r.loading || r.error.is_some() || r.paragraph == Some(paragraph) {
        return;
    }
    r.paragraph = Some(paragraph);
    if let Err(e) = r.session.record_paragraph(&app.core, paragraph) {
        app.toast(format!("Место не сохранилось: {e:#}"));
    }
    push_counter(app);
}

fn go_chapter(app: &mut App, delta: isize) {
    let Some(r) = &mut app.ranobe else { return };
    let Some(index) = r.index.checked_add_signed(delta).filter(|&i| i < r.count) else {
        return;
    };
    // `go` сам ставит в очередь место в прежней главе и открывает новую.
    if let Some((source, resume)) = r.session.go(&app.core, delta) {
        r.index = index;
        show_chapter(app, source, resume);
    }
}

fn font_step(app: &mut App, delta: i32) {
    let size = (app.core.config.ranobe_font_size as i32 + delta * 2).clamp(FONT_MIN as i32, FONT_MAX as i32) as u32;
    if size == app.core.config.ranobe_font_size {
        return;
    }
    app.core.config.ranobe_font_size = size;
    app.ui.global::<RanobeState>().set_font_size(size as i32);
    let result = Config::load_file().and_then(|mut config| {
        config.ranobe_font_size = size;
        config.save()
    });
    if let Err(e) = result {
        app.toast(format!("Размер шрифта не запомнился: {e:#}"));
    }
}

fn like(app: &mut App) {
    if app.core.user_id.is_none() {
        app.toast("Сказать спасибо можно после входа");
        return;
    }
    let Some(r) = &mut app.ranobe else { return };
    let Some(chapter_id) = r.text().map(|t| t.id) else {
        return;
    };
    if r.like_pending || r.offline {
        return;
    }
    let before = (r.liked, r.likes);
    r.like_pending = true;
    r.liked = !r.liked;
    r.likes = if r.liked {
        r.likes + 1
    } else {
        r.likes.saturating_sub(1)
    };
    let generation = r.generation;
    let client = app.core.client.clone();
    push(app);
    spawn(
        async move { client.like_chapter(chapter_id).await.map_err(|e| human_error(&e)) },
        move |app, result| {
            let Some(r) = &mut app.ranobe else { return };
            if r.generation != generation {
                return;
            }
            r.like_pending = false;
            if let Err(e) = result {
                (r.liked, r.likes) = before;
                app.toast(format!("Спасибо не ушло: {e}"));
            }
            push(app);
        },
    );
}

pub fn image_ready(app: &mut App, key: &str, image: &Image) {
    if let Some(r) = &app.ranobe {
        r.doc.image_ready(key, image);
    }
}

fn push_counter(app: &App) {
    let Some(r) = &app.ranobe else { return };
    let total = r.text().map_or(0, |t| t.paragraph_count());
    let counter = match r.paragraph {
        Some(p) if total > 0 => format!("{} %", (p as u64 * 100 / total as u64).min(100)),
        _ => String::new(),
    };
    app.ui.global::<RanobeState>().set_counter(counter.into());
}

fn push(app: &App) {
    let Some(r) = &app.ranobe else { return };
    let s = app.ui.global::<RanobeState>();
    s.set_title(r.title.as_str().into());
    s.set_chapter(
        r.text()
            .map(|t| t.title())
            .unwrap_or_else(|| r.session.chapter().title())
            .into(),
    );
    s.set_blocks(r.doc.rc());
    s.set_has_prev(r.index > 0);
    s.set_has_next(r.index + 1 < r.count);
    s.set_loading(r.loading);
    s.set_error(r.error.clone().unwrap_or_default().into());
    s.set_can_like(!r.offline && r.text().is_some());
    s.set_liked(r.liked);
    s.set_likes(
        if r.likes > 0 {
            r.likes.to_string()
        } else {
            String::new()
        }
        .into(),
    );
    push_counter(app);
}
