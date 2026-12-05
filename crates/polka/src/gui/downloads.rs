//! Очередь загрузок: главы манги и ранобэ, серии аниме.

use std::collections::HashMap;

use libsocial::Site;
use polka_core::db::{DownloadRow, DownloadState};
use polka_core::downloads::DownloadEvent;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{App, AppWindow, DownloadLine, DownloadsState, Nav, app_do};

#[derive(Default)]
pub struct Downloads {
    rows: Vec<DownloadRow>,
    /// Строки, которые сейчас видны в разметке, по порядку.
    shown: Vec<usize>,
    /// Названия тайтлов по (сайт, slug).
    names: HashMap<(Site, String), String>,
    show_done: bool,
    /// Очередь сейчас выполняет другой процесс Полки.
    elsewhere: bool,
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<DownloadsState>();
    s.on_pause(|i| act(i, |app, r| app.core.downloader.pause(r.site, &r.slug, &r.item)));
    s.on_resume(|i| act(i, |app, r| app.core.downloader.resume(r.site, &r.slug, &r.item)));
    s.on_remove(|i| act(i, |app, r| app.core.downloader.remove(r.site, &r.slug, &r.item)));
    s.on_toggle_done(|| {
        app_do(|app| {
            app.downloads.show_done = !app.downloads.show_done;
            push(app);
        })
    });
    s.on_retry_failed(|| {
        app_do(|app| {
            let result = app
                .downloads
                .rows
                .iter()
                .filter(|r| r.state == DownloadState::Failed)
                .try_for_each(|r| app.core.downloader.resume(r.site, &r.slug, &r.item));
            finish(app, result);
        })
    });
    s.on_open_folder(|| {
        app_do(|app| {
            let root = app.core.library.root().to_path_buf();
            if let Err(e) = std::fs::create_dir_all(&root).and_then(|()| open::that_detached(&root)) {
                app.toast(format!("Не открылась папка {}: {e}", root.display()));
            }
        })
    });
}

/// Действие над строкой, которую пользователь видит под номером `i`.
fn act(i: i32, f: impl Fn(&App, &DownloadRow) -> anyhow::Result<()> + 'static) {
    app_do(move |app| {
        let Some(row) = app
            .downloads
            .shown
            .get(i as usize)
            .and_then(|&n| app.downloads.rows.get(n))
            .cloned()
        else {
            return;
        };
        let result = f(app, &row);
        finish(app, result);
    });
}

fn finish(app: &mut App, result: anyhow::Result<()>) {
    reload(app);
    if let Err(e) = result {
        app.toast(format!("Не получилось: {e:#}"));
    }
}

/// Перечитывает очередь из базы.
pub fn reload(app: &mut App) {
    let d = &mut app.downloads;
    d.rows = app.core.db.downloads().unwrap_or_default();
    d.elsewhere = !app.core.downloader.is_active();
    for r in &d.rows {
        let key = (r.site, r.slug.clone());
        if !d.names.contains_key(&key)
            && let Ok(Some(t)) = app.core.db.title(r.site, &r.slug)
        {
            d.names.insert(key, t.name);
        }
    }
    push(app);
}

pub fn on_event(app: &mut App, e: &DownloadEvent) {
    match app
        .downloads
        .rows
        .iter_mut()
        .find(|r| r.site == e.site && r.slug == e.slug && r.item == e.item)
    {
        Some(_) if e.removed => reload(app),
        Some(row) if e.total > 0 || e.state != DownloadState::Running => {
            row.state = e.state;
            if e.total > 0 {
                row.done = e.done;
                row.total = e.total;
            }
            row.error = e.error.clone();
            push(app);
        }
        Some(_) => {}
        // Новое задание: проще перечитать список.
        None => reload(app),
    }
}

fn push(app: &mut App) {
    let d = &mut app.downloads;
    let active = d.rows.iter().filter(|r| r.state != DownloadState::Done).count();
    let done = d.rows.len() - active;
    let failed = d.rows.iter().filter(|r| r.state == DownloadState::Failed).count();
    d.shown = (0..d.rows.len())
        .filter(|&i| d.show_done || d.rows[i].state != DownloadState::Done)
        .collect();
    let lines: Vec<DownloadLine> = d.shown.iter().map(|&i| line(&d.rows[i], &d.names)).collect();
    let s = app.ui.global::<DownloadsState>();
    s.set_rows(ModelRc::new(VecModel::from(lines)));
    s.set_summary(
        if active > 0 {
            format!("В работе: {active}")
        } else {
            "Всё скачано".to_string()
        }
        .into(),
    );
    s.set_show_done(d.show_done);
    s.set_done_count(done as i32);
    s.set_failed_count(failed as i32);
    s.set_elsewhere(d.elsewhere && active > 0);
    let running = d
        .rows
        .iter()
        .filter(|r| matches!(r.state, DownloadState::Running | DownloadState::Queued))
        .count();
    let badge = if running > 0 {
        running.to_string().into()
    } else {
        Default::default()
    };
    app.ui.global::<Nav>().set_downloads_active(badge);
}

fn line(r: &DownloadRow, names: &HashMap<(Site, String), String>) -> DownloadLine {
    let name = names
        .get(&(r.site, r.slug.clone()))
        .map(String::as_str)
        .unwrap_or(&r.slug);
    let video = r.item.starts_with('e');
    let progress = if r.total > 0 {
        r.done as f32 / r.total as f32
    } else if r.state == DownloadState::Done {
        1.0
    } else {
        0.0
    };
    let amount = match r.total {
        0 => String::new(),
        t if video => format!("{} / {} МБ", r.done >> 20, t >> 20),
        // У ранобэ счёт идёт по иллюстрациям: текст приходит одним запросом.
        t if r.site.is_ranobe() => format!("{} / {} илл.", r.done, t),
        t => format!("{} / {} стр.", r.done, t),
    };
    let state = match r.state {
        DownloadState::Queued => "в очереди",
        DownloadState::Running => "качается",
        DownloadState::Paused => "пауза",
        DownloadState::Done => "готово",
        DownloadState::Failed => "ошибка",
    };
    DownloadLine {
        name: format!("{name} – {}", r.label).into(),
        status: match &r.error {
            Some(e) => format!("{state}: {e}"),
            None => format!("{state} {amount}").trim().to_string(),
        }
        .into(),
        progress,
        failed: r.error.is_some() || r.state == DownloadState::Failed,
        can_pause: matches!(r.state, DownloadState::Running | DownloadState::Queued),
        can_resume: matches!(r.state, DownloadState::Paused | DownloadState::Failed),
    }
}
