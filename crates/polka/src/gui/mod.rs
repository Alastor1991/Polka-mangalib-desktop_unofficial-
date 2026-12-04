//! Окно на Slint. Разметка лежит в `crates/polka/ui`, здесь – связь разметки с ядром.
//!
//! Устройство:
//!
//! - состояние окна (`App`) живёт в главном потоке, в `thread_local`, и меняется
//!   только из него: обработчики Slint и ответы фоновых задач зовут `app_do`;
//! - запросы к сети и диску идут задачами tokio (`spawn`): ответ возвращается в
//!   главный поток через `slint::invoke_from_event_loop` вместе с меткой запроса,
//!   а ядро решает, не устарел ли он;
//! - каждый экран – модуль со своим состоянием и функциями вида
//!   `fn что_то(app: &mut App, …)`, которые сами кладут нужное в глобальное
//!   состояние разметки (`CatalogState`, `TitleState` и так далее).

mod catalog;
mod comments;
mod docview;
mod downloads;
mod extras;
mod images;
mod library;
mod links;
mod models;
mod ranobe;
mod reader;
mod rich;
mod settings;
mod title;

use std::cell::RefCell;
use std::time::Duration;

use libsocial::models::Me;
use libsocial::{BookmarkFolder, Site};
use polka_core::Core;
use polka_core::downloads::DownloadEvent;
use slint::ComponentHandle;
use tokio::sync::broadcast;

slint::include_modules!();

pub use images::Images;

/// Всё состояние окна.
pub struct App {
    pub core: Core,
    pub ui: AppWindow,
    pub images: Images,
    pub me: Option<Me>,
    /// Раздел боковой панели, из которого открыт тайтл.
    pub section: Screen,
    pub catalog: catalog::Catalog,
    pub library: library::Library,
    pub downloads: downloads::Downloads,
    pub settings: settings::Settings,
    pub title: Option<title::TitleView>,
    pub reader: Option<reader::Reader>,
    pub ranobe: Option<ranobe::Ranobe>,
    pub comments: Option<comments::CommentsView>,
    /// Текст во весь экран поверх раздела.
    pub doc: Option<docview::DocView>,
    toast_id: u64,
    /// Отладка: открыть главу с этим номером в списке, как только тайтл загрузится.
    dev_read: Option<usize>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Выполняет действие над состоянием окна в главном потоке. Если состояние уже
/// занято (обработчик вызван изнутри другого), действие откладывается до
/// следующего оборота цикла событий, а не теряется.
pub fn app_do(f: impl FnOnce(&mut App) + 'static) {
    let pending = APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => {
            if let Some(app) = guard.as_mut() {
                f(app);
            }
            None
        }
        Err(_) => Some(f),
    });
    if let Some(f) = pending {
        slint::Timer::single_shot(Duration::ZERO, move || app_do(f));
    }
}

/// Запускает задачу в tokio и отдаёт её результат обработчику в главном потоке.
pub fn spawn<T: Send + 'static>(
    future: impl Future<Output = T> + Send + 'static,
    then: impl FnOnce(&mut App, T) + Send + 'static,
) {
    tokio::spawn(async move {
        let value = future.await;
        // Окно уже закрыто – ответ никому не нужен.
        let _ = slint::invoke_from_event_loop(move || app_do(move |app| then(app, value)));
    });
}

/// То же для работы с диском или базой, которая может надолго занять поток.
pub fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&mut App, T) + Send + 'static,
) {
    spawn(
        async move { tokio::task::spawn_blocking(work).await.map_err(|e| e.to_string()) },
        move |app, result| match result {
            Ok(value) => then(app, value),
            Err(e) => app.toast(format!("Фоновая задача упала: {e}")),
        },
    );
}

pub fn run(core: Core) -> anyhow::Result<()> {
    let ui = AppWindow::new()?;
    ui.global::<Theme>().set_dark(core.config.dark_theme);
    let images = Images::new(
        core.client.clone(),
        polka_core::config::cache_dir().join("images"),
        core.config.download_concurrency,
    );
    let cache_limit = core.config.cache_limit_mb * 1024 * 1024;
    std::thread::spawn(move || {
        let _ = images::prune_cache(&polka_core::config::cache_dir().join("images"), cache_limit);
    });
    let app = App {
        settings: settings::Settings::new(&core),
        catalog: catalog::Catalog::new(),
        library: library::Library::default(),
        downloads: downloads::Downloads::default(),
        title: None,
        reader: None,
        ranobe: None,
        comments: None,
        doc: None,
        images,
        me: None,
        section: Screen::Catalog,
        toast_id: 0,
        dev_read: None,
        core,
        ui: ui.clone_strong(),
    };
    APP.with(|cell| *cell.borrow_mut() = Some(app));

    wire_nav(&ui);
    catalog::wire(&ui);
    title::wire(&ui);
    extras::wire(&ui);
    reader::wire(&ui);
    ranobe::wire(&ui);
    comments::wire(&ui);
    docview::wire(&ui);
    library::wire(&ui);
    downloads::wire(&ui);
    settings::wire(&ui);

    app_do(|app| app.start());
    ui.run()?;
    // Ядро и модели Slint освобождаются в главном потоке, пока цикл событий жив.
    APP.with(|cell| {
        if let Some(app) = cell.borrow_mut().take() {
            if let Some(reader) = &app.reader {
                reader.close(&app.core);
            }
            if let Some(ranobe) = &app.ranobe {
                ranobe.close(&app.core);
            }
        }
    });
    Ok(())
}

fn wire_nav(ui: &AppWindow) {
    let nav = ui.global::<Nav>();
    nav.on_go(|screen| app_do(move |app| app.go(screen)));
    nav.on_close_toast(|| {
        app_do(|app| app.ui.global::<Nav>().set_toast("".into()));
    });
}

impl App {
    fn start(&mut self) {
        self.listen_downloads();
        self.refresh_account();
        catalog::load(self, false);
        downloads::reload(self);
        self.dev_start();
    }

    /// Переход в раздел боковой панели. Тайтл и читалка закрываются.
    pub fn go(&mut self, screen: Screen) {
        docview::close(self);
        comments::close(self);
        self.close_reader();
        self.title = None;
        self.images.forget_failed();
        self.section = screen;
        self.show(screen);
        match screen {
            Screen::Library => library::reload(self),
            Screen::Downloads => downloads::reload(self),
            Screen::Settings => settings::show(self),
            Screen::Catalog => catalog::show(self),
            _ => {}
        }
    }

    /// Показывает экран, не трогая состояние разделов.
    pub fn show(&self, screen: Screen) {
        let nav = self.ui.global::<Nav>();
        nav.set_screen(screen);
        if !matches!(screen, Screen::Title | Screen::Reader | Screen::Ranobe) {
            nav.set_section(screen);
        }
    }

    /// Открывает страницу тайтла поверх текущего раздела.
    pub fn open_title(&mut self, site: Site, slug: String) {
        self.close_reader();
        self.ui.global::<Nav>().set_section(self.section);
        title::open(self, site, slug);
        self.show(Screen::Title);
    }

    /// Страница человека, команды, персонажа, издателя или франшизы. Пока своего
    /// экрана нет, она открывается на сайте.
    pub fn open_entity(&mut self, site: Site, kind: libsocial::search::EntityKind, slug_url: String) {
        let url = format!("{}/ru/{}/{}", site.origin(), kind.path(), slug_url);
        if let Err(e) = open::that_detached(&url) {
            self.toast(format!("Не открылась страница: {e}"));
        }
    }

    /// Ссылка из текста: тайтл и страницы сайта открываются в окне, остальное в
    /// браузере.
    pub fn open_link(&mut self, url: &str) {
        let site = self.doc_site();
        match links::parse(url, site) {
            links::Link::Title(site, slug) => {
                docview::close(self);
                comments::close(self);
                self.open_title(site, slug);
            }
            links::Link::Entity(site, kind, slug) => self.open_entity(site, kind, slug),
            links::Link::Web(url) => {
                if let Err(e) = open::that_detached(&url) {
                    self.toast(format!("Не открылась ссылка: {e}"));
                }
            }
            links::Link::Ignore => {}
        }
    }

    /// Сайт, к которому относятся относительные ссылки открытого текста.
    fn doc_site(&self) -> Site {
        self.title.as_ref().map(|t| t.site).unwrap_or(Site::MangaLib)
    }

    /// Возврат со страницы тайтла в раздел, из которого её открыли.
    pub fn back_from_title(&mut self) {
        comments::close(self);
        self.title = None;
        self.show(self.section);
        if self.section == Screen::Library {
            library::reload(self);
        }
    }

    /// Закрывает читалку манги или ранобэ, если открыта: место уходит в закладки.
    pub fn close_reader(&mut self) {
        if self.reader.is_some() || self.ranobe.is_some() {
            comments::close(self);
        }
        if let Some(reader) = self.reader.take() {
            reader.close(&self.core);
            self.images.forget_pages();
        }
        if let Some(ranobe) = self.ranobe.take() {
            ranobe.close(&self.core);
            self.images.forget_pages();
        }
    }

    /// Показывает сообщение внизу окна и прячет его через несколько секунд.
    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast_id += 1;
        let id = self.toast_id;
        self.ui.global::<Nav>().set_toast(text.into().into());
        slint::Timer::single_shot(Duration::from_secs(7), move || {
            app_do(move |app| {
                if app.toast_id == id {
                    app.ui.global::<Nav>().set_toast("".into());
                }
            })
        });
    }

    /// Узнаёт, кто вошёл, и подгружает папки закладок.
    pub fn refresh_account(&mut self) {
        let client = self.core.client.clone();
        spawn(
            async move {
                if client.is_logged_in().await {
                    client.me().await.ok()
                } else {
                    None
                }
            },
            |app, me| app.set_me(me),
        );
    }

    pub fn set_me(&mut self, me: Option<Me>) {
        self.core.user_id = me.as_ref().map(|m| m.id);
        self.core.inbox.set_user(self.core.user_id);
        let label = match &me {
            Some(me) => format!("@{}", me.username),
            None => "Гость".to_string(),
        };
        self.ui.global::<Nav>().set_user(label.into());
        self.me = me;
        settings::show(self);
        let Some(user_id) = self.core.user_id else {
            self.core.folders.clear();
            if self.section == Screen::Library && self.title.is_none() {
                library::reload(self);
            }
            return;
        };
        let client = self.core.client.clone();
        spawn(
            async move { client.bookmark_folders(user_id).await.map_err(|e| human_error(&e)) },
            |app, result| app.folders_loaded(result),
        );
    }

    fn folders_loaded(&mut self, result: Result<Vec<BookmarkFolder>, String>) {
        match result {
            Err(e) => self.toast(format!("Папки закладок не загрузились: {e}")),
            Ok(folders) => {
                self.core.folders = folders;
                if self.title.is_some() {
                    title::on_account(self);
                } else if self.section == Screen::Library {
                    library::reload(self);
                }
            }
        }
    }

    /// Пересылает события загрузчика экранам. Потерянные события значат
    /// «перечитайте базу»: строка загрузки не застрянет на старом проценте.
    fn listen_downloads(&self) {
        let mut events = self.core.downloader.event_sender().subscribe();
        tokio::spawn(async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => Some(event),
                    Err(broadcast::error::RecvError::Lagged(_)) => None,
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                let sent = slint::invoke_from_event_loop(move || {
                    app_do(move |app| match event {
                        Some(event) => app.on_download_event(&event),
                        None => app.on_downloads_lost(),
                    })
                });
                if sent.is_err() {
                    return;
                }
            }
        });
    }

    fn on_download_event(&mut self, event: &DownloadEvent) {
        downloads::on_event(self, event);
        title::on_download_event(self, event);
    }

    fn on_downloads_lost(&mut self) {
        downloads::reload(self);
        title::refresh_local(self);
    }

    /// Картинка загрузилась: каждый экран сам решает, нужна ли она ему.
    pub fn image_ready(&mut self, key: &str) {
        let Some(image) = self.images.get(key).map(|p| p.image()) else {
            return;
        };
        catalog::image_ready(self, key, &image);
        library::image_ready(self, key, &image);
        title::image_ready(self, key, &image);
        extras::image_ready(self, key, &image);
        reader::image_ready(self, key);
        ranobe::image_ready(self, key, &image);
        comments::image_ready(self, key, &image);
        docview::image_ready(self, key, &image);
    }

    pub fn image_failed(&mut self, key: &str) {
        reader::image_failed(self, key);
    }

    /// Отладочный старт для проверки экранов без мыши:
    /// `POLKA_DEV_TAB=library|downloads|settings`,
    /// `POLKA_DEV_OPEN=mangalib:7965--chainsaw-man[:N]` открывает тайтл и, если задан
    /// номер, N-ю главу в порядке списка.
    fn dev_start(&mut self) {
        if let Ok(tab) = std::env::var("POLKA_DEV_TAB") {
            let screen = match tab.as_str() {
                "library" => Screen::Library,
                "downloads" => Screen::Downloads,
                "settings" => Screen::Settings,
                _ => Screen::Catalog,
            };
            self.go(screen);
            return;
        }
        let Ok(spec) = std::env::var("POLKA_DEV_OPEN") else {
            return;
        };
        let mut parts = spec.split(':');
        let (Some(site), Some(slug)) = (parts.next().and_then(Site::from_key), parts.next()) else {
            return;
        };
        self.dev_read = parts.next().and_then(|n| n.parse().ok());
        self.open_title(site, slug.to_string());
    }

    /// Номер главы для отладочного открытия, один раз.
    pub fn take_dev_read(&mut self) -> Option<usize> {
        self.dev_read.take()
    }
}

/// Сообщение об ошибке для человека, без цепочки служебных подробностей.
pub fn human_error(e: &impl std::fmt::Display) -> String {
    let s = e.to_string();
    if s.contains("error sending request") || s.contains("сеть") {
        "нет связи с сервером".into()
    } else {
        s
    }
}
