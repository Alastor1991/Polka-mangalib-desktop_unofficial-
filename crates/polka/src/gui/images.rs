//! Картинки для окна: обложки и страницы глав.
//!
//! Картинка грузится из дискового кэша (`~/.cache/polka/images`), сети или файла,
//! разбирается в отдельном потоке и попадает в главный поток готовыми точками.
//! Высокая страница вебтуна режется на куски: видеокарта не примет текстуру выше
//! нескольких тысяч точек. Сеть ограничена семафором, чтобы читалка не открыла
//! полсотни соединений к серверу картинок разом.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use libsocial::models::{PageImage, image_format};
use libsocial::{Client, Site};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use tokio::sync::Semaphore;

use super::{App, app_do};

/// Сколько обложек держать в памяти. Старые выгружаются первыми.
const COVER_LIMIT: usize = 500;
/// Самый высокий кусок страницы в точках.
const TILE_HEIGHT: u32 = 4096;
/// Обложки больше этого уменьшаются: в сетке они меньше 300 точек.
const COVER_MAX: u32 = 640;

/// Что загрузить.
#[derive(Debug, Clone)]
pub enum ImageReq {
    /// Обложка или другая картинка по прямому адресу.
    Url { site: Site, url: String },
    /// Страница главы из сети: адрес собирается из справочника серверов.
    Page {
        site: Site,
        page: PageImage,
        server: String,
    },
    /// Страница скачанной главы или иллюстрация ранобэ на диске.
    LocalPage(PathBuf),
    /// Обложка на диске, рядом со скачанными главами.
    File(PathBuf),
}

impl ImageReq {
    pub fn key(&self) -> String {
        match self {
            ImageReq::Url { url, .. } => format!("url:{url}"),
            ImageReq::Page { page, .. } => format!("page:{}", page.url),
            ImageReq::LocalPage(path) => format!("lpage:{}", path.display()),
            ImageReq::File(path) => format!("file:{}", path.display()),
        }
    }

    fn is_page(&self) -> bool {
        matches!(self, ImageReq::Page { .. } | ImageReq::LocalPage(_))
    }
}

fn is_page_key(key: &str) -> bool {
    key.starts_with("page:") || key.starts_with("lpage:")
}

/// Разобранная картинка: куски сверху вниз и размер целиком.
#[derive(Clone)]
pub struct Picture {
    pub tiles: Vec<Image>,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    /// Первый кусок: для обложек он же единственный.
    pub fn image(&self) -> Image {
        self.tiles.first().cloned().unwrap_or_default()
    }

    /// Высота к ширине.
    pub fn aspect(&self) -> f32 {
        if self.width == 0 {
            1.4
        } else {
            self.height as f32 / self.width as f32
        }
    }
}

/// Точки, разобранные в фоновом потоке. `SharedPixelBuffer` можно передать между
/// потоками, а `Image` – нет.
struct Decoded {
    tiles: Vec<SharedPixelBuffer<Rgba8Pixel>>,
    width: u32,
    height: u32,
}

pub struct Images {
    client: Client,
    cache_dir: PathBuf,
    net: Arc<Semaphore>,
    ready: HashMap<String, Picture>,
    /// Обложки в порядке загрузки, для выгрузки старых.
    covers: VecDeque<String>,
    /// Ожидаемые результаты. Пришедшее не отсюда (страница закрытой главы)
    /// выбрасывается, а не оседает в памяти.
    pending: HashSet<String>,
    failed: HashMap<String, String>,
}

impl Images {
    pub fn new(client: Client, cache_dir: PathBuf, concurrency: usize) -> Images {
        Images {
            client,
            cache_dir,
            net: Arc::new(Semaphore::new(concurrency.max(1))),
            ready: HashMap::new(),
            covers: VecDeque::new(),
            pending: HashSet::new(),
            failed: HashMap::new(),
        }
    }

    pub fn get(&self, key: &str) -> Option<Picture> {
        self.ready.get(key).cloned()
    }

    pub fn error(&self, key: &str) -> Option<&str> {
        self.failed.get(key).map(String::as_str)
    }

    /// Картинка, если она уже есть, иначе запуск загрузки. Когда она придёт,
    /// окно позовёт `App::image_ready` с её ключом.
    pub fn request(&mut self, req: &ImageReq) -> Option<Picture> {
        let key = req.key();
        if let Some(picture) = self.ready.get(&key) {
            return Some(picture.clone());
        }
        // Упавшую картинку сами не перезапрашиваем: иначе каждая прокрутка читалки
        // била бы по серверу. Повтор только явно, через `retry` или `forget_failed`.
        if self.pending.contains(&key) || self.failed.contains_key(&key) {
            return None;
        }
        self.pending.insert(key.clone());
        let (client, cache, net) = (self.client.clone(), self.cache_dir.clone(), self.net.clone());
        let req = req.clone();
        tokio::spawn(async move {
            let result = load(client, cache, net, &req).await;
            let _ = slint::invoke_from_event_loop(move || {
                app_do(move |app| finish(app, key, result));
            });
        });
        None
    }

    /// Повторить неудавшуюся загрузку.
    pub fn retry(&mut self, req: &ImageReq) -> Option<Picture> {
        self.failed.remove(&req.key());
        self.request(req)
    }

    /// Разрешает снова грузить упавшие обложки: например, после смены раздела.
    pub fn forget_failed(&mut self) {
        self.failed.retain(|k, _| is_page_key(k));
    }

    /// Выгружает страницу, которая ушла далеко от места чтения.
    pub fn drop_page(&mut self, req: &ImageReq) {
        let key = req.key();
        self.ready.remove(&key);
    }

    /// Выкидывает из памяти страницы глав и забывает их ожидание. Обложки остаются.
    pub fn forget_pages(&mut self) {
        self.ready.retain(|k, _| !is_page_key(k));
        self.pending.retain(|k| !is_page_key(k));
        self.failed.retain(|k, _| !is_page_key(k));
    }
}

fn finish(app: &mut App, key: String, result: Result<Decoded, String>) {
    let images = &mut app.images;
    if !images.pending.remove(&key) {
        // Картинку уже не ждут: глава закрыта или кэш страниц сброшен.
        return;
    }
    match result {
        Ok(decoded) => {
            let picture = Picture {
                tiles: decoded.tiles.into_iter().map(Image::from_rgba8).collect(),
                width: decoded.width,
                height: decoded.height,
            };
            if !is_page_key(&key) {
                images.covers.push_back(key.clone());
                while images.covers.len() > COVER_LIMIT {
                    if let Some(old) = images.covers.pop_front() {
                        images.ready.remove(&old);
                    }
                }
            }
            images.ready.insert(key.clone(), picture);
            app.image_ready(&key);
        }
        Err(e) => {
            if std::env::var_os("POLKA_DEBUG").is_some() {
                eprintln!("картинка {}: {e}", short_key(&key));
            }
            // Испорченный файл в кэше иначе отдавался бы снова и снова.
            let _ = std::fs::remove_file(cache_file(&images.cache_dir, &key));
            images.failed.insert(key.clone(), e);
            app.image_failed(&key);
        }
    }
}

/// Ключ для журнала отладки: без полного адреса и пути.
fn short_key(key: &str) -> String {
    let (kind, rest) = key.split_once(':').unwrap_or(("?", key));
    let tail: String = rest.rsplit('/').next().unwrap_or(rest).chars().take(40).collect();
    format!("{kind}:…/{tail}")
}

fn cache_file(cache_dir: &Path, key: &str) -> PathBuf {
    cache_dir.join(format!("{:016x}", hash(key)))
}

async fn load(client: Client, cache_dir: PathBuf, net: Arc<Semaphore>, req: &ImageReq) -> Result<Decoded, String> {
    let page = req.is_page();
    let bytes = match req {
        ImageReq::File(path) | ImageReq::LocalPage(path) => tokio::fs::read(path)
            .await
            .map_err(|e| format!("файл не прочитался: {e}"))?,
        _ => fetch(client, cache_dir, net, req).await?,
    };
    tokio::task::spawn_blocking(move || decode(&bytes, page))
        .await
        .map_err(|e| e.to_string())?
}

async fn fetch(client: Client, cache_dir: PathBuf, net: Arc<Semaphore>, req: &ImageReq) -> Result<Vec<u8>, String> {
    let cache_file = cache_file(&cache_dir, &req.key());
    if let Ok(bytes) = tokio::fs::read(&cache_file).await {
        // Обновляем время, по нему чистится кэш: свежие файлы живут дольше.
        let _ = touch(&cache_file);
        return Ok(bytes);
    }
    let _permit = net
        .acquire()
        .await
        .map_err(|_| "загрузчик картинок остановлен".to_string())?;
    let bytes = match req {
        ImageReq::Url { site, url } => client.fetch_bytes(*site, url).await,
        ImageReq::Page { site, page, server } => client.fetch_page(*site, page, server).await,
        ImageReq::File(_) | ImageReq::LocalPage(_) => unreachable!("файлы читаются без сети"),
    }
    .map_err(|e| super::human_error(&e))?;
    // Страница блокировки со статусом 200 в кэш не попадает.
    if image_format(&bytes).is_none() {
        return Err("сервер вернул не картинку".into());
    }
    if tokio::fs::create_dir_all(&cache_dir).await.is_ok() {
        let tmp = cache_file.with_extension("part");
        if tokio::fs::write(&tmp, &bytes).await.is_ok() {
            let _ = tokio::fs::rename(&tmp, &cache_file).await;
        }
    }
    Ok(bytes.to_vec())
}

/// Разбирает картинку. Обложку уменьшает, страницу режет на куски по высоте.
fn decode(bytes: &[u8], page: bool) -> Result<Decoded, String> {
    if image_format(bytes) == Some("avif") {
        return Err("картинки AVIF пока не поддерживаются".into());
    }
    let mut picture = image::load_from_memory(bytes).map_err(|e| format!("картинка не открылась: {e}"))?;
    if !page && (picture.width() > COVER_MAX || picture.height() > COVER_MAX * 2) {
        picture = picture.thumbnail(COVER_MAX, COVER_MAX * 2);
    }
    let rgba = picture.into_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return Err("пустая картинка".into());
    }
    let row = width as usize * 4;
    let raw = rgba.as_raw();
    let mut tiles = Vec::new();
    let mut top = 0;
    while top < height {
        let h = TILE_HEIGHT.min(height - top);
        let start = top as usize * row;
        let end = (top + h) as usize * row;
        tiles.push(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &raw[start..end],
            width,
            h,
        ));
        top += h;
    }
    Ok(Decoded { tiles, width, height })
}

fn hash(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn touch(path: &Path) -> std::io::Result<()> {
    let file = std::fs::File::options().append(true).open(path)?;
    file.set_modified(std::time::SystemTime::now())
}

/// Чистит дисковый кэш до предела, удаляя самые давно использованные файлы.
/// Трогает только файлы в своём каталоге кэша.
pub fn prune_cache(cache_dir: &Path, limit_bytes: u64) -> std::io::Result<u64> {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return Ok(0);
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            meta.is_file()
                .then(|| (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.0);
    let mut freed = 0;
    for (_, size, path) in files {
        if total <= limit_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= size;
            freed += size;
        }
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn tall_page_is_cut_into_tiles() {
        let decoded = decode(&png(10, TILE_HEIGHT * 2 + 5), true).unwrap();
        let heights: Vec<u32> = decoded.tiles.iter().map(|t| t.height()).collect();
        assert_eq!(heights, vec![TILE_HEIGHT, TILE_HEIGHT, 5]);
        assert_eq!(decoded.height, TILE_HEIGHT * 2 + 5);
    }

    #[test]
    fn big_cover_is_shrunk() {
        let decoded = decode(&png(2000, 3000), false).unwrap();
        assert!(decoded.width <= COVER_MAX && decoded.height <= COVER_MAX * 2);
        assert_eq!(decoded.tiles.len(), 1);
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(decode(b"<html>blocked</html>", true).is_err());
    }
}
