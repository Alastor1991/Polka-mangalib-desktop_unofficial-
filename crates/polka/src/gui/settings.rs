//! Настройки и вход.

use libsocial::models::Me;
use polka_core::Core;
use polka_core::config::{Config, Look};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::models::strings;
use super::{App, AppWindow, SettingsState, Theme, app_do, spawn};

const SERVERS: [(&str, &str); 4] = [
    ("compress", "Сжатый (быстрее)"),
    ("main", "Основной"),
    ("secondary", "Запасной"),
    ("download", "Для скачивания"),
];
const QUALITIES: [u64; 5] = [360, 480, 720, 1080, 2160];
const CONCURRENCY: [usize; 6] = [1, 2, 3, 4, 6, 8];
/// Что mpv умеет пропускать сам: ключ разметки команды и подпись.
const SKIPS: [(&str, &str); 5] = [
    ("opening", "Опенинг"),
    ("ending", "Эндинг"),
    ("ost", "Вставки с музыкой"),
    ("compilation", "Нарезки"),
    ("splashScreen", "Заставки"),
];

/// Черновик настроек: правки копятся до «Сохранить».
pub struct Settings {
    server: String,
    quality: u64,
    concurrency: usize,
    skip: Vec<String>,
    busy: bool,
    dirty: bool,
}

impl Settings {
    pub fn new(core: &Core) -> Settings {
        Settings {
            server: core.config.image_server.clone(),
            quality: core.config.max_quality,
            concurrency: core.config.download_concurrency,
            skip: core.config.auto_skip.clone(),
            busy: false,
            dirty: false,
        }
    }
}

pub fn wire(ui: &AppWindow) {
    let s = ui.global::<SettingsState>();
    s.set_servers(strings(SERVERS.iter().map(|(_, label)| *label)));
    s.set_qualities(strings(QUALITIES.iter().map(|q| format!("{q}p"))));
    s.set_concurrency_options(strings(CONCURRENCY.iter().map(|c| c.to_string())));
    s.set_skip_options(strings(SKIPS.iter().map(|(_, label)| *label)));
    s.set_version(env!("CARGO_PKG_VERSION").into());

    s.on_login(|| app_do(login));
    s.on_logout(|| app_do(logout));
    s.on_changed(|| app_do(|app| touch(app, |_| {})));
    s.on_server_chosen(|i| {
        app_do(move |app| {
            let Some((key, _)) = SERVERS.get(i as usize) else {
                return;
            };
            touch(app, |s| s.server = key.to_string());
        })
    });
    s.on_quality_chosen(|i| {
        app_do(move |app| {
            let Some(&q) = QUALITIES.get(i as usize) else { return };
            touch(app, |s| s.quality = q);
        })
    });
    s.on_concurrency_chosen(|i| {
        app_do(move |app| {
            let Some(&c) = CONCURRENCY.get(i as usize) else { return };
            touch(app, |s| s.concurrency = c);
        })
    });
    s.on_skip_toggled(|i, on| {
        app_do(move |app| {
            let Some((key, _)) = SKIPS.get(i as usize) else { return };
            app.ui.global::<SettingsState>().get_skip().set_row_data(i as usize, on);
            touch(app, |s| {
                s.skip.retain(|k| k != key);
                if on {
                    s.skip.push(key.to_string());
                }
            });
        })
    });
    s.on_look_chosen(|index| {
        let look = match index {
            0 => Look::Expressive,
            1 => Look::Screentone,
            2 => Look::Site,
            _ => return,
        };
        app_do(move |app| {
            app.ui.global::<Theme>().set_look(look.into());
            app.refresh_avatar();
            save_appearance(app, |config| config.look = look);
        });
    });
    s.on_theme_toggled(|dark| app_do(move |app| set_theme(app, dark)));
    s.on_save(|| app_do(save));
    s.on_open_library(|| {
        app_do(|app| {
            let root = app.core.library.root().to_path_buf();
            if let Err(e) = std::fs::create_dir_all(&root).and_then(|()| open::that_detached(&root)) {
                app.toast(format!("Не открылась папка {}: {e}", root.display()));
            }
        })
    });
}

fn touch(app: &mut App, f: impl FnOnce(&mut Settings)) {
    f(&mut app.settings);
    app.settings.dirty = true;
    app.ui.global::<SettingsState>().set_dirty(true);
}

/// Кладёт настройки в разметку. Поля ввода заполняются из файла настроек, а не из
/// рабочих: в рабочих могут быть значения из `POLKA_INTERFACE` и `POLKA_PROXY`.
pub fn show(app: &mut App) {
    let s = app.ui.global::<SettingsState>();
    let core = &app.core;
    let set = &app.settings;
    match &app.me {
        Some(me) => {
            s.set_logged_in(true);
            s.set_account(format!("Вход выполнен: {} (id {})", me.username, me.id).into());
        }
        None => {
            s.set_logged_in(false);
            s.set_account("Вход не выполнен: без него недоступны 18+ разделы, закладки и видео AnimeLib.".into());
        }
    }
    s.set_token_store(core.store.describe().into());
    s.set_login_busy(set.busy);
    if !set.dirty {
        let file = Config::load_file().unwrap_or_else(|_| core.config.clone());
        s.set_interface(file.interface.unwrap_or_default().into());
        s.set_proxy(file.proxy.unwrap_or_default().into());
        s.set_cache_limit(core.config.cache_limit_mb.to_string().into());
    }
    s.set_server(SERVERS.iter().position(|(k, _)| *k == set.server).unwrap_or(0) as i32);
    s.set_quality(QUALITIES.iter().position(|q| *q == set.quality).unwrap_or(3) as i32);
    s.set_concurrency(CONCURRENCY.iter().position(|c| *c == set.concurrency).unwrap_or(3) as i32);
    let skip: Vec<bool> = SKIPS.iter().map(|(k, _)| set.skip.iter().any(|s| s == k)).collect();
    s.set_skip(ModelRc::new(VecModel::from(skip)));
    s.set_api_base(core.client.api_base().to_string().into());
    s.set_library_path(core.library.root().display().to_string().into());
    s.set_dirty(set.dirty);
}

fn save(app: &mut App) {
    let s = app.ui.global::<SettingsState>();
    let cache_limit = match s.get_cache_limit().trim().parse::<u64>() {
        Ok(v) if v >= 50 => v,
        _ => {
            app.toast("Кэш картинок: нужно целое число мегабайт, не меньше 50");
            return;
        }
    };
    let mut config = match Config::load_file() {
        Ok(c) => c,
        Err(e) => {
            app.toast(format!("Не сохранилось: {e:#}"));
            return;
        }
    };
    let set = &app.settings;
    config.interface = Some(s.get_interface().trim().to_string()).filter(|v| !v.is_empty());
    config.proxy = Some(s.get_proxy().trim().to_string()).filter(|v| !v.is_empty());
    config.image_server = set.server.clone();
    config.max_quality = set.quality;
    config.download_concurrency = set.concurrency;
    config.cache_limit_mb = cache_limit;
    config.auto_skip = SKIPS
        .iter()
        .map(|(k, _)| k.to_string())
        .filter(|k| set.skip.contains(k))
        .collect();
    if let Err(e) = config.save() {
        app.toast(format!("Не сохранилось: {e:#}"));
        return;
    }
    let network = config.interface != app.core.config.interface || config.proxy != app.core.config.proxy;
    let restart = network
        || config.image_server != app.core.config.image_server
        || config.download_concurrency != app.core.config.download_concurrency;
    // Качество видео и пропуски mpv читаются при каждом запуске плеера.
    app.core.config.max_quality = config.max_quality;
    app.core.config.auto_skip = config.auto_skip.clone();
    app.core.config.cache_limit_mb = config.cache_limit_mb;
    app.settings.dirty = false;
    show(app);
    app.toast(if restart {
        "Сохранено. Сеть, сервер картинок и параллельность загрузок заработают после перезапуска."
    } else {
        "Сохранено."
    });
}

/// Тема меняется сразу и сразу записывается: ждать «Сохранить» тут странно.
fn set_theme(app: &mut App, dark: bool) {
    app.ui.global::<Theme>().set_dark(dark);
    app.set_theme_seed(app.theme_seed);
    save_appearance(app, |config| config.dark_theme = dark);
}

fn save_appearance(app: &mut App, change: impl Fn(&mut Config)) {
    change(&mut app.core.config);
    let result = Config::load_file().and_then(|mut config| {
        change(&mut config);
        config.save()
    });
    if let Err(e) = result {
        app.toast(format!("Тема не запомнилась: {e:#}"));
    }
}

fn logout(app: &mut App) {
    let client = app.core.client.clone();
    spawn(async move { client.logout().await }, |app, _| {
        app.set_me(None);
        app.toast("Вы вышли из аккаунта");
    });
}

fn login(app: &mut App) {
    if app.settings.busy {
        return;
    }
    app.settings.busy = true;
    show(app);
    let client = app.core.client.clone();
    let store = app.core.store.clone();
    spawn(login_window(client, store), |app, result| {
        app.settings.busy = false;
        match result {
            Ok(Some(me)) => {
                let name = me.username.clone();
                app.set_me(Some(me));
                app.toast(format!("Вы вошли как {name}"));
            }
            Ok(None) => {
                show(app);
                app.toast("Вход отменён");
            }
            Err(e) => {
                show(app);
                app.toast(format!("Вход не удался: {e}"));
            }
        }
    });
}

/// Вход в отдельном процессе: окну WebKitGTK нужен свой главный поток с GTK, а
/// главный поток этого процесса занят окном Slint. Новый токен процесс кладёт в
/// хранилище, отсюда его остаётся прочитать.
async fn login_window(client: libsocial::Client, store: polka_core::secrets::TokenStore) -> Result<Option<Me>, String> {
    let exe = own_exe().ok_or("не удалось найти программу polka")?;
    let child = tokio::process::Command::new(exe)
        .arg("login")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    // Окно входа живёт сколько угодно, но не вечно: зависший процесс не должен
    // навсегда заблокировать кнопку.
    let status = tokio::time::timeout(std::time::Duration::from_secs(15 * 60), child)
        .await
        .map_err(|_| "окно входа не ответило за 15 минут".to_string())?
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("окно входа завершилось с ошибкой".into());
    }
    let token = store.load().map_err(|e| format!("{e:#}"))?;
    let Some(token) = token else { return Ok(None) };
    client.restore_token(token).await.map_err(|e| e.to_string())?;
    client.me().await.map(Some).map_err(|e| e.to_string())
}

/// Путь к своей программе. После обновления пакета `current_exe` указывает на
/// удалённый файл с пометкой « (deleted)», тогда берём путь из аргументов.
fn own_exe() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if exe.is_file() {
        return Some(exe);
    }
    let cleaned = exe.to_string_lossy().trim_end_matches(" (deleted)").to_string();
    let cleaned = std::path::PathBuf::from(cleaned);
    if cleaned.is_file() {
        return Some(cleaned);
    }
    std::env::args_os().next().map(std::path::PathBuf::from)
}
