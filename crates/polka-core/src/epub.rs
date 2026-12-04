//! Экспорт скачанных глав RanobeLib в EPUB 3 без сети.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use libsocial::Site;
use libsocial::models::image_format;
use libsocial::rich::{Block, Inline, web_link};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::db::{Db, DownloadState};
use crate::library::{Job, Library, chapter_complete, xml_escape};
use crate::ranobe::local_chapter;

const CONTAINER: &str = r#"<?xml version="1.0"?>
<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0">
<rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

struct ChapterFile {
    dir: PathBuf,
    chapter_id: u64,
    branch: Option<u64>,
    item_number: Option<u64>,
    volume: f64,
    number: f64,
}

/// Скачанные целиком главы ранобэ всех веток.
fn downloaded_chapters(db: &Db, slug: &str) -> Result<Vec<ChapterFile>> {
    let mut chapters = Vec::new();
    for row in db.downloads_for(Site::RanobeLib, slug)? {
        let dir = PathBuf::from(row.path);
        if row.state != DownloadState::Done || !chapter_complete(&dir) {
            continue;
        }
        if let Ok(Job::RanobeChapter {
            chapter_id,
            branch_id,
            item_number,
            volume,
            number,
            ..
        }) = serde_json::from_str(&row.job)
        {
            chapters.push(ChapterFile {
                dir,
                chapter_id,
                branch: branch_id,
                item_number,
                volume: volume.parse().unwrap_or(0.0),
                number: number.parse().unwrap_or(0.0),
            });
        }
    }
    Ok(chapters)
}

/// Находит скачанное ранобэ по тому, что ввёл человек: slug из адреса книги
/// (`14841--novel`), только число из него или адрес страницы целиком. Ищет в базе,
/// сеть не нужна. Число нужно потому, что название в slug сайт иногда меняет, а
/// загрузки остаются под прежним.
pub fn find_downloaded(db: &Db, query: &str) -> Result<String> {
    let query = query.trim();
    let query = if query.contains("://") {
        let path = query.split(['?', '#']).next().unwrap_or(query).trim_end_matches('/');
        path.rsplit('/').next().unwrap_or(path)
    } else {
        query
    };
    let titles: Vec<_> = db
        .library()?
        .into_iter()
        .filter(|t| t.site == Site::RanobeLib)
        .collect();
    if let Some(title) = titles.iter().find(|t| t.slug == query) {
        return Ok(title.slug.clone());
    }
    let number = query.split("--").next().unwrap_or(query);
    if let Ok(id) = number.parse::<u64>()
        && let Some(title) = titles
            .iter()
            .find(|t| t.title_id == id || t.slug.split("--").next() == Some(number))
    {
        return Ok(title.slug.clone());
    }
    anyhow::bail!(
        "ранобэ «{query}» нет среди скачанного. Укажите slug из адреса книги (например 14841--novel) или только число из него"
    )
}

/// Ветки перевода со скачанными целиком главами и число глав в каждой. Первой идёт
/// ветка, в которой глав больше всего. `None` – глава без ветки (`branch_id` у тайтла
/// `null`).
pub fn downloaded_branches(db: &Db, slug: &str) -> Result<Vec<(Option<u64>, usize)>> {
    let mut counts: HashMap<Option<u64>, usize> = HashMap::new();
    for chapter in downloaded_chapters(db, slug)? {
        *counts.entry(chapter.branch).or_default() += 1;
    }
    let mut branches: Vec<_> = counts.into_iter().collect();
    branches.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(branches)
}

/// Собирает книгу из скачанных глав одной ветки перевода, как CBZ: у каждой главы в
/// книге один перевод. `branch` – выбранная ветка (`TitlePage::branch`). С `None`
/// берётся ветка, в которой скачано больше всего глав: у тайтла с одной веткой это
/// она и есть.
pub fn export_downloaded_branch(
    db: &Db,
    library: &Library,
    slug: &str,
    branch: Option<u64>,
    out: &Path,
) -> Result<ExportReport> {
    let site = Site::RanobeLib;
    let title = db.title(site, slug)?.context("ранобэ нет в библиотеке")?;
    let all = downloaded_chapters(db, slug)?;
    ensure!(!all.is_empty(), "нет скачанных целиком глав ранобэ");
    let branch = match branch {
        Some(id) => Some(id),
        None => downloaded_branches(db, slug)?.first().and_then(|(id, _)| *id),
    };
    let mut chapters: Vec<ChapterFile> = all.into_iter().filter(|c| c.branch == branch).collect();
    ensure!(!chapters.is_empty(), "в выбранном переводе нет скачанных целиком глав");
    if chapters.iter().all(|c| c.item_number.is_some()) {
        chapters.sort_by_key(|c| (c.item_number, c.chapter_id));
    } else {
        chapters.sort_by(|a, b| {
            a.volume
                .total_cmp(&b.volume)
                .then(a.number.total_cmp(&b.number))
                .then(a.chapter_id.cmp(&b.chapter_id))
        });
    }
    ensure!(
        out.extension().is_some_and(|e| e.eq_ignore_ascii_case("epub")),
        "имя книги должно заканчиваться на .epub"
    );
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir)?;
    }
    // У каждой попытки свой временный файл, в том числе при одновременном экспорте.
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let tmp = out.with_extension(format!("{}-{stamp}.part", std::process::id()));
    let file = File::create_new(&tmp).with_context(|| format!("не создать {}", tmp.display()))?;
    let result = (|| {
        let mut book = Book::new(file)?;
        let cover = library.cover_path(site, slug);
        if cover.try_exists()?
            && let Some(img) = book.add_image(&cover, "cover", true)?
        {
            book.document("cover-page", "Обложка", &format!("<p>{img}</p>"))?;
        }
        let base = site.title_url(slug);
        let mut skipped_images = 0;
        for (i, chapter) in chapters.iter().enumerate() {
            let local =
                local_chapter(&chapter.dir).with_context(|| format!("не прочитать главу {}", chapter.dir.display()))?;
            let id = format!("chapter-{}", i + 1);
            let title = local.chapter.title();
            // Картинка, которой нет на диске или которая не читается, в книгу не
            // попадает. Рендер пропускает картинки без файла в книге.
            let mut images = HashMap::new();
            for (j, path) in local.chapter.image_urls().into_iter().enumerate() {
                if local.missing.contains(&path) {
                    skipped_images += 1;
                    continue;
                }
                match book.add_image(Path::new(&path), &format!("{id}-img-{}", j + 1), false)? {
                    Some(img) => {
                        images.insert(path, img);
                    }
                    None => skipped_images += 1,
                }
            }
            let mut body = format!("<h1>{}</h1>", xml_escape(&title));
            Renderer {
                images: &images,
                base: &base,
            }
            .blocks(&local.chapter.doc.blocks, &mut body);
            book.document(&id, &title, &body)?;
        }
        let file = book.finish(&title.name, &base)?;
        // Данные на диск до переименования: иначе после сбоя питания на месте прежней
        // книги мог бы оказаться пустой файл.
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, out)?;
        Ok(ExportReport {
            chapters: chapters.len(),
            skipped_images,
            branch,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// Что вошло в книгу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportReport {
    pub chapters: usize,
    /// Иллюстрации, которых нет на диске или которые не читаются как картинка. Их
    /// в книге нет, оболочка может об этом предупредить.
    pub skipped_images: usize,
    /// Ветка перевода, из которой собрана книга.
    pub branch: Option<u64>,
}

struct Book {
    zip: ZipWriter<File>,
    manifest: String,
    spine: String,
    toc: String,
}

impl Book {
    fn new(file: File) -> Result<Self> {
        let mut zip = ZipWriter::new(file);
        zip.start_file(
            "mimetype",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )?;
        zip.write_all(b"application/epub+zip")?;
        let mut book = Self {
            zip,
            manifest: String::new(),
            spine: String::new(),
            toc: String::new(),
        };
        book.text("META-INF/container.xml", CONTAINER)?;
        Ok(book)
    }

    fn text(&mut self, name: &str, text: &str) -> Result<()> {
        self.zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )?;
        self.zip.write_all(text.as_bytes())?;
        Ok(())
    }

    fn document(&mut self, id: &str, title: &str, body: &str) -> Result<()> {
        let href = format!("{id}.xhtml");
        self.text(&href, &xhtml(title, body))?;
        self.manifest.push_str(&format!(
            r#"<item id="{id}" href="{href}" media-type="application/xhtml+xml"/>"#
        ));
        self.spine.push_str(&format!(r#"<itemref idref="{id}"/>"#));
        self.toc
            .push_str(&format!(r#"<li><a href="{href}">{}</a></li>"#, xml_escape(title)));
        Ok(())
    }

    /// Кладёт картинку в книгу и возвращает разметку для неё. `None`, если файл не
    /// открылся или это не картинка: книга собирается и без неё.
    fn add_image(&mut self, path: &Path, id: &str, cover: bool) -> Result<Option<String>> {
        let Ok(file) = File::open(path) else {
            return Ok(None);
        };
        let mut reader = BufReader::new(file);
        let Some(ext) = reader.fill_buf().ok().and_then(image_format) else {
            return Ok(None);
        };
        let mime = if ext == "jpg" { "jpeg" } else { ext };
        let href = format!("images/{id}.{ext}");
        self.zip.start_file(
            &href,
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )?;
        std::io::copy(&mut reader, &mut self.zip)?;
        let property = if cover { r#" properties="cover-image""# } else { "" };
        self.manifest.push_str(&format!(
            r#"<item id="{id}" href="{href}" media-type="image/{mime}"{property}/>"#
        ));
        let label = if cover {
            "Обложка"
        } else {
            "Иллюстрация"
        };
        // AVIF не входит в основные форматы EPUB. Читалка без AVIF покажет подпись.
        Ok(Some(if ext == "avif" {
            format!(r#"<object data="{href}" type="image/avif">{label}</object>"#)
        } else {
            format!(r#"<img src="{href}" alt="{label}"/>"#)
        }))
    }

    /// Дописывает оглавление и описание книги. Возвращает файл, чтобы его можно было
    /// сбросить на диск перед переименованием.
    fn finish(mut self, title: &str, identifier: &str) -> Result<File> {
        let nav = format!(r#"<nav epub:type="toc"><h1>Оглавление</h1><ol>{}</ol></nav>"#, self.toc);
        self.text("nav.xhtml", &xhtml("Оглавление", &nav))?;
        let modified = zip::DateTime::default_for_write().to_string().replace(' ', "T");
        let package = format!(
            r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id" xml:lang="ru">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:identifier id="book-id">{}</dc:identifier><dc:title>{}</dc:title><dc:language>ru</dc:language>
<meta property="dcterms:modified">{modified}Z</meta></metadata>
<manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>{}</manifest>
<spine>{}</spine></package>"#,
            xml_escape(identifier),
            xml_escape(title),
            self.manifest,
            self.spine
        );
        self.text("content.opf", &package)?;
        Ok(self.zip.finish()?)
    }
}

fn xhtml(title: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" lang="ru" xml:lang="ru">
<head><title>{}</title><style>img, object {{ max-width: 100%; height: auto; }}</style></head>
<body>{body}</body></html>"#,
        xml_escape(title)
    )
}

struct Renderer<'a> {
    images: &'a HashMap<String, String>,
    base: &'a str,
}

impl Renderer<'_> {
    fn blocks(&self, blocks: &[Block], out: &mut String) {
        for block in blocks {
            match block {
                Block::Paragraph(items) => {
                    out.push_str("<p>");
                    self.inlines(items, out);
                    out.push_str("</p>");
                }
                Block::Heading { level, content } => {
                    let level = level.clamp(&1, &6);
                    out.push_str(&format!("<h{level}>"));
                    self.inlines(content, out);
                    out.push_str(&format!("</h{level}>"));
                }
                Block::Quote(blocks) => {
                    out.push_str("<blockquote>");
                    self.blocks(blocks, out);
                    out.push_str("</blockquote>");
                }
                Block::Spoiler { title, blocks } => {
                    out.push_str("<div>");
                    if !title.is_empty() {
                        out.push_str(&format!("<p><strong>{}</strong></p>", xml_escape(title)));
                    }
                    self.blocks(blocks, out);
                    out.push_str("</div>");
                }
                Block::List { ordered, items } => {
                    let tag = if *ordered { "ol" } else { "ul" };
                    out.push_str(&format!("<{tag}>"));
                    for item in items {
                        out.push_str("<li>");
                        self.blocks(item, out);
                        out.push_str("</li>");
                    }
                    out.push_str(&format!("</{tag}>"));
                }
                Block::Images(pictures) => {
                    for picture in pictures {
                        if let Some(image) = self.images.get(&picture.url) {
                            out.push_str(&format!("<p>{image}</p>"));
                        }
                    }
                }
                Block::Sticker(picture) => {
                    if let Some(image) = self.images.get(&picture.url) {
                        out.push_str(&format!("<p>{image}</p>"));
                    }
                }
                Block::TitleCard { href, title } => {
                    let target = if !href.is_empty() && !href.contains(['/', ':', '#', '?']) {
                        Site::RanobeLib.title_url(href)
                    } else {
                        href.clone()
                    };
                    out.push_str(&format!("<p>{}</p>", self.link(&target, xml_escape(title))));
                }
                Block::Rule => out.push_str("<hr/>"),
            }
        }
    }

    fn link(&self, href: &str, content: String) -> String {
        if let Some(target) = web_link(self.base, href) {
            format!(r#"<a href="{}">{content}</a>"#, xml_escape(&target))
        } else {
            content
        }
    }

    fn inlines(&self, items: &[Inline], out: &mut String) {
        for item in items {
            match item {
                Inline::Text { text, marks } => {
                    let mut content = xml_escape(text);
                    for (enabled, tag) in [
                        (marks.bold, "strong"),
                        (marks.italic, "em"),
                        (marks.underline, "u"),
                        (marks.strike, "s"),
                    ] {
                        if enabled {
                            content = format!("<{tag}>{content}</{tag}>");
                        }
                    }
                    if let Some(href) = &marks.link {
                        content = self.link(href, content);
                    }
                    out.push_str(&content);
                }
                Inline::Spoiler { title, content } => {
                    if !title.is_empty() {
                        out.push_str(&format!("<strong>{}</strong> ", xml_escape(title)));
                    }
                    self.inlines(content, out);
                }
                Inline::Timecode { text, .. } => out.push_str(&xml_escape(text)),
                Inline::Break => out.push_str("<br/>"),
                Inline::Image(pic) => {
                    if let Some(image) = self.images.get(&pic.url) {
                        out.push_str(image);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DownloadRow, TitleRow};
    use crate::library::CHAPTER_MARKER;
    use serde_json::{Value, json};
    use std::io::Read;

    const SITE: Site = Site::RanobeLib;
    const SLUG: &str = "42--kniga";

    struct LibraryBook {
        db: Db,
        files: Library,
        out: PathBuf,
    }

    impl LibraryBook {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("polka-epub-{}-{test}", std::process::id()));
            let db = Db::in_memory().unwrap();
            db.upsert_title(&TitleRow {
                site: SITE,
                slug: SLUG.into(),
                title_id: 42,
                name: "Книга <А & Б>".into(),
                cover_url: None,
                details: None,
                in_library: false,
            })
            .unwrap();
            Self {
                db,
                files: Library::new(dir.clone()),
                out: dir.join("book.epub"),
            }
        }

        fn add(&self, id: u64, order: Option<u64>, state: DownloadState, data: Value) -> PathBuf {
            self.add_in(None, id, order, state, data)
        }

        fn add_in(
            &self,
            branch: Option<u64>,
            id: u64,
            order: Option<u64>,
            state: DownloadState,
            data: Value,
        ) -> PathBuf {
            let job = Job::RanobeChapter {
                chapter_id: id,
                branch_id: branch,
                item_id: data["id"].as_u64(),
                volume: data["volume"].as_str().unwrap().into(),
                number: data["number"].as_str().unwrap().into(),
                item_number: order,
            };
            let path = self.files.job_path(SITE, SLUG, &job);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join(CHAPTER_MARKER), serde_json::to_vec(&data).unwrap()).unwrap();
            self.db
                .enqueue(&DownloadRow {
                    site: SITE,
                    slug: SLUG.into(),
                    item: job.item_key(),
                    label: String::new(),
                    sort: job.sort(),
                    state: DownloadState::Queued,
                    done: 0,
                    total: 0,
                    error: None,
                    path: path.to_str().unwrap().into(),
                    job: serde_json::to_string(&job).unwrap(),
                })
                .unwrap();
            self.db.set_state(SITE, SLUG, &job.item_key(), state, None).unwrap();
            path
        }

        fn export(&self) -> Result<ExportReport> {
            self.export_branch(None)
        }

        fn export_branch(&self, branch: Option<u64>) -> Result<ExportReport> {
            export_downloaded_branch(&self.db, &self.files, SLUG, branch, &self.out)
        }
    }

    impl Drop for LibraryBook {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.files.root());
        }
    }

    fn entry(zip: &mut zip::ZipArchive<File>, name: &str) -> String {
        let mut text = String::new();
        zip.by_name(name).unwrap().read_to_string(&mut text).unwrap();
        text
    }

    #[test]
    fn epub_contains_only_finished_chapters_in_server_order() {
        let test = LibraryBook::new("archive");
        // Вставлены в обратном порядке. Номер главы у двух томов совпадает.
        let data = json!({"id":22,"volume":"1","number":"1","name":"Вторая","content":"<p>Финал</p>"});
        test.add(22, Some(2), DownloadState::Done, data.clone());
        test.add(23, Some(3), DownloadState::Queued, data.clone());
        let unfinished = test.add(24, Some(4), DownloadState::Done, data);
        fs::remove_file(unfinished.join(CHAPTER_MARKER)).unwrap();
        let dir = test.add(
            11,
            Some(1),
            DownloadState::Done,
            json!({
                "id":11,"volume":"2","number":"1","name":"Первая & начало",
                "content":"<p>Текст <a href='/ru/help?a=1&amp;b=2'>ссылка</a></p><img src='/a'/><img src='/a'/>"
            }),
        );
        fs::write(dir.join("0001.gif"), b"GIF89a").unwrap();
        // Обложка в библиотеке всегда называется cover.jpg, даже если внутри PNG.
        fs::write(test.files.cover_path(SITE, SLUG), b"\x89PNG\r\n\x1a\n").unwrap();
        test.export().unwrap();

        let bytes = fs::read(&test.out).unwrap();
        assert_eq!(&bytes[28..30], &[0, 0]); // В локальном заголовке mimetype нет extra field.
        let mut zip = zip::ZipArchive::new(File::open(&test.out).unwrap()).unwrap();
        let mime = zip.by_index(0).unwrap();
        assert_eq!(
            (mime.name().unwrap().as_ref(), mime.compression()),
            ("mimetype", CompressionMethod::Stored)
        );
        drop(mime);
        assert_eq!(entry(&mut zip, "mimetype"), "application/epub+zip");
        assert!(entry(&mut zip, "META-INF/container.xml").contains(r#"full-path="content.opf""#));
        let package = entry(&mut zip, "content.opf");
        assert!(package.contains("Книга &lt;А &amp; Б&gt;"));
        assert!(package.contains(r#"href="images/cover.png" media-type="image/png" properties="cover-image""#));
        assert!(package.contains(r#"href="images/chapter-1-img-1.gif" media-type="image/gif""#));
        assert!(package.contains(r#"<itemref idref="chapter-1"/><itemref idref="chapter-2"/>"#));
        let toc = entry(&mut zip, "nav.xhtml");
        assert!(toc.contains(r#"<a href="chapter-1.xhtml">Том 2 Глава 1 – Первая &amp; начало</a>"#));
        assert!(toc.contains(r#"<a href="chapter-2.xhtml">Том 1 Глава 1 – Вторая</a>"#));
        assert!(!toc.contains("chapter-3"));
        let chapter = entry(&mut zip, "chapter-1.xhtml");
        assert_eq!(chapter.matches(r#"src="images/chapter-1-img-1.gif""#).count(), 2);
        assert!(chapter.contains(r#"href="https://ranobelib.me/ru/help?a=1&amp;b=2">ссылка</a>"#));
        assert!(
            !zip.file_names()
                .map(Result::unwrap)
                .any(|n| n.contains("img-2") || n.contains("chapter-3"))
        );
        assert_eq!(entry(&mut zip, "images/chapter-1-img-1.gif").as_bytes(), b"GIF89a");
    }

    fn no_temp_files(root: &Path) -> bool {
        !fs::read_dir(root)
            .unwrap()
            .any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".part"))
    }

    #[test]
    fn missing_and_unreadable_illustrations_are_skipped() {
        let test = LibraryBook::new("incomplete");
        let dir = test.add(
            7,
            None,
            DownloadState::Done,
            json!({
                "id":7, "volume":"1", "number":"2",
                "content":"<p>Здесь была картинка</p><img src='/gone.jpg'/><p>А здесь битая</p><img src='/broken.jpg'/>"
            }),
        );
        // Первой картинки нет вовсе, вторая не картинка.
        fs::write(dir.join("0001.jpg.part"), "часть".as_bytes()).unwrap();
        fs::write(dir.join("0002.jpg"), "<html>".as_bytes()).unwrap();
        fs::write(&test.out, b"old").unwrap();
        let report = test.export().unwrap();
        assert_eq!(
            report,
            ExportReport {
                chapters: 1,
                skipped_images: 2,
                branch: None,
            }
        );
        let mut zip = zip::ZipArchive::new(File::open(&test.out).unwrap()).unwrap();
        let chapter = entry(&mut zip, "chapter-1.xhtml");
        assert!(chapter.contains("А здесь битая") && !chapter.contains("<img"));
        assert!(!zip.file_names().map(Result::unwrap).any(|n| n.starts_with("images/")));
        assert!(no_temp_files(test.files.root()));
    }

    #[test]
    fn damaged_chapter_keeps_previous_book() {
        let test = LibraryBook::new("damaged");
        let dir = test.add(
            7,
            None,
            DownloadState::Done,
            json!({"id":7, "volume":"1", "number":"2"}),
        );
        fs::write(dir.join(CHAPTER_MARKER), b"{").unwrap();
        fs::write(&test.out, b"old").unwrap();
        let err = test.export().unwrap_err();
        assert!(format!("{err:#}").contains("не прочитать главу"));
        assert_eq!(fs::read(&test.out).unwrap(), b"old");
        assert!(no_temp_files(test.files.root()));
    }

    #[test]
    fn illustrations_follow_saved_map_not_position() {
        let test = LibraryBook::new("map");
        let dir = test.add(
            8,
            None,
            DownloadState::Done,
            json!({"id":8, "volume":"1", "number":"3",
                   "content":"<p>Первая</p><img src='/a.png'/><p>Вторая</p><img src='/b.png'/>"}),
        );
        // Картинка /a не скачалась, а файл 0001 принадлежит /b. По порядку он
        // достался бы /a.
        let images = crate::library::ChapterImages {
            files: [("https://ranobelib.me/b.png".to_string(), "0001.gif".to_string())].into(),
            missing: [("https://ranobelib.me/a.png".to_string(), "404".to_string())].into(),
            ..Default::default()
        };
        fs::write(
            dir.join(crate::library::IMAGES_FILE),
            serde_json::to_vec(&images).unwrap(),
        )
        .unwrap();
        fs::write(dir.join("0001.gif"), b"GIF89a").unwrap();
        assert_eq!(test.export().unwrap().skipped_images, 1);
        let mut zip = zip::ZipArchive::new(File::open(&test.out).unwrap()).unwrap();
        let chapter = entry(&mut zip, "chapter-1.xhtml");
        assert_eq!(chapter.matches("<img").count(), 1);
        assert!(chapter.find("Вторая").unwrap() < chapter.find("<img").unwrap());
    }

    /// Проверяет, что документ – правильный XML: один корень, теги закрыты по порядку,
    /// атрибуты разбираются, а ссылки только на встроенные сущности XML (`&nbsp;` без
    /// DTD уже ошибка).
    fn assert_well_formed(name: &str, text: &str) {
        use quick_xml::events::{BytesStart, Event};

        fn attributes(name: &str, tag: &BytesStart) {
            let mut attributes = tag.attributes();
            attributes.with_checks(true);
            for attribute in attributes {
                let attribute = attribute.unwrap_or_else(|e| panic!("{name}: {e}"));
                attribute
                    .normalized_value(quick_xml::XmlVersion::Explicit1_0)
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
            }
        }

        let mut reader = quick_xml::Reader::from_str(text);
        let (mut depth, mut roots) = (0i32, 0);
        loop {
            match reader.read_event() {
                Ok(Event::Start(tag)) => {
                    roots += i32::from(depth == 0);
                    depth += 1;
                    attributes(name, &tag);
                }
                Ok(Event::Empty(tag)) => {
                    roots += i32::from(depth == 0);
                    attributes(name, &tag);
                }
                Ok(Event::End(_)) => depth -= 1,
                Ok(Event::GeneralRef(entity)) => {
                    let entity = entity.decode().unwrap();
                    assert!(
                        matches!(&*entity, "amp" | "lt" | "gt" | "quot" | "apos") || entity.starts_with('#'),
                        "{name}: &{entity};"
                    );
                }
                Ok(Event::Eof) => break,
                Err(e) => panic!("{name}: {e} в позиции {}", reader.error_position()),
                Ok(_) => {}
            }
        }
        assert_eq!((depth, roots), (0, 1), "{name}");
    }

    #[test]
    fn every_document_in_book_is_well_formed_xml() {
        // Сама проверка ловит то, что должна.
        for broken in [
            "<p>&nbsp;</p>",
            "<a><b></a></b>",
            "<p>",
            "<p a='1' a='2'/>",
            "<a/><b/>",
            "<p>&</p>",
        ] {
            assert!(
                std::panic::catch_unwind(|| assert_well_formed("проверка", broken)).is_err(),
                "{broken}"
            );
        }
        let test = LibraryBook::new("xml");
        let html = concat!(
            "<p>Ссылка <a href='/ru/help?a=1&amp;b=2'>&lt;сюда&gt;</a> и \"кавычки\" \u{1}</p>",
            "<blockquote><p>Цитата</p></blockquote>",
            "<img src='/есть.png'/><img src='/нет.png'/>",
        );
        let dir = test.add(
            1,
            Some(1),
            DownloadState::Done,
            json!({"id":1,"volume":"1","number":"1","name":"Глава <1> & \"2\"","content":html}),
        );
        fs::write(dir.join("0001.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        let doc = json!({"type":"doc","content":[
            {"type":"heading","attrs":{"level":9},"content":[{"type":"text","text":"Заголовок & co"}]},
            {"type":"bulletList","content":[{"type":"listItem","content":[{"type":"paragraph","content":[
                {"type":"text","text":"пункт","marks":[{"type":"bold"},{"type":"link","attrs":{"href":"https://example.org/?q=1&x=<2>"}}]}
            ]}]}]},
            {"type":"spoilerBlock","attrs":{"visibleText":"Тайна & ответ"},"content":[{"type":"paragraph","content":[{"type":"hardBreak"}]}]},
            {"type":"horizontalRule"}
        ]});
        test.add(
            2,
            Some(2),
            DownloadState::Done,
            json!({"id":2,"volume":"1","number":"2","content":doc}),
        );
        fs::write(test.files.cover_path(SITE, SLUG), b"\xFF\xD8\xFF\xE0").unwrap();
        assert_eq!(test.export().unwrap().skipped_images, 1);
        let mut zip = zip::ZipArchive::new(File::open(&test.out).unwrap()).unwrap();
        let names: Vec<String> = zip.file_names().map(|n| n.unwrap().to_string()).collect();
        let xml: Vec<&String> = names
            .iter()
            .filter(|n| n.ends_with(".xhtml") || n.ends_with(".opf") || n.ends_with(".xml"))
            .collect();
        assert_eq!(xml.len(), 6, "{names:?}");
        for name in xml {
            assert_well_formed(name, &entry(&mut zip, name));
        }
        // Адрес книги – страница сайта, а не путь API.
        assert!(entry(&mut zip, "content.opf").contains("https://ranobelib.me/ru/book/42--kniga"));
    }

    #[test]
    fn book_follows_one_translation_per_chapter() {
        let test = LibraryBook::new("branches");
        let chapter = |id: u64, text: &str| json!({"id":id,"volume":"1","number":id.to_string(),"content":format!("<p>{text}</p>")});
        test.add_in(Some(5), 1, Some(1), DownloadState::Done, chapter(1, "Первая, ветка 5"));
        test.add_in(Some(9), 1, Some(1), DownloadState::Done, chapter(1, "Первая, ветка 9"));
        test.add_in(Some(5), 2, Some(2), DownloadState::Done, chapter(2, "Вторая, ветка 5"));
        assert_eq!(
            downloaded_branches(&test.db, SLUG).unwrap(),
            [(Some(5), 2), (Some(9), 1)]
        );
        let book = |test: &LibraryBook| {
            let mut zip = zip::ZipArchive::new(File::open(&test.out).unwrap()).unwrap();
            let names: Vec<String> = zip.file_names().map(|n| n.unwrap().to_string()).collect();
            let mut text = entry(&mut zip, "nav.xhtml");
            for name in names.iter().filter(|n| n.starts_with("chapter-")) {
                text += &entry(&mut zip, name);
            }
            text
        };
        // Без выбора – ветка, где скачано больше глав.
        let report = test.export().unwrap();
        assert_eq!((report.chapters, report.branch), (2, Some(5)));
        let text = book(&test);
        assert!(text.contains("Первая, ветка 5") && text.contains("Вторая, ветка 5"));
        assert!(!text.contains("ветка 9") && !text.contains("(ветка"));
        // Выбранная ветка: только её главы.
        let report = test.export_branch(Some(9)).unwrap();
        assert_eq!((report.chapters, report.branch), (1, Some(9)));
        let text = book(&test);
        assert!(text.contains("Первая, ветка 9") && !text.contains("ветка 5"));
        let err = test.export_branch(Some(77)).unwrap_err();
        assert!(format!("{err:#}").contains("в выбранном переводе нет"));
    }

    #[test]
    fn downloaded_book_is_found_by_number_or_address() {
        let test = LibraryBook::new("find");
        test.add(1, None, DownloadState::Done, json!({"id":1,"volume":"1","number":"1"}));
        for query in [
            SLUG,
            "42",
            " 42--staroe-nazvanie ",
            "https://ranobelib.me/ru/book/42--kniga?section=chapters",
            "https://ranobelib.me/ru/42--kniga/read/v1/c1/",
        ] {
            let found = find_downloaded(&test.db, query);
            if query.ends_with("/c1/") {
                assert!(found.is_err(), "{query}");
            } else {
                assert_eq!(found.unwrap(), SLUG, "{query}");
            }
        }
        let err = find_downloaded(&test.db, "43").unwrap_err();
        assert!(format!("{err:#}").contains("нет среди скачанного"));
    }

    #[test]
    fn xhtml_keeps_nested_formatting_spoilers_and_safe_links() {
        let doc = libsocial::rich::Doc::from_prosemirror(&json!({"type":"doc","content":[
            {"type":"heading","attrs":{"level":2},"content":[{"type":"text","text":"Начало"}]},
            {"type":"blockquote","content":[{"type":"orderedList","content":[{"type":"listItem","content":[
                {"type":"paragraph","content":[{"type":"text","text":"<текст>","marks":[{"type":"bold"},{"type":"italic"}]}]}
            ]}]}]},
            {"type":"spoilerBlock","attrs":{"visibleText":"Тайна"},"content":[{"type":"paragraph","content":[
                {"type":"spoilerInline","attrs":{"visibleText":"Ответ"},"content":[
                    {"type":"text","text":"здесь\u{0}","marks":[{"type":"link","attrs":{"href":"javascript:void(0)"}}]}
                ]},{"type":"hardBreak"}
            ]}]}
        ]}));
        let mut body = String::new();
        Renderer {
            images: &HashMap::new(),
            base: &SITE.title_url(SLUG),
        }
        .blocks(&doc.blocks, &mut body);
        assert!(body.contains("<h2>Начало</h2>"));
        assert!(
            body.contains("<blockquote><ol><li><p><em><strong>&lt;текст&gt;</strong></em></p></li></ol></blockquote>")
        );
        assert!(body.contains("<div><p><strong>Тайна</strong></p><p><strong>Ответ</strong> здесь�<br/></p></div>"));
        assert!(!body.contains("javascript"));
    }
}
