//! Комментарии в боковой панели. Дерево, голоса, ответы, правка, удаление, жалобы и
//! подписку ведёт ядро (`CommentSection`); здесь – запросы, картинки и разметка.
//!
//! Панель одна на окно. Экран открывает её функцией `open` с адресом дерева, и ответы
//! на запросы прежней панели отбрасываются по её номеру.

use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use libsocial::Site;
use libsocial::comments::{Comment, CommentSort, Target, Vote};
use libsocial::rich::Doc;
use polka_core::comment_write::CommentSection;
use polka_core::paging::SectionState;
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};

use super::images::ImageReq;
use super::models::{ago, strings};
use super::rich::RichDoc;
use super::{App, AppWindow, CommentRow, CommentsState, app_do, human_error, spawn};

const SORTS: [(CommentSort, &str); 3] = [
    (CommentSort::Newest, "Сначала новые"),
    (CommentSort::Oldest, "Сначала старые"),
    (CommentSort::Popular, "Сначала популярные"),
];
/// С какой глубины ветки свёрнуты, пока их не развернут.
const COLLAPSE_AT: usize = 4;

pub struct CommentsView {
    /// Номер открытия панели: ответы для прежней панели не трогают новую.
    serial: u64,
    pub(super) site: Site,
    section: CommentSection,
    focused_comment: Option<u64>,
    /// Id комментария у каждой строки разметки.
    ids: Vec<u64>,
    texts: Vec<RichDoc>,
    avatars: Vec<Option<String>>,
    model: Rc<VecModel<CommentRow>>,
    error: Option<String>,
    confirm_delete: Option<u64>,
    report_for: Option<u64>,
}

thread_local! {
    static SERIAL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<CommentsState>();
    s.set_sorts(strings(SORTS.iter().map(|(_, label)| *label)));
    s.on_close(|| app_do(close));
    s.on_more(|| app_do(load));
    s.on_retry(|| {
        app_do(|app| {
            if let Some(v) = &mut app.comments {
                v.error = None;
                v.section.reload();
            }
            load(app);
            load_sticky(app);
        })
    });
    s.on_sort_chosen(|i| {
        app_do(move |app| {
            let Some(v) = &mut app.comments else { return };
            let Some((sort, _)) = SORTS.get(i as usize) else { return };
            v.section.set_sort(*sort);
            v.error = None;
            load(app);
            load_sticky(app);
        })
    });
    s.on_vote(|row, up| app_do(move |app| vote(app, row, if up { Vote::Up } else { Vote::Down })));
    s.on_reply(|row| {
        app_do(move |app| {
            let Some(v) = &mut app.comments else { return };
            let Some(c) = comment_at(v, row).cloned() else { return };
            v.section.set_reply_to(Some(c));
            push(app);
        })
    });
    s.on_cancel_reply(|| {
        app_do(|app| {
            if let Some(v) = &mut app.comments {
                v.section.set_reply_to(None);
            }
            push(app);
        })
    });
    s.on_toggle_branch(|row| {
        app_do(move |app| {
            let Some(v) = &mut app.comments else { return };
            let Some(&id) = v.ids.get(row as usize) else { return };
            v.section.toggle_branch(id);
            push(app);
        })
    });
    s.on_edit(|row| app_do(move |app| edit(app, row)));
    s.on_save_edit(|| app_do(save_edit));
    s.on_cancel_edit(|| {
        app_do(|app| {
            if let Some(v) = &mut app.comments {
                v.section.close_editor();
            }
            push(app);
        })
    });
    s.on_attach_edit(|| {
        app_do(|app| {
            let id = app.comments.as_ref().and_then(|v| v.section.editor()).map(|(id, _)| id);
            if id.is_some() {
                attach(app, id);
            }
        })
    });
    s.on_ask_delete(|row| {
        app_do(move |app| {
            let Some(v) = &mut app.comments else { return };
            v.confirm_delete = (row >= 0).then(|| v.ids.get(row as usize).copied()).flatten();
            push(app);
        })
    });
    s.on_delete(|row| app_do(move |app| delete(app, row)));
    s.on_report(|row| app_do(move |app| open_report(app, row)));
    s.on_send_report(|| app_do(send_report));
    s.on_cancel_report(|| {
        app_do(|app| {
            if let Some(v) = &mut app.comments {
                v.report_for = None;
            }
            push(app);
        })
    });
    s.on_send(|| app_do(send));
    s.on_retry_anyway(|| {
        app_do(|app| {
            if let Some(v) = &mut app.comments {
                v.section.retry_anyway();
            }
            send(app);
        })
    });
    s.on_attach(|| app_do(|app| attach(app, None)));
    s.on_clear_attachments(|| {
        app_do(|app| {
            if let Some(form) = app.comments.as_mut().and_then(|v| v.section.form_mut(None)) {
                form.images.clear();
            }
            push(app);
        })
    });
    s.on_toggle_subscription(|| app_do(toggle_subscription));
    s.on_link(|url| {
        if url.starts_with("https://") || url.starts_with("http://") || url.starts_with('/') {
            app_do(move |app| app.open_link(&url));
        }
    });
}

/// Открывает панель комментариев к объекту. `title_id` нужен подписке на главу и серию.
pub fn open(app: &mut App, site: Site, target: Target, title_id: Option<u64>, heading: impl Into<String>) {
    open_panel(app, site, target, title_id, heading.into(), None);
}

pub fn open_thread(app: &mut App, site: Site, target: Target, comment: u64) {
    open_panel(app, site, target, None, "Ветка комментария".into(), Some(comment));
}

fn open_panel(
    app: &mut App,
    site: Site,
    target: Target,
    title_id: Option<u64>,
    heading: String,
    focused_comment: Option<u64>,
) {
    let serial = SERIAL.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    app.comments = Some(CommentsView {
        serial,
        site,
        section: CommentSection::new(target, title_id),
        focused_comment,
        ids: Vec::new(),
        texts: Vec::new(),
        avatars: Vec::new(),
        model: Rc::new(VecModel::default()),
        error: None,
        confirm_delete: None,
        report_for: None,
    });
    let s = app.ui.global::<CommentsState>();
    s.set_heading(heading.into());
    s.set_sort(0);
    s.set_draft("".into());
    s.set_open(true);
    load(app);
    load_sticky(app);
    load_subscription(app);
    push(app);
}

pub fn close(app: &mut App) {
    app.comments = None;
    app.ui.global::<CommentsState>().set_open(false);
}

/// Ответ относится к открытой сейчас панели.
fn view(app: &mut App, serial: u64) -> Option<&mut CommentsView> {
    app.comments.as_mut().filter(|v| v.serial == serial)
}

fn comment_at(v: &CommentsView, row: i32) -> Option<&Comment> {
    v.section.thread().get(*v.ids.get(usize::try_from(row).ok()?)?)
}

fn viewer(app: &App) -> u64 {
    app.core.user_id.unwrap_or(0)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Следующая страница дерева или первая после записи.
fn load(app: &mut App) {
    let Some(v) = &mut app.comments else { return };
    let focus = v
        .focused_comment
        .map(|id| (id, v.section.thread().target, v.section.thread().sort));
    let Some((ticket, req)) = v.section.next_comments_request() else {
        push(app);
        return;
    };
    let serial = v.serial;
    let client = app.core.client.clone();
    spawn(
        async move {
            match focus {
                Some((id, target, sort)) => client.comment_thread(target, id, sort).await,
                None => req.run(&client).await,
            }
        },
        move |app, result| {
            let Some(v) = view(app, serial) else { return };
            if let Err(e) = v.section.apply_comments(ticket, result) {
                v.error = Some(format!("Комментарии не загрузились: {}", human_error(&e)));
            }
            push(app);
        },
    );
    push(app);
}

fn load_sticky(app: &mut App) {
    let Some(v) = &mut app.comments else { return };
    if v.focused_comment.is_some() {
        return;
    }
    let Some((ticket, req)) = v.section.start_sticky() else {
        return;
    };
    let serial = v.serial;
    let client = app.core.client.clone();
    spawn(async move { req.run(&client).await }, move |app, result| {
        let Some(v) = view(app, serial) else { return };
        v.section.sticky_loaded(ticket, result);
        push(app);
    });
}

fn load_subscription(app: &mut App) {
    if app.core.user_id.is_none() {
        return;
    }
    let Some(v) = &mut app.comments else { return };
    let Some((ticket, req)) = v.section.start_subscription() else {
        return;
    };
    let serial = v.serial;
    let client = app.core.client.clone();
    spawn(async move { req.run(&client).await }, move |app, result| {
        let Some(v) = view(app, serial) else { return };
        let _ = v.section.subscription_loaded(ticket, result);
        push(app);
    });
}

fn toggle_subscription(app: &mut App) {
    let Some(v) = &mut app.comments else { return };
    let Some((ticket, req)) = v.section.toggle_subscription() else {
        return;
    };
    let serial = v.serial;
    let client = app.core.client.clone();
    spawn(async move { req.run(&client).await }, move |app, result| {
        let Some(v) = view(app, serial) else { return };
        let failed = v.section.subscription_loaded(ticket, result).err();
        if let Some(e) = failed {
            app.toast(format!("Подписка не переключилась: {}", human_error(&e)));
            load_subscription(app);
        }
        push(app);
    });
    push(app);
}

/// После записи, которую ядро сочло неоднозначной, дерево читается заново.
fn after_write(app: &mut App) {
    if app.comments.as_ref().is_some_and(|v| v.section.needs_reload()) {
        load(app);
        load_sticky(app);
    }
    push(app);
}

fn vote(app: &mut App, row: i32, vote: Vote) {
    let Some(v) = &mut app.comments else { return };
    let Some(&id) = v.ids.get(row as usize) else { return };
    let Some((ticket, step)) = v.section.vote(id, vote) else {
        return;
    };
    run_step(app, ticket, step, None);
}

/// Выполняет запись над комментарием и сообщает ядру ответ.
fn run_step(
    app: &mut App,
    ticket: polka_core::paging::Ticket,
    step: polka_core::comment_write::CommentStep,
    done: Option<&'static str>,
) {
    let Some(v) = &app.comments else { return };
    let serial = v.serial;
    let client = app.core.client.clone();
    spawn(async move { step.run(&client).await }, move |app, result| {
        let Some(v) = view(app, serial) else { return };
        match v.section.finish(ticket, result) {
            Ok(()) => {
                if let Some(text) = done {
                    app.toast(text);
                }
            }
            Err(e) => app.toast(format!("Не получилось: {}", human_error(&e))),
        }
        after_write(app);
    });
    push(app);
}

fn edit(app: &mut App, row: i32) {
    let viewer = viewer(app);
    let Some(v) = &mut app.comments else { return };
    let Some(&id) = v.ids.get(row as usize) else { return };
    let Some(form) = v.section.edit(id, viewer, now_secs()) else {
        app.toast("Править можно только свой комментарий и только двое суток");
        return;
    };
    let text = form.text.plain_text();
    app.ui.global::<CommentsState>().set_edit_text(text.into());
    push(app);
}

fn save_edit(app: &mut App) {
    let viewer = viewer(app);
    let text = app.ui.global::<CommentsState>().get_edit_text().to_string();
    let Some(v) = &mut app.comments else { return };
    let Some((id, _)) = v.section.editor() else { return };
    if let Some(form) = v.section.form_mut(Some(id)) {
        form.text = Doc::from_plain(&text);
    }
    match v.section.save_edit(id, viewer, now_secs()) {
        Some((ticket, step)) => {
            v.section.close_editor();
            run_step(app, ticket, step, None);
        }
        None => app.toast("Сохранить не получилось: пустой текст, срок правки вышел или ещё грузится картинка"),
    }
}

fn delete(app: &mut App, row: i32) {
    let viewer = viewer(app);
    let Some(v) = &mut app.comments else { return };
    v.confirm_delete = None;
    let Some(&id) = v.ids.get(row as usize) else { return };
    if let Some((ticket, step)) = v.section.delete(id, viewer) {
        run_step(app, ticket, step, Some("Комментарий удалён"));
    }
}

fn open_report(app: &mut App, row: i32) {
    let Some(v) = &mut app.comments else { return };
    let Some(&id) = v.ids.get(row as usize) else { return };
    v.report_for = Some(id);
    let s = app.ui.global::<CommentsState>();
    s.set_report_reason(0);
    s.set_report_note("".into());
    if let Some((ticket, req)) = v.section.start_report_reasons() {
        let serial = v.serial;
        let client = app.core.client.clone();
        spawn(async move { req.run(&client).await }, move |app, result| {
            let Some(v) = view(app, serial) else { return };
            v.section
                .report_reasons
                .finish(ticket, result.map_err(|e| human_error(&e)));
            if let SectionState::Failed(e) = v.section.report_reasons.state() {
                let e = e.clone();
                v.report_for = None;
                app.toast(format!("Причины жалоб не загрузились: {e}"));
            }
            push(app);
        });
    }
    push(app);
}

fn send_report(app: &mut App) {
    let s = app.ui.global::<CommentsState>();
    let (index, note) = (s.get_report_reason(), s.get_report_note().to_string());
    let Some(v) = &mut app.comments else { return };
    let Some(id) = v.report_for else { return };
    let Some(reason) = v
        .section
        .report_reasons
        .get()
        .and_then(|r| r.get(index.max(0) as usize))
        .cloned()
    else {
        return;
    };
    match v.section.report(id, &reason, note) {
        Some((ticket, step)) => {
            v.report_for = None;
            run_step(app, ticket, step, Some("Жалоба отправлена"));
        }
        None => app.toast("Для этой причины нужно пояснение"),
    }
}

fn send(app: &mut App) {
    let draft = app.ui.global::<CommentsState>().get_draft().to_string();
    let Some(v) = &mut app.comments else { return };
    if let Some(form) = v.section.form_mut(None) {
        form.text = Doc::from_plain(&draft);
    }
    let Some((ticket, post)) = v.section.post() else {
        if !v.section.is_sending() && draft.trim().is_empty() {
            app.toast("Напишите что-нибудь или приложите картинку");
        }
        return;
    };
    let serial = v.serial;
    let client = app.core.client.clone();
    spawn(async move { post.run(&client).await }, move |app, result| {
        let Some(v) = view(app, serial) else { return };
        let sent = v.section.posted(ticket, result);
        let cleared = v.section.composer().form.text.is_empty() && v.section.composer().reply_to.is_none();
        match sent {
            Ok(()) if cleared => app.ui.global::<CommentsState>().set_draft("".into()),
            Ok(()) => {}
            Err(e) => app.toast(format!("Комментарий не отправился: {}", human_error(&e))),
        }
        after_write(app);
    });
    push(app);
}

/// Выбор картинок с диска и загрузка на сервер: в новый комментарий (`None`) или в правку.
fn attach(app: &mut App, edit_id: Option<u64>) {
    let Some(v) = &app.comments else { return };
    let serial = v.serial;
    spawn(
        async move {
            let Some(files) = rfd::AsyncFileDialog::new()
                .set_title("Картинки к комментарию")
                .add_filter("Картинки", &["jpg", "jpeg", "png", "webp", "gif"])
                .pick_files()
                .await
            else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for f in files {
                out.push((f.file_name(), f.read().await));
            }
            out
        },
        move |app, files| {
            let Some(v) = view(app, serial) else { return };
            let Some((ticket, req)) = v.section.start_upload(edit_id, files) else {
                return;
            };
            let client = app.core.client.clone();
            spawn(async move { req.run(&client).await }, move |app, result| {
                let Some(v) = view(app, serial) else { return };
                if let Err(e) = v.section.uploaded(ticket, result) {
                    app.toast(format!("Картинка не загрузилась: {}", human_error(&e)));
                }
                push(app);
            });
            push(app);
        },
    );
}

pub fn image_ready(app: &mut App, key: &str, image: &Image) {
    let Some(v) = &app.comments else { return };
    for doc in &v.texts {
        doc.image_ready(key, image);
    }
    for (row, k) in v.avatars.iter().enumerate() {
        if k.as_deref() == Some(key)
            && let Some(mut data) = v.model.row_data(row)
        {
            data.avatar = image.clone();
            data.has_avatar = true;
            v.model.set_row_data(row, data);
        }
    }
}

fn attachments_label(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => "Приложена 1 картинка".into(),
        n => format!("Приложено картинок: {n}"),
    }
}

/// Перестраивает строки и состояние панели из ядра.
fn push(app: &mut App) {
    let viewer = viewer(app);
    let now = now_secs();
    let logged_in = app.core.user_id.is_some();
    let Some(v) = &mut app.comments else { return };
    let section = &v.section;
    let editing = section.editor().map(|(id, _)| id);
    let rows = section.thread().rows(COLLAPSE_AT);
    let mut ids = Vec::with_capacity(rows.len());
    let mut texts = Vec::with_capacity(rows.len());
    let mut avatars = Vec::with_capacity(rows.len());
    let mut data = Vec::with_capacity(rows.len());
    for r in &rows {
        let c = r.comment;
        let doc = RichDoc::new(&r.text, v.site);
        doc.load_images(&mut app.images);
        let avatar = c
            .user
            .as_ref()
            .and_then(|u| u.avatar.as_ref())
            .and_then(|a| a.url.clone())
            .filter(|u| u.starts_with("http"))
            .map(|url| ImageReq::Url { site: v.site, url });
        let mut row = CommentRow {
            author: c.user.as_ref().map(|u| u.username.clone()).unwrap_or_default().into(),
            avatar: Image::default(),
            has_avatar: false,
            date: comment_date(c, now).into(),
            text: doc.rc(),
            depth: r.depth as i32,
            hidden: r.hidden as i32,
            can_collapse: r.hidden == 0 && section.thread().reply_count(c.id) > 0,
            up: c.votes.up as i32,
            down: c.votes.down as i32,
            my_vote: match c.votes.user {
                Some(Vote::Up) => 1,
                Some(Vote::Down) => -1,
                None => 0,
            },
            sticky: section.thread().sticky.iter().any(|s| s.id == c.id),
            can_edit: section.can_edit(c.id, viewer, now),
            can_delete: section.can_delete(c.id, viewer),
            busy: section.is_busy(c.id),
            editing: editing == Some(c.id),
        };
        if let Some(req) = &avatar
            && let Some(picture) = app.images.request(req)
        {
            row.avatar = picture.image();
            row.has_avatar = true;
        }
        avatars.push(avatar.map(|r| r.key()));
        ids.push(c.id);
        texts.push(doc);
        data.push(row);
    }
    v.model.set_vec(data);
    v.ids = ids;
    v.texts = texts;
    v.avatars = avatars;

    let s = app.ui.global::<CommentsState>();
    s.set_rows(ModelRc::from(v.model.clone()));
    s.set_sort(
        SORTS
            .iter()
            .position(|(sort, _)| *sort == section.thread().sort)
            .unwrap_or(0) as i32,
    );
    let sticky_loading = section.sticky().is_loading();
    s.set_loading(section.is_loading_comments() || sticky_loading);
    s.set_error(v.error.clone().unwrap_or_default().into());
    s.set_has_more(section.thread().next_page.is_some());
    s.set_logged_in(logged_in);
    let composer = section.composer();
    s.set_reply_to(
        composer
            .reply_to
            .as_ref()
            .map(|c| format!("@{}", c.user.as_ref().map(|u| u.username.as_str()).unwrap_or("…")))
            .unwrap_or_default()
            .into(),
    );
    s.set_attachments(attachments_label(composer.form.images.len()).into());
    s.set_sending(section.is_sending());
    s.set_uploading(section.is_uploading(None));
    s.set_lost(section.is_lost());
    s.set_edit_attachments(
        section
            .editor()
            .map(|(_, f)| attachments_label(f.images.len()))
            .unwrap_or_default()
            .into(),
    );
    match section.subscription().filter(|_| logged_in) {
        Some(sub) => {
            s.set_can_subscribe(sub.get().is_some() && !section.is_toggling());
            s.set_subscribed(sub.get().is_some_and(|n| n.notify));
        }
        None => s.set_can_subscribe(false),
    }
    let row_of = |id: Option<u64>| {
        id.and_then(|id| v.ids.iter().position(|&x| x == id))
            .map_or(-1, |i| i as i32)
    };
    s.set_confirm_delete(row_of(v.confirm_delete));
    s.set_report_row(row_of(v.report_for));
    s.set_report_reasons(strings(
        section
            .report_reasons
            .get()
            .map(|r| {
                r.iter()
                    .map(|t| {
                        if t.label.is_empty() {
                            t.name.clone()
                        } else {
                            t.label.clone()
                        }
                    })
                    .collect()
            })
            .unwrap_or_else(Vec::<String>::new),
    ));
}

fn comment_date(c: &Comment, now: u64) -> String {
    let Some(at) = c.created_at.as_deref() else {
        return String::new();
    };
    ago(at, now)
}
