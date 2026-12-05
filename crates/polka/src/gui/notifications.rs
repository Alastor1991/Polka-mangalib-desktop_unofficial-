//! Лента и настройки уведомлений. Счётчики принадлежат ядру и живут дольше экрана.

use std::collections::HashMap;

use futures::StreamExt;
use libsocial::Site;
use libsocial::comments::Target;
use libsocial::notifications::{Notification, NotificationEvent, NotificationTab, ReadFilter};
use libsocial::rich::{Block, Doc, Inline, web_link};
use libsocial::users::{NotificationSettings, UserImage};
use polka_core::config::Config;
use polka_core::inbox::{InboxEvent, NotificationList};
use polka_core::paging::Section;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, ModelRc, VecModel};
use tokio::sync::broadcast::error::RecvError;

use super::images::ImageReq;
use super::models::{self, ListStatus, RowList};
use super::{
    App, AppWindow, NotificationsState, RowData, Screen, ToggleLine, app_do, comments, docview, human_error, spawn,
};

pub(super) struct View {
    list: NotificationList,
    rows: RowList,
    error: Option<String>,
    marking: bool,
    preferences: bool,
    settings: Section<NotificationSettings>,
    dirty: bool,
    saving: bool,
    // Не применять ответ к другому входу, даже если пользователь снова тот же.
    account: u64,
}

impl Default for View {
    fn default() -> Self {
        Self {
            list: NotificationList::new(Default::default()),
            rows: RowList::default(),
            error: None,
            marking: false,
            preferences: false,
            settings: Section::new(),
            dirty: false,
            saving: false,
            account: 0,
        }
    }
}

pub(super) fn wire(ui: &AppWindow) {
    let s = ui.global::<NotificationsState>();
    s.set_tabs(models::strings(NotificationTab::ALL.map(NotificationTab::label)));
    s.on_choose(|index, unread| {
        app_do(move |app| {
            let Some(&tab) = NotificationTab::ALL.get(index as usize) else {
                return;
            };
            let read = if unread { ReadFilter::Unread } else { ReadFilter::All };
            let old = app.notifications.list.query();
            if old.tab != tab || old.read != read {
                app.notifications
                    .list
                    .set_query(libsocial::notifications::NotificationsQuery {
                        tab,
                        read,
                        ..old.clone()
                    });
                start_list(app);
            }
        })
    });
    s.on_more(|| app_do(load));
    s.on_open(|i| app_do(move |app| open(app, i as usize)));
    s.on_mark_all(|| app_do(mark_all));
    s.on_preferences_chosen(|on| {
        app_do(move |app| {
            app.notifications.preferences = on;
            app.ui.global::<NotificationsState>().set_preferences(on);
            if on {
                load_settings(app);
            }
        })
    });
    s.on_retry_settings(|| app_do(load_settings));
    s.on_toggle(|index, checked| {
        app_do(move |app| {
            let view = &mut app.notifications;
            if !view.saving
                && let (Some(setting), Some(option)) = (view.settings.get_mut(), OPTIONS.get(index as usize))
            {
                *(option.field)(setting) = checked ^ option.inverse;
                view.dirty = true;
                push_settings(app);
            }
        })
    });
    s.on_select_age(|i| {
        app_do(move |app| {
            let view = &mut app.notifications;
            if !view.saving
                && let Some(s) = view.settings.get_mut()
                && let Some(&age) = AGES.get(i as usize)
            {
                s.disable_old_comments_notif = age;
                view.dirty = true;
                push_settings(app);
            }
        })
    });
    s.on_save(|| app_do(save_settings));
    s.on_set_desktop(|on| {
        app_do(move |app| {
            match Config::load_file().and_then(|mut c| {
                c.desktop_notifications = on;
                c.save()
            }) {
                Ok(()) => app.core.config.desktop_notifications = on,
                Err(e) => app.toast(format!("Не удалось сохранить настройку: {}", human_error(&e))),
            }
            app.ui
                .global::<NotificationsState>()
                .set_desktop(app.core.config.desktop_notifications);
        })
    });
}

pub(super) fn account_changed(app: &mut App) {
    app.notifications = View {
        account: app.notifications.account + 1,
        ..View::default()
    };
    push_counts(app);
    push_settings(app);
    push(app);
    if app.section == Screen::Notifications {
        app.go(if app.me.is_some() {
            Screen::Notifications
        } else {
            Screen::Home
        });
    } else if app.me.is_some() && std::mem::take(&mut app.dev_notifications) {
        app.go(Screen::Notifications);
    }
}

pub(super) fn leave(app: &mut App) {
    if app.section == Screen::Notifications {
        app.notifications.list.reload();
        app.notifications.rows.clear();
        if app.notifications.settings.is_loading() {
            app.notifications.settings.reset();
        }
    }
}

pub(super) fn show(app: &mut App) {
    app.notifications.preferences = false;
    app.notifications.list.reload();
    start_list(app);
}

fn start_list(app: &mut App) {
    app.notifications.rows.clear();
    app.notifications.error = None;
    load(app);
}

fn load(app: &mut App) {
    if app.me.is_none() || app.section != Screen::Notifications {
        return;
    }
    let v = &mut app.notifications;
    let Some(req) = v.list.next_request() else { return };
    let ticket = req.ticket();
    v.error = None;
    push(app);
    let client = app.core.client.clone();
    spawn(async move { req.run(&client).await }, move |app, result| {
        let v = &mut app.notifications;
        let start = v.rows.count();
        match v.list.apply(ticket, result) {
            Ok(_) => {
                let now = libsocial::auth::now_secs();
                for n in &v.list.items()[start..] {
                    let (row, image) = display(n, v.list.is_unread(n) == Some(true), now);
                    v.rows.push(&mut app.images, row, image);
                }
            }
            Err(e) => v.error = Some(human_error(&e)),
        }
        push(app);
    });
}

fn display(n: &Notification, unread: bool, now: u64) -> (RowData, Option<ImageReq>) {
    let site = n.site().unwrap_or(Site::MangaLib);
    let cover = ["/media/cover/thumbnail", "/media/cover/default"]
        .iter()
        .find_map(|path| n.data.pointer(path)?.as_str().filter(|url| !url.is_empty()));
    let image = cover.map(|url| (2, url.to_owned())).or_else(|| {
        let avatar: UserImage = serde_json::from_value(n.data.pointer("/user/avatar")?.clone()).ok()?;
        if avatar.is_placeholder() {
            return None;
        }
        avatar.url.filter(|url| !url.is_empty()).map(|url| (1, url))
    });
    let line = |doc: Doc| doc.plain_text().split_whitespace().collect::<Vec<_>>().join(" ");
    let text = line(n.text());
    let mut title = if text.is_empty() {
        "Уведомление".into()
    } else {
        text.clone()
    };
    let mut sub = String::new();
    let badge = match n.event() {
        NotificationEvent::Chapter(c) => {
            if let Some(media) = c.media {
                let name = media.display_name().trim();
                if !name.is_empty() {
                    title = name.into();
                    sub = text;
                }
            }
            if let Some(ch) = c.chapter {
                let mut parts = Vec::new();
                if !ch.volume.is_empty() {
                    parts.push(format!("Том {}", ch.volume));
                }
                if !ch.number.is_empty() {
                    parts.push(format!("Глава {}", ch.number));
                }
                if let Some(name) = ch.name.filter(|s| !s.trim().is_empty()) {
                    parts.push(name);
                }
                if !parts.is_empty() {
                    sub = parts.join(" · ");
                }
            }
            "Глава"
        }
        NotificationEvent::Comment(c) => {
            let reply = n.kind == "comment";
            if reply && let Some(user) = c.user.filter(|u| !u.username.trim().is_empty()) {
                title = format!("{} ответил вам", user.username);
                sub = text;
            }
            if let Some(html) = n.data.pointer("/comment/comment").and_then(|v| v.as_str()) {
                let excerpt = line(Doc::from_html(html));
                if !excerpt.is_empty() {
                    sub = excerpt;
                }
            }
            if reply { "Ответ" } else { "Комментарий" }
        }
        NotificationEvent::PlayerCreated(_) => "Озвучка",
        NotificationEvent::Forum { .. } => "Форум",
        NotificationEvent::Message { .. } => "Сообщение",
        NotificationEvent::Friend { .. } => "Друзья",
        NotificationEvent::Card { .. } => "Карта",
        NotificationEvent::Moderation { .. } => "Модерация",
        NotificationEvent::TeamInvite => "Команда",
        NotificationEvent::Admin { .. } => "Администрация",
        NotificationEvent::Premium { .. } => "Подписка",
        NotificationEvent::Other { .. } => "Другое",
    };
    let row = RowData {
        title: title.into(),
        sub: sub.into(),
        badge: badge.into(),
        meta: n
            .created_at
            .as_deref()
            .map(|t| models::ago(t, now))
            .unwrap_or_default()
            .into(),
        shape: image.as_ref().map_or(0, |(shape, _)| *shape),
        unread,
        ..Default::default()
    };
    (row, image.map(|(_, url)| ImageReq::Url { site, url }))
}

fn push(app: &App) {
    let v = &app.notifications;
    let s = app.ui.global::<NotificationsState>();
    let q = v.list.query();
    s.set_tab(
        NotificationTab::ALL
            .iter()
            .position(|&t| t == q.tab)
            .unwrap_or_default() as i32,
    );
    s.set_unread_only(q.read == ReadFilter::Unread);
    s.set_marking(v.marking);
    s.set_has_unread_rows(v.list.items().iter().any(|n| v.list.is_unread(n) == Some(true)));
    s.set_preferences(v.preferences);
    s.set_rows(v.rows.rc());
    s.set_state(models::list_state(ListStatus {
        loading: v.list.is_loading(),
        error: v.error.as_deref(),
        has_more: v.list.has_next(),
        empty: v.rows.count() == 0,
        empty_text: if q.read == ReadFilter::Unread {
            "Нет непрочитанных уведомлений"
        } else {
            "Уведомлений пока нет"
        },
    }));
}

pub(super) fn image_ready(app: &App, key: &str, image: &Image) {
    app.notifications.rows.image_ready(key, image);
}

fn open(app: &mut App, index: usize) {
    let v = &mut app.notifications;
    let Some(n) = v.list.items().get(index).cloned() else {
        return;
    };
    if v.marking || app.me.is_none() {
        return;
    }
    if v.list.is_unread(&n) != Some(false) {
        let id = n.id;
        let known = v.list.mark_read(id);
        v.rows.update(index, |r| r.unread = false);
        v.marking = true;
        let account = v.account;
        let client = app.core.client.clone();
        spawn(
            async move { client.mark_notification_read(id).await },
            move |app, result| {
                let v = &mut app.notifications;
                if v.account != account {
                    return;
                }
                v.marking = false;
                match result {
                    Ok(()) => {
                        if let Some(n) = known {
                            app.core.inbox.note_read(&n);
                        } else {
                            app.core.inbox.refresh();
                        }
                        if v.list.query().read == ReadFilter::Unread || v.list.is_loading() {
                            // Отметка меняет границы страниц и может обогнать запрос ленты.
                            v.list.reload();
                            start_list(app);
                        } else if let Some(i) = v.list.items().iter().position(|n| n.id == id) {
                            v.list.mark_read(id);
                            v.rows.update(i, |r| r.unread = false);
                        }
                    }
                    Err(e) => {
                        v.list.unmark_read(id);
                        if let Some((i, n)) = v.list.items().iter().enumerate().find(|(_, n)| n.id == id) {
                            v.rows.update(i, |r| r.unread = v.list.is_unread(n) == Some(true));
                        }
                        app.toast(format!("Не удалось отметить уведомление: {}", human_error(&e)));
                    }
                }
                push(app);
            },
        );
    }
    push(app);
    match destination(&n) {
        Some(Destination::Link(url)) => app.open_link(&url),
        Some(Destination::Comment(target, id)) => {
            comments::open_thread(app, n.site().unwrap_or(Site::MangaLib), target, id)
        }
        None => {
            let site = n.site().unwrap_or(Site::MangaLib);
            let serial = docview::open_loading(app, site, "Уведомление", None);
            let mut doc = n.text();
            if doc.blocks.is_empty() {
                doc = libsocial::rich::Doc::from_plain("Сайт не передал текст уведомления.");
            }
            let date = n.created_at.as_deref().map(models::short_date).unwrap_or_default();
            docview::show(app, serial, "Уведомление", &date, &doc, None);
        }
    }
}

fn mark_all(app: &mut App) {
    let v = &mut app.notifications;
    if v.marking || app.me.is_none() {
        return;
    }
    let account = v.account;
    let tab = v.list.query().tab;
    v.marking = true;
    push(app);
    let client = app.core.client.clone();
    spawn(
        async move { client.mark_notifications_read(tab).await },
        move |app, result| {
            let v = &mut app.notifications;
            if v.account != account {
                return;
            }
            v.marking = false;
            match result {
                Ok(()) => {
                    app.core.inbox.note_all_read(tab);
                    if tab == NotificationTab::All || tab == v.list.query().tab {
                        if v.list.query().read == ReadFilter::Unread || v.list.is_loading() {
                            v.list.reload();
                            start_list(app);
                        } else {
                            v.list.mark_all_read();
                            for i in 0..v.rows.count() {
                                v.rows.update(i, |r| r.unread = false);
                            }
                        }
                    } else if v.list.query().tab == NotificationTab::All {
                        v.list.reload();
                        start_list(app);
                    }
                    app.toast("Уведомления отмечены прочитанными");
                }
                Err(e) => app.toast(format!("Не удалось отметить уведомления: {}", human_error(&e))),
            }
            push(app);
        },
    );
}

#[derive(Debug, PartialEq, Eq)]
enum Destination {
    Link(String),
    Comment(Target, u64),
}

fn first_link(blocks: &[Block]) -> Option<&str> {
    fn inline(items: &[Inline]) -> Option<&str> {
        items.iter().find_map(|item| match item {
            Inline::Text { marks, .. } => marks.link.as_deref(),
            Inline::Spoiler { content, .. } => inline(content),
            _ => None,
        })
    }
    blocks.iter().find_map(|block| match block {
        Block::Paragraph(items) | Block::Heading { content: items, .. } => inline(items),
        Block::Quote(blocks) | Block::Spoiler { blocks, .. } => first_link(blocks),
        Block::List { items, .. } => items.iter().find_map(|b| first_link(b)),
        Block::TitleCard { href, .. } => Some(href.as_str()),
        _ => None,
    })
}

fn destination(n: &Notification) -> Option<Destination> {
    let site = n.site().unwrap_or(Site::MangaLib);
    let base = libsocial::mirrors::web(site)[0];
    let link = |href: &str| web_link(base, href).map(Destination::Link);
    if let Some(url) = n.data.get("link").and_then(|v| v.as_str()).and_then(link) {
        return Some(url);
    }
    let event = n.event();
    if let NotificationEvent::Comment(c) = &event
        && let Some(c) = &c.comment
        && let Some(target) = c
            .relation_id
            .and_then(|id| Target::from_relation(&c.relation_type, id, c.post_page))
    {
        return Some(Destination::Comment(target, c.id));
    }
    let from_text = first_link(&n.text().blocks).and_then(link);
    match event {
        NotificationEvent::Chapter(c) => c.media.as_ref().and_then(|media| {
            if media.slug_url.is_empty() {
                return None;
            }
            if !c.opens_title()
                && let Some(ch) = &c.chapter
                && !ch.volume.is_empty()
                && !ch.number.is_empty()
            {
                let branch = ch.branch_id.map(|id| format!("?bid={id}")).unwrap_or_default();
                link(&format!(
                    "/ru/{}/read/v{}/c{}{branch}",
                    media.slug_url, ch.volume, ch.number
                ))
            } else {
                link(&site.title_url(&media.slug_url))
            }
        }),
        NotificationEvent::PlayerCreated(p) => {
            return from_text.or_else(|| {
                p.media
                    .filter(|m| !m.slug_url.is_empty())
                    .and_then(|m| link(&site.title_url(&m.slug_url)))
            });
        }
        NotificationEvent::Friend { notice, .. } => notice.user.and_then(|u| link(&format!("/ru/user/{}", u.id))),
        NotificationEvent::Message { thread_id } => thread_id.and_then(|id| link(&format!("/ru/messages/{id}"))),
        NotificationEvent::Forum { discussion_id, .. } => {
            discussion_id.and_then(|id| link(&format!("/ru/forum/discussion/{id}")))
        }
        _ => None,
    }
    .or(from_text)
}

struct OptionField {
    label: &'static str,
    field: fn(&mut NotificationSettings) -> &mut bool,
    inverse: bool,
}

const fn option(label: &'static str, field: fn(&mut NotificationSettings) -> &mut bool, inverse: bool) -> OptionField {
    OptionField { label, field, inverse }
}

const OPTIONS: &[OptionField] = &[
    option("Новые тайтлы", |s| &mut s.manga, false),
    option("Заявки в друзья", |s| &mut s.disable_friends_notif, true),
    option(
        "Завершение тайтлов из моих списков",
        |s| &mut s.media_status_finished,
        false,
    ),
    option(
        "Главы в раннем доступе",
        |s| &mut s.disable_chapter_early_access_notif,
        true,
    ),
    option("Новые карточки", |s| &mut s.disable_card_drop_notif, true),
    option("Уведомления об аниме", |s| &mut s.notify_anime, false),
    option("В браузере о главах", |s| &mut s.push_chapter, false),
    option("В браузере об ответах", |s| &mut s.push_comments, false),
    option("В браузере о сериях", |s| &mut s.push_episode, false),
    option("В браузере о форуме", |s| &mut s.push_forum, false),
    option("В браузере о личных сообщениях", |s| &mut s.push_messages, false),
];
const AGES: [Option<u32>; 6] = [None, Some(7), Some(14), Some(30), Some(180), Some(360)];

fn push_settings(app: &mut App) {
    let v = &mut app.notifications;
    let ui = app.ui.global::<NotificationsState>();
    ui.set_desktop(app.core.config.desktop_notifications);
    ui.set_dirty(v.dirty);
    ui.set_saving(v.saving);
    ui.set_loading_settings(v.settings.is_loading());
    ui.set_settings_error(v.settings.error().unwrap_or_default().into());
    let mut rows = Vec::new();
    if let Some(s) = v.settings.get_mut() {
        rows.extend(OPTIONS.iter().map(|opt| ToggleLine {
            label: opt.label.into(),
            on: *(opt.field)(s) ^ opt.inverse,
        }));
        let mut ages = AGES.to_vec();
        let age = ages
            .iter()
            .position(|&a| a == s.disable_old_comments_notif)
            .unwrap_or_else(|| {
                ages.push(s.disable_old_comments_notif);
                ages.len() - 1
            });
        ui.set_ages(models::strings(ages.into_iter().map(|a| {
            a.map_or_else(|| "Показывать все".into(), |days| format!("Старше {days} дней"))
        })));
        ui.set_age(age as i32);
    }
    ui.set_options(ModelRc::new(VecModel::from(rows)));
}

fn load_settings(app: &mut App) {
    let Some(ticket) = app.notifications.settings.start() else {
        return;
    };
    let client = app.core.client.clone();
    push_settings(app);
    spawn(
        async move { client.notification_settings().await },
        move |app, result| {
            app.notifications
                .settings
                .finish(ticket, result.map_err(|e| human_error(&e)));
            push_settings(app);
        },
    );
}

fn save_settings(app: &mut App) {
    let v = &mut app.notifications;
    if !v.dirty || v.saving {
        return;
    }
    let Some(draft) = v.settings.get().cloned() else { return };
    let account = v.account;
    v.saving = true;
    push_settings(app);
    let client = app.core.client.clone();
    spawn(
        async move { client.set_notification_settings(&draft).await },
        move |app, result| {
            let v = &mut app.notifications;
            if v.account != account {
                return;
            }
            v.saving = false;
            match result {
                Ok(()) => {
                    v.dirty = false;
                    app.toast("Настройки уведомлений сохранены");
                }
                Err(e) => app.toast(format!("Не удалось сохранить настройки: {}", human_error(&e))),
            }
            push_settings(app);
        },
    );
}

fn push_counts(app: &App) {
    let ui = app.ui.global::<NotificationsState>();
    let counts = app.core.inbox.unread();
    let badge = |n: u64| if n == 0 { String::new() } else { n.to_string() };
    ui.set_badge(badge(counts.all).into());
    ui.set_messages(badge(app.core.inbox.unread_messages()).into());
    ui.set_counts(models::strings(NotificationTab::ALL.map(|tab| badge(counts.get(tab)))));
}

pub(super) fn listen(app: &App) {
    let mut events = app.core.inbox.subscribe();
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => Some(event),
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => return,
            };
            if slint::invoke_from_event_loop(move || app_do(move |app| on_event(app, event))).is_err() {
                return;
            }
        }
    });
}

pub(super) fn minimized(window: &slint::Window) -> bool {
    window
        .with_winit_window(|w| w.is_minimized())
        .flatten()
        .unwrap_or_else(|| window.is_minimized())
}

fn on_event(app: &mut App, event: Option<InboxEvent>) {
    push_counts(app);
    if matches!(event, Some(InboxEvent::SignedOut)) && app.me.is_some() {
        let client = app.core.client.clone();
        let account = app.notifications.account;
        spawn(async move { client.is_logged_in().await }, move |app, signed_in| {
            if !signed_in && app.notifications.account == account {
                app.set_me(None);
            }
        });
        return;
    }
    if app.me.is_none() || !app.core.config.desktop_notifications || !minimized(app.ui.window()) {
        return;
    }
    let body = match event {
        Some(InboxEvent::Notifications { added, .. }) if added > 0 => format!("Новых уведомлений: {added}"),
        Some(InboxEvent::Messages { fresh, .. }) if !fresh.is_empty() => "Есть новые личные сообщения".into(),
        _ => return,
    };
    let account = app.notifications.account;
    spawn(desktop_notification(body), move |app, result| {
        if app.notifications.account != account {
            return;
        }
        match result {
            Ok(true) => {
                app.ui.window().set_minimized(false);
                app.ui.window().with_winit_window(|w| {
                    w.set_minimized(false);
                    w.focus_window();
                });
            }
            Ok(false) => {}
            Err(e) => eprintln!("Не удалось показать уведомление на рабочем столе: {e}"),
        }
    });
}

/// Подписываемся до вызова Notify, чтобы не пропустить щелчок или закрытие.
async fn desktop_notification(body: String) -> zbus::Result<bool> {
    let bus = zbus::Connection::session().await?;
    let name = "org.freedesktop.Notifications";
    let proxy = zbus::Proxy::new(&bus, name, "/org/freedesktop/Notifications", name).await?;
    let mut events = proxy.receive_all_signals().await?;
    let hints = HashMap::<&str, zbus::zvariant::Value>::new();
    let id: u32 = proxy
        .call(
            "Notify",
            &(
                "Полка",
                0u32,
                "polka",
                "Полка",
                body,
                vec!["default", "Открыть Полку"],
                hints,
                -1i32,
            ),
        )
        .await?;
    while let Some(signal) = events.next().await {
        match signal.header().member().map(|m| m.as_str()) {
            Some("ActionInvoked") => {
                let (clicked, key): (u32, String) = signal.body().deserialize()?;
                if clicked == id && key == "default" {
                    return Ok(true);
                }
            }
            Some("NotificationClosed") => {
                let (closed, _reason): (u32, u32) = signal.body().deserialize()?;
                if closed == id {
                    break;
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn notification_rows_describe_the_fixture_events() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../libsocial/tests/fixtures/account_notifications.json"
        ))
        .unwrap();
        for (i, title, sub, badge) in [
            (0, "Название", "Том 1 · Глава 216 · Название", "Глава"),
            (1, "user2 ответил вам", "Ответ на комментарий", "Ответ"),
            (2, "Заявка в друзья", "", "Друзья"),
            (3, "Уведомление", "", "Другое"),
        ] {
            let n = serde_json::from_value(fixture["data"][i].clone()).unwrap();
            let (row, image) = display(&n, false, 0);
            assert_eq!(image.is_some(), i == 0);
            assert_eq!(row.shape, if i == 0 { 2 } else { 0 });
            assert_eq!(
                (row.title.as_str(), row.sub.as_str(), row.badge.as_str()),
                (title, sub, badge)
            );
        }
    }

    #[test]
    fn notification_preserves_uploaded_avatar() {
        let n = serde_json::from_value(json!({"id": 8, "type": "comment",
            "data": {"user": {"avatar": {"filename": "portrait.png", "url": "https://example.org/portrait.png"}}}
        }))
        .unwrap();
        let (row, image) = display(&n, true, 0);
        assert_eq!(row.shape, 1);
        assert!(matches!(image, Some(ImageReq::Url { url, .. }) if url == "https://example.org/portrait.png"));
    }

    #[test]
    fn notification_time_changes_at_day_and_week_boundaries() {
        let now = 8 * 86400;
        for (created, expected) in [
            (Some("1970-01-08T22:00:00Z"), "2 ч назад"),
            (Some("1970-01-08T00:00:00Z"), "вчера"),
            (Some("1970-01-02T00:00:01Z"), "6 дн. назад"),
            (Some("1970-01-02T00:00:00Z"), "02.01.1970"),
            (None, ""),
        ] {
            let n = serde_json::from_value(json!({"id": 1, "created_at": created})).unwrap();
            assert_eq!(display(&n, false, now).0.meta, expected);
        }
    }

    #[test]
    fn reply_shows_comment_text_when_supplied() {
        let n = serde_json::from_value(json!({"id": 8, "type": "comment",
            "content": "Ответ на комментарий",
            "data": {"user": {"username": "Лена"}, "comment": {"comment": "<p>А где<br>продолжение?</p>"}}
        }))
        .unwrap();
        let (row, _) = display(&n, true, 0);
        assert_eq!(row.title, "Лена ответил вам");
        assert_eq!(row.sub, "А где продолжение?");
    }

    #[test]
    fn comment_opens_its_thread_and_page() {
        let n = serde_json::from_value(json!({"id": 13, "type": "comment", "data": {
            "comment": {"id": 22, "relation_type": "chapter", "relation_id": 41, "post_page": 2}
        }}))
        .unwrap();
        assert_eq!(
            destination(&n),
            Some(Destination::Comment(
                Target::Chapter {
                    chapter_id: 41,
                    page: Some(2)
                },
                22
            ))
        );
    }

    #[test]
    fn unknown_notification_uses_link_from_text_on_its_site() {
        let n = serde_json::from_value(json!({"id": 1, "data": {"site_id": 3},
            "content":{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Книга",
                "marks":[{"type":"link","attrs":{"href":"/ru/book/5--x"}}]}]}]}}))
        .unwrap();
        assert_eq!(
            destination(&n),
            Some(Destination::Link(Site::RanobeLib.title_url("5--x")))
        );
    }
}
