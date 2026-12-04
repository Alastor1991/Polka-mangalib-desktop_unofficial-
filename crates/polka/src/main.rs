mod cli;
mod doctor;
mod gui;
mod login;
mod login_window;

use anyhow::Result;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let runtime = tokio::runtime::Runtime::new()?;
    match args.first().map(String::as_str) {
        Some("login") => {
            let mode = if args.iter().any(|a| a == "--browser") {
                login::LoginMode::Browser
            } else {
                let mirror = args
                    .iter()
                    .position(|a| a == "--mirror")
                    .and_then(|i| args.get(i + 1))
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(1);
                login::LoginMode::Window {
                    mirror: mirror.saturating_sub(1),
                }
            };
            login::cli_login(&runtime, mode)
        }
        Some("logout") => runtime.block_on(login::cli_logout()),
        Some("whoami") => runtime.block_on(login::cli_whoami()),
        Some("doctor") => runtime.block_on(doctor::run()),
        Some("download") => runtime.block_on(cli::download(&args[1..])),
        Some("export-epub") => cli::export_epub(&args[1..]),
        // Отладка: сырой ответ API, `polka dev-get animelib episodes/123`.
        Some("dev-get") => runtime.block_on(doctor::dev_get(&args[1..])),
        Some("-h" | "--help" | "help") => {
            print_help();
            Ok(())
        }
        Some(other) => {
            eprintln!("неизвестная команда: {other}\n");
            print_help();
            std::process::exit(2);
        }
        None => gui(runtime),
    }
}

fn print_help() {
    println!(
        "Полка – неофициальный клиент сервисов lib.social\n\n\
         polka                      открыть приложение\n\
         polka login                войти в аккаунт lib.social в окне приложения\n\
         polka login --mirror 2     то же через запасной сервер авторизации\n\
         polka login --browser      войти через системный браузер\n\
         polka logout               выйти и удалить сохранённый токен\n\
         polka whoami               показать, под кем выполнен вход\n\
         polka doctor               проверить доступ к API, картинкам и видео\n\
         polka download <сайт> <slug> [от-до]  скачать главы или серии\n\
         \x20                          сайты: mangalib, slashlib, ranobelib, hentailib, animelib\n\
         polka export-epub <slug|id|адрес> <файл.epub> [--branch <id>]\n\
         \x20                          собрать книгу из скачанных глав ранобэ\n\
         polka dev-get <сайт> <путь> [ключ=значение…]  сырой ответ API, для отладки\n\n\
         Переменные окружения:\n  \
         POLKA_INTERFACE  сетевой интерфейс для запросов (например enp4s0)\n  \
         POLKA_PROXY      прокси для запросов (socks5h://127.0.0.1:1080)"
    );
}

/// Запускает окно приложения. Рантайм tokio живёт всё время работы окна: на нём
/// крутятся загрузчик и запросы экранов, а главный поток занят циклом событий Slint.
fn gui(runtime: tokio::runtime::Runtime) -> Result<()> {
    let _guard = runtime.enter();
    let config = polka_core::config::Config::load()?;
    let core = runtime.block_on(polka_core::Core::start(config))?;
    gui::run(core).map_err(|e| anyhow::anyhow!("интерфейс: {e:#}"))
}
