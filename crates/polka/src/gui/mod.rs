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
mod entity;
mod extras;
mod home;
mod images;
mod library;
mod links;
mod models;
mod notifications;
mod ranobe;
mod reader;
mod rich;
mod search;
mod settings;
mod theme;
mod title;

use std::cell::RefCell;
use std::time::Duration;

use libsocial::models::Me;
use libsocial::search::EntityKind;
use libsocial::{BookmarkFolder, Site};
use polka_core::Core;
use polka_core::downloads::DownloadEvent;
use polka_core::palette::{DEFAULT_SEED, Rgb};
use slint::ComponentHandle;
use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
use slint::winit_030::winit::keyboard::{Key, ModifiersState, NamedKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use tokio::sync::broadcast;

slint::include_modules!();

pub use images::Images;

/// Адрес страницы. Для страниц сайта сохраняем ссылку вместе с параметрами и якорем.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Route {
    Title(Site, String),
    Entity(Site, EntityKind, String),
    User(String),
    Topic(String),
    Collection(String),
    Dialog(String),
}

impl Route {
    fn web_url(&self) -> Option<String> {
        match self {
            Self::Title(..) | Self::Entity(..) => None,
            Self::User(url) | Self::Topic(url) | Self::Collection(url) | Self::Dialog(url) => Some(url.clone()),
        }
    }
}

#[derive(Default)]
struct Navigation {
    route: Option<Route>,
    history: Vec<Route>,
    /// Номер открытия меняется и при возврате на тот же тайтл.
    serial: u64,
}

impl Navigation {
    /// Внешний адрес открывает браузер. В историю попадают только страницы окна.
    fn open(&mut self, route: Route) -> Option<String> {
        if let Some(url) = route.web_url() {
            return Some(url);
        }
        if self.route.as_ref() != Some(&route)
            && let Some(previous) = self.route.replace(route)
        {
            self.history.push(previous);
        }
        self.serial += 1;
        None
    }

    fn back(&mut self) {
        self.route = self.history.pop();
        self.serial += 1;
    }

    fn clear(&mut self) {
        self.route = None;
        self.history.clear();
        self.serial += 1;
    }
}

/// Всё состояние окна.
pub struct App {
    pub core: Core,
    pub ui: AppWindow,
    pub images: Images,
    pub me: Option<Me>,
    avatar_key: Option<String>,
    theme_seed: Rgb,
    navigation: Navigation,
    /// Раздел боковой панели, из которого открыли страницу.
    pub section: Screen,
    home: home::HomeView,
    search: search::SearchView,
    notifications: notifications::View,
    entity: Option<entity::EntityView>,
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
    dev_notifications: bool,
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
    theme::init(&ui, &core.config);
    let images = Images::new(
        core.client.clone(),
        polka_core::config::cache_dir().join("images"),
        core.config.download_concurrency,
    );
    let cache_limit = core.config.cache_limit_mb * 1024 * 1024;
    std::thread::spawn(move || {
        let _ = images::prune_cache(&polka_core::config::cache_dir().join("images"), cache_limit);
    });
    let mut app = App {
        theme_seed: DEFAULT_SEED,
        settings: settings::Settings::new(&core),
        home: home::HomeView::new(core.config.home_site, false),
        search: search::SearchView::default(),
        notifications: notifications::View::default(),
        entity: None,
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
        avatar_key: None,
        section: Screen::Home,
        navigation: Navigation::default(),
        toast_id: 0,
        dev_read: None,
        dev_notifications: false,
        core,
        ui: ui.clone_strong(),
    };
    app.set_theme_seed(DEFAULT_SEED);
    APP.with(|cell| *cell.borrow_mut() = Some(app));

    wire_nav(&ui);
    home::wire(&ui);
    notifications::wire(&ui);
    catalog::wire(&ui);
    search::wire(&ui);
    entity::wire(&ui);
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
    nav.on_back(|| app_do(App::back));
    let weak = ui.as_weak();
    let mut modifiers = ModifiersState::empty();
    ui.window().on_winit_window_event(move |window, event| {
        if matches!(
            event,
            WindowEvent::Focused(_) | WindowEvent::Resized(_) | WindowEvent::Occluded(_)
        ) {
            let minimized = notifications::minimized(window);
            app_do(move |app| app.core.inbox.set_background(minimized));
        }
        let state = match event {
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Back,
                ..
            } => state,
            WindowEvent::KeyboardInput { event, .. }
                if modifiers == ModifiersState::ALT && event.logical_key == Key::Named(NamedKey::ArrowLeft) =>
            {
                if event.repeat {
                    return EventResult::PreventDefault;
                }
                &event.state
            }
            WindowEvent::ModifiersChanged(keys) => {
                modifiers = keys.state();
                return EventResult::Propagate;
            }
            WindowEvent::Focused(false) => {
                modifiers = ModifiersState::empty();
                return EventResult::Propagate;
            }
            _ => return EventResult::Propagate,
        };
        if *state == ElementState::Pressed
            && let Some(ui) = weak.upgrade()
        {
            ui.global::<Nav>().invoke_back();
        }
        EventResult::PreventDefault
    });
    nav.on_go(|screen| app_do(move |app| app.go(screen)));
    nav.on_close_toast(|| {
        app_do(|app| app.ui.global::<Nav>().set_toast("".into()));
    });
}

impl App {
    fn start(&mut self) {
        notifications::listen(self);
        self.listen_downloads();
        self.refresh_account();
        home::show(self);
        downloads::reload(self);
        self.dev_start();
    }

    /// Переход в раздел боковой панели. Тайтл и читалка закрываются.
    pub fn go(&mut self, screen: Screen) {
        let show: fn(&mut App) = match screen {
            Screen::Notifications if self.me.is_some() => notifications::show,
            Screen::Messages if self.me.is_some() => {
                self.open_link("/ru/messages");
                return;
            }
            Screen::Library => library::reload,
            Screen::Downloads => downloads::reload,
            Screen::Settings => settings::show,
            Screen::Home => home::show,
            Screen::Catalog => catalog::show,
            Screen::Search => search::show,
            _ => return,
        };
        notifications::leave(self);
        search::leave(self);
        self.navigation.clear();
        self.close_page();
        self.images.forget_failed();
        self.section = screen;
        self.ui.global::<Nav>().set_section(screen);
        self.show(screen);
        show(self);
    }

    /// Показывает экран, не трогая состояние разделов.
    pub fn show(&self, screen: Screen) {
        self.ui.global::<Nav>().set_screen(screen);
    }

    /// Ответ действует только на то открытие страницы, с которого ушёл запрос.
    fn spawn_for_page<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
        then: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        let serial = self.navigation.serial;
        spawn(future, move |app, result| {
            if app.navigation.serial == serial {
                then(app, result);
            }
        });
    }

    fn close_page(&mut self) {
        docview::close(self);
        comments::close(self);
        self.close_reader();
        self.entity = None;
        self.title = None;
        self.dev_read = None;
    }

    pub fn open_title(&mut self, site: Site, slug: String) {
        self.open_route(Route::Title(site, slug));
    }

    pub fn open_entity(&mut self, site: Site, kind: EntityKind, slug: String) {
        self.open_route(Route::Entity(site, kind, slug));
    }

    fn open_route(&mut self, route: Route) {
        if let Some(url) = self.navigation.open(route) {
            if let Err(e) = open::that_detached(url) {
                self.toast(format!("Не открылась страница: {e}"));
            }
            return;
        }
        search::leave(self);
        self.show_page();
    }

    fn show_page(&mut self) {
        self.close_page();
        if let Some(Route::Title(site, slug)) = &self.navigation.route {
            title::open(self, *site, slug.clone());
            self.show(Screen::Title);
        } else if let Some(Route::Entity(site, kind, slug)) = self.navigation.route.clone() {
            self.show(Screen::Entity);
            entity::open(self, site, kind, slug);
        } else {
            self.show(self.section);
            if self.section == Screen::Search {
                search::show(self);
            } else if self.section == Screen::Library {
                library::reload(self);
            }
        }
    }

    /// Ссылка из текста: тайтл и страницы сайта открываются в окне, остальное в
    /// браузере.
    pub fn open_link(&mut self, url: &str) {
        let site = self.doc_site();
        match links::parse(url, site) {
            links::Link::Page(route) => self.open_route(route),
            links::Link::Chapter(site, slug, chapter) => {
                self.open_title(site, slug);
                if let Some(view) = &mut self.title {
                    view.linked_chapter = Some(chapter);
                }
            }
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
        self.comments
            .as_ref()
            .map(|view| view.site)
            .or_else(|| self.doc.as_ref().map(|d| d.site))
            .or_else(|| self.entity.as_ref().map(|v| v.site))
            .or_else(|| self.title.as_ref().map(|t| t.site))
            .unwrap_or(Site::MangaLib)
    }

    fn back(&mut self) {
        if self.comments.is_some() {
            comments::close(self);
        } else if self.doc.is_some() {
            docview::close(self);
        } else if self.reader.is_some() || self.ranobe.is_some() {
            self.close_reader();
            self.show(Screen::Title);
            title::refresh_local(self);
        } else if self.navigation.route.is_some() {
            self.navigation.back();
            self.show_page();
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
        let initial = me.as_ref().and_then(|me| me.username.chars().next()).unwrap_or('Г');
        self.ui
            .global::<Nav>()
            .set_user_initial(initial.to_uppercase().to_string().into());
        self.ui.global::<Nav>().set_user(label.into());
        let changed = self.me.as_ref().map(|m| m.id) != self.core.user_id;
        self.me = me;
        self.refresh_avatar();
        if changed {
            notifications::account_changed(self);
            home::account_changed(self);
            search::account_changed(self);
            if self.entity.is_some() {
                self.navigation.serial += 1;
                self.show_page();
            }
        }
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

    fn refresh_avatar(&mut self) {
        let request = self
            .me
            .as_ref()
            .filter(|_| self.ui.global::<Theme>().get_look() == Look::Site)
            .and_then(|me| me.avatar.as_ref())
            .and_then(|value| serde_json::from_value::<libsocial::search::Avatar>(value.clone()).ok())
            .filter(|avatar| !avatar.is_placeholder() && !avatar.url.is_empty())
            .map(|avatar| images::ImageReq::Url {
                site: Site::MangaLib,
                url: avatar.url,
            });
        self.avatar_key = request.as_ref().map(images::ImageReq::key);
        let avatar = request
            .and_then(|req| self.images.request(&req))
            .map(|picture| picture.image());
        self.ui.global::<Nav>().set_avatar(avatar.unwrap_or_default());
    }

    /// Картинка загрузилась: каждый экран сам решает, нужна ли она ему.
    pub fn image_ready(&mut self, key: &str) {
        let Some(image) = self.images.get(key).map(|p| p.image()) else {
            return;
        };
        notifications::image_ready(self, key, &image);
        if self.avatar_key.as_deref() == Some(key) {
            self.ui.global::<Nav>().set_avatar(image.clone());
        }
        home::image_ready(self, key, &image);
        catalog::image_ready(self, key, &image);
        search::image_ready(self, key, &image);
        entity::image_ready(self, key, &image);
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
    /// `POLKA_DEV_TAB=home|catalog|library|downloads|settings` (иное значение открывает
    /// каталог, а `POLKA_DEV_OPEN` при этом не читается),
    /// `POLKA_DEV_OPEN=mangalib:7965--chainsaw-man[:N]` открывает тайтл и, если задан
    /// номер, N-ю главу в порядке списка.
    fn dev_start(&mut self) {
        if let Ok(tab) = std::env::var("POLKA_DEV_TAB") {
            let screen = match tab.as_str() {
                "home" => Screen::Home,
                // Раздел аккаунта откроем после ответа на запрос о входе.
                "notifications" => {
                    self.dev_notifications = true;
                    return;
                }
                "search" => Screen::Search,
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
        self.open_title(site, slug.to_string());
        self.dev_read = parts.next().and_then(|n| n.parse().ok());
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

#[cfg(test)]
mod navigation_tests {
    use super::*;

    #[test]
    fn back_reopens_each_title_then_returns_to_section() {
        let first = Route::Title(Site::MangaLib, "12--first".into());
        let next = Route::Title(Site::AnimeLib, "34--next".into());
        let mut nav = Navigation::default();
        nav.open(first.clone());
        let first_visit = nav.serial;
        let author = Route::Entity(Site::MangaLib, EntityKind::People, "17--author".into());
        assert!(nav.open(author.clone()).is_none());
        assert_ne!(nav.serial, first_visit);
        nav.open(next.clone());
        assert_eq!(nav.history, [first.clone(), author.clone()]);
        assert_eq!(nav.route.as_ref(), Some(&next));
        nav.open(Route::Title(Site::MangaLib, "56--third".into()));
        nav.back();
        assert_eq!(nav.route, Some(next));
        nav.back();
        assert_eq!(nav.route, Some(author));
        nav.back();
        assert_eq!(nav.route, Some(first));
        assert_ne!(nav.serial, first_visit);
        nav.back();
        assert_eq!(nav.route, None);
        assert!(nav.history.is_empty());
    }

    #[test]
    fn changing_section_discards_the_whole_history() {
        let mut nav = Navigation::default();
        nav.open(Route::Title(Site::MangaLib, "12--first".into()));
        nav.open(Route::Title(Site::RanobeLib, "34--book".into()));
        nav.clear();
        assert_eq!(nav.route, None);
        nav.open(Route::Title(Site::AnimeLib, "56--anime".into()));
        nav.back();
        assert_eq!(nav.route, None);
    }
}
