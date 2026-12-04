//! Ранобэ (RanobeLib, `Site-Id: 3`): текст главы.
//!
//! Ранобэ живёт в том же API, что и манга: пути `/manga/...`, в ответах `model` равен
//! `"manga"`. У главы нет `pages`, вместо них `content`, и он бывает двух видов, причём
//! оба встречаются в одном тайтле: старые главы приходят строкой HTML (только `<p>` и
//! `<img>`), новые документом ProseMirror. Оба вида разбираются в `rich::Doc`.
//!
//! Ловушки:
//!
//! - у старых глав `attachments[].url` строится по нынешнему slug тайтла, а файл лежит
//!   под старым, так что адрес даёт 404 или 500. Рабочий адрес стоит в `src` самого
//!   HTML, поэтому для HTML-глав картинки берутся только оттуда. У новых глав путь
//!   строится по числовому id тайтла и рабочий, а в документе картинка названа только
//!   именем вложения, адрес надо искать в `attachments`;
//! - у каждого абзаца есть номер, нумерация общая по документу, с единицы, в том числе
//!   для абзацев внутри цитат и списков. Сайт пишет этот номер в закладку (`progress`) и
//!   прокручивает к нему по ссылке `?p=N`. `rich::Doc` номеров не хранит, поэтому глава
//!   держит их рядом: `spans` параллелен `doc.blocks`;
//! - пустой абзац нового вида – это `paragraph` без текста или только с `hardBreak`, он
//!   тоже получает номер;
//! - цитата `<blockquote>` в HTML режется целиком, а не по `<p>`, и получает номера
//!   абзацев внутри неё;
//! - список глав и ветки отдают общие `Client::chapters` и `Client::branches` с
//!   `Site::RanobeLib`; у лицензированных тайтлов список глав пуст, а сортировать
//!   главы надо по `Chapter::item_number`, а не по `number`: пролог бывает «0» или «0.1».

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bookmarks::Place;
use crate::client::Client;
use crate::error::{Error, Result};
use crate::models::{Chapter, Team};
use crate::rich::{Block, Doc, Inline, Picture};
use crate::serde_util::{lenient_vec, null_default, opt_u64_lenient, string_lenient, u64_lenient};
use crate::site::Site;

/// Домен сайта. Картинки глав лежат на нём же, а `Referer` у них проверяет любой домен сети.
pub const RANOBE_ORIGIN: &str = "https://ranobelib.me";

/// В каком виде сервер прислал текст главы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContentFormat {
    /// Строка HTML: старые главы.
    Html,
    /// Документ ProseMirror: новые главы.
    ProseMirror,
}

/// Картинка из `attachments`. Адрес `url` относительный, от домена сайта.
///
/// Верить ему можно только у глав с документом ProseMirror. У HTML-глав он строится по
/// нынешнему slug тайтла и часто не открывается, там нужен адрес из `src`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChapterAttachment {
    /// Имя вложения без расширения. На него ссылается узел `image` документа.
    #[serde(default, deserialize_with = "string_lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "string_lenient")]
    pub filename: String,
    #[serde(default, deserialize_with = "string_lenient")]
    pub extension: String,
    /// Размеры у старых глав нулевые.
    #[serde(default, deserialize_with = "u64_lenient")]
    pub width: u64,
    #[serde(default, deserialize_with = "u64_lenient")]
    pub height: u64,
    #[serde(default, deserialize_with = "string_lenient")]
    pub url: String,
    #[serde(default, rename = "previewUrl")]
    pub preview_url: Option<String>,
    #[serde(default, rename = "originalUrl")]
    pub original_url: Option<String>,
}

impl ChapterAttachment {
    /// Полный адрес оригинала. Для HTML-глав может не открываться, см. описание типа.
    pub fn original_address(&self) -> String {
        absolute_url(
            self.original_url
                .as_deref()
                .filter(|u| !u.is_empty())
                .unwrap_or(&self.url),
        )
    }
}

/// Какие номера абзацев лежат в одном блоке `Doc`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParagraphSpan {
    /// Номер первого абзаца блока, с единицы. Нуль, если в блоке абзацев нет.
    pub first: u32,
    /// Сколько абзацев в блоке: один у обычного, несколько у цитаты и списка.
    pub count: u32,
}

impl ParagraphSpan {
    pub const NONE: ParagraphSpan = ParagraphSpan { first: 0, count: 0 };

    pub fn contains(&self, paragraph: u32) -> bool {
        self.count > 0 && paragraph >= self.first && paragraph - self.first < self.count
    }
}

/// Глава ранобэ: заголовок и разобранный текст.
#[derive(Debug, Clone)]
pub struct RanobeChapter {
    /// Id перевода в ветке. Он нужен для закладки, отметки прочтения и комментариев.
    pub id: u64,
    /// Числовой id тайтла.
    pub manga_id: Option<u64>,
    pub volume: String,
    pub number: String,
    pub number_secondary: String,
    /// Пустая строка, если у главы нет названия.
    pub name: String,
    pub branch_id: Option<u64>,
    pub created_at: Option<String>,
    pub likes_count: u64,
    /// Лайк и прочтение приходят только вошедшему пользователю.
    pub is_liked: bool,
    pub is_viewed: bool,
    pub teams: Vec<Team>,
    pub format: ContentFormat,
    /// Сырой `content` как есть: строка или документ.
    pub content: Value,
    /// Текст главы. Картинки в нём уже с полными адресами.
    pub doc: Doc,
    /// Номера абзацев по блокам: параллелен `doc.blocks`.
    pub spans: Vec<ParagraphSpan>,
    pub attachments: Vec<ChapterAttachment>,
}

#[derive(Deserialize)]
struct RawChapter {
    #[serde(deserialize_with = "u64_lenient")]
    id: u64,
    #[serde(default, deserialize_with = "opt_u64_lenient")]
    manga_id: Option<u64>,
    #[serde(default, deserialize_with = "string_lenient")]
    volume: String,
    #[serde(default, deserialize_with = "string_lenient")]
    number: String,
    #[serde(default, deserialize_with = "string_lenient")]
    number_secondary: String,
    #[serde(default, deserialize_with = "string_lenient")]
    name: String,
    #[serde(default, deserialize_with = "opt_u64_lenient")]
    branch_id: Option<u64>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default, deserialize_with = "u64_lenient")]
    likes_count: u64,
    #[serde(default, deserialize_with = "null_default")]
    is_liked: bool,
    #[serde(default, deserialize_with = "null_default")]
    is_viewed: bool,
    #[serde(default, deserialize_with = "null_default")]
    teams: Vec<Team>,
    #[serde(default)]
    content: Value,
    #[serde(default, deserialize_with = "lenient_vec")]
    attachments: Vec<ChapterAttachment>,
}

impl RanobeChapter {
    /// Сверяет ответ с переводом из списка глав. Том и номер у разных глав могут совпасть.
    pub fn check_item_id(&self, item_id: Option<u64>) -> Result<()> {
        if let Some(expected) = item_id
            && self.id != expected
        {
            return Err(Error::Other(format!(
                "сервер вернул перевод {} вместо {expected}. Обновите список глав",
                self.id
            )));
        }
        Ok(())
    }

    /// Разбирает объект `data` ответа `GET /manga/{slug}/chapter`.
    pub fn from_value(data: &Value) -> Result<RanobeChapter> {
        let raw: RawChapter = serde_json::from_value(data.clone()).map_err(|source| Error::Decode {
            context: "ранобэ: глава".into(),
            source,
        })?;
        let (format, mut doc, spans) = parse_content(&raw.content, &raw.attachments);
        visit_pictures(&mut doc.blocks, &mut |picture| {
            if !picture.url.is_empty() {
                picture.url = absolute_url(&picture.url);
            }
            if let Some(url) = &mut picture.original
                && !url.is_empty()
            {
                *url = absolute_url(url);
            }
        });
        Ok(RanobeChapter {
            id: raw.id,
            manga_id: raw.manga_id,
            volume: raw.volume,
            number: raw.number,
            number_secondary: raw.number_secondary,
            name: raw.name,
            branch_id: raw.branch_id,
            created_at: raw.created_at,
            likes_count: raw.likes_count,
            is_liked: raw.is_liked,
            is_viewed: raw.is_viewed,
            teams: raw.teams,
            format,
            content: raw.content,
            doc,
            spans,
            attachments: raw.attachments,
        })
    }

    /// Подпись главы: «Том 1 Глава 0 – Пролог».
    pub fn title(&self) -> String {
        let base = format!("Том {} Глава {}", self.volume, self.number);
        match self.name.trim() {
            "" => base,
            name => format!("{base} – {name}"),
        }
    }

    /// Номер последнего абзаца. Нуль, если абзацев нет.
    pub fn paragraph_count(&self) -> u32 {
        self.spans
            .iter()
            .filter(|s| s.count > 0)
            .map(|s| s.first + s.count - 1)
            .max()
            .unwrap_or(0)
    }

    /// Индекс блока `doc.blocks`, в котором лежит абзац с этим номером. Если такого
    /// номера нет (пустой абзац старой главы сервер мог не прислать), берётся ближайший
    /// блок перед ним. `None`, если абзацев нет или номер раньше первого.
    pub fn block_of_paragraph(&self, paragraph: u32) -> Option<usize> {
        self.spans.iter().position(|s| s.contains(paragraph)).or_else(|| {
            self.spans
                .iter()
                .enumerate()
                .rfind(|(_, s)| s.count > 0 && s.first < paragraph)
                .map(|(i, _)| i)
        })
    }

    /// Все картинки главы по порядку появления, с готовыми полными адресами.
    pub fn pictures(&self) -> Vec<&Picture> {
        let mut out = Vec::new();
        collect_pictures(&self.doc.blocks, &mut out);
        out
    }

    /// Адреса картинок главы без повторов, для скачивания и офлайн-кэша. Картинку отдаёт
    /// `Client::fetch_bytes` с любым сайтом сети в `site`.
    pub fn image_urls(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.pictures()
            .into_iter()
            .map(image_url)
            .filter(|url| !url.is_empty() && seen.insert(*url))
            .map(str::to_owned)
            .collect()
    }

    /// Подставляет скачанный файл вместо превью и оригинала во всех вхождениях картинки.
    /// Ключи соответствуют адресам из `image_urls`.
    pub fn replace_image_urls(&mut self, files: &HashMap<String, String>) {
        visit_pictures(&mut self.doc.blocks, &mut |picture| {
            if let Some(file) = files.get(image_url(picture)) {
                picture.url.clone_from(file);
                picture.original = None;
            }
        });
    }

    /// Убирает картинки с этими адресами (ключи те же, что в `image_urls`). Блоки
    /// остаются на местах, чтобы `spans` не разошёлся с `doc.blocks`: стикер без
    /// картинки превращается в пустой ряд картинок, который ничего не рисует.
    pub fn remove_pictures(&mut self, urls: &HashSet<String>) {
        fn inlines(items: &mut Vec<Inline>, urls: &HashSet<String>) {
            items.retain(|item| !matches!(item, Inline::Image(p) if urls.contains(image_url(p))));
            for item in items {
                if let Inline::Spoiler { content, .. } = item {
                    inlines(content, urls);
                }
            }
        }
        fn blocks(list: &mut [Block], urls: &HashSet<String>) {
            for block in list {
                if let Block::Sticker(p) = block
                    && urls.contains(image_url(p))
                {
                    *block = Block::Images(Vec::new());
                    continue;
                }
                match block {
                    Block::Paragraph(items) | Block::Heading { content: items, .. } => inlines(items, urls),
                    Block::Quote(inner) | Block::Spoiler { blocks: inner, .. } => blocks(inner, urls),
                    Block::List { items, .. } => items.iter_mut().for_each(|item| blocks(item, urls)),
                    Block::Images(pictures) => pictures.retain(|p| !urls.contains(image_url(p))),
                    Block::Sticker(_) | Block::TitleCard { .. } | Block::Rule => {}
                }
            }
        }
        if !urls.is_empty() {
            blocks(&mut self.doc.blocks, urls);
        }
    }

    /// Место для закладки на абзац. Сайт кладёт в `progress` номер абзаца строкой.
    /// Сессия сохраняет это место при переходе или закрытии главы. Для автоотметки в начале
    /// главы она убирает `progress`. Порядковый номер главы берётся из `Chapter::item_number`.
    pub fn bookmark_place(&self, item_number: Option<u64>, paragraph: u32) -> Place {
        Place {
            item_id: self.id,
            item_number,
            progress: Some(paragraph.to_string()),
            player: None,
        }
    }
}

/// Номер абзаца из `progress` закладки ранобэ. `None` для пустого и нечислового значения.
pub fn paragraph_from_progress(progress: &str) -> Option<u32> {
    progress.trim().parse().ok().filter(|n| *n > 0)
}

/// Относительный адрес картинки превращает в полный. Адрес со своей схемой (`https:`,
/// `data:` и любой другой) остаётся как есть: приклеить к нему домен сайта значит
/// получить несуществующий путь. Что делать с не-http адресом, решает тот, кто качает.
fn absolute_url(url: &str) -> String {
    if has_scheme(url) {
        url.to_string()
    } else if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        format!("{RANOBE_ORIGIN}/{}", url.trim_start_matches('/'))
    }
}

/// Начинается ли адрес со схемы вида `data:` по правилам URL: буква, затем буквы,
/// цифры, `+`, `-` или `.` до двоеточия.
fn has_scheme(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Адрес картинки, который можно скачать: только `http` и `https`.
pub fn is_fetchable_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn parse_content(content: &Value, attachments: &[ChapterAttachment]) -> (ContentFormat, Doc, Vec<ParagraphSpan>) {
    // Документ иногда упакован в строку.
    let packed;
    let content = match content {
        Value::String(s) if s.trim_start().starts_with('{') => match serde_json::from_str::<Value>(s) {
            Ok(v @ Value::Object(_)) => {
                packed = v;
                &packed
            }
            _ => content,
        },
        _ => content,
    };
    match content {
        Value::Object(_) => {
            let (doc, spans) = build_prosemirror(content, attachments);
            (ContentFormat::ProseMirror, doc, spans)
        }
        Value::String(html) => {
            let (doc, spans) = build_html(html);
            (ContentFormat::Html, doc, spans)
        }
        _ => (ContentFormat::Html, Doc::default(), Vec::new()),
    }
}

// ---------------------------------------------------------------- ProseMirror

fn build_prosemirror(content: &Value, attachments: &[ChapterAttachment]) -> (Doc, Vec<ParagraphSpan>) {
    let mut blocks = Vec::new();
    let mut spans = Vec::new();
    let mut counter = 0u32;
    let nodes = content
        .get("content")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for node in nodes {
        // Считаем по исходному узлу: подмены ниже абзацев не добавляют.
        let count = count_paragraphs(node);
        let wrapped = json!({"type": "doc", "content": [resolve_node(node, attachments)]});
        let parsed = Doc::from_prosemirror(&wrapped).blocks;
        for (i, block) in parsed.into_iter().enumerate() {
            blocks.push(block);
            spans.push(if i == 0 && count > 0 {
                ParagraphSpan {
                    first: counter + 1,
                    count,
                }
            } else {
                ParagraphSpan::NONE
            });
        }
        counter += count;
    }
    (Doc { blocks }, spans)
}

fn count_paragraphs(node: &Value) -> u32 {
    let own = u32::from(node.get("type").and_then(Value::as_str) == Some("paragraph"));
    own + node
        .get("content")
        .and_then(Value::as_array)
        .map_or(0, |c| c.iter().map(count_paragraphs).sum())
}

/// Готовит узел для `Doc::from_prosemirror`: картинкам подставляет адреса из вложений,
/// кнопку превращает в ссылку, потому что `Doc` кнопок не знает.
fn resolve_node(node: &Value, attachments: &[ChapterAttachment]) -> Value {
    let kind = node.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "image" => resolve_image(node, attachments),
        "button" => {
            let attrs = node.get("attrs").unwrap_or(&Value::Null);
            let pick = |key: &str| {
                node.get(key)
                    .or_else(|| attrs.get(key))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let text = pick("text").or_else(|| pick("href")).unwrap_or_default();
            let marks =
                pick("href").map_or_else(Vec::new, |href| vec![json!({"type": "link", "attrs": {"href": href}})]);
            json!({"type": "paragraph", "content": [{"type": "text", "text": text, "marks": marks}]})
        }
        _ => {
            let mut out = node.clone();
            if let Some(children) = node.get("content").and_then(Value::as_array) {
                out["content"] = Value::Array(children.iter().map(|c| resolve_node(c, attachments)).collect());
            }
            out
        }
    }
}

fn resolve_image(node: &Value, attachments: &[ChapterAttachment]) -> Value {
    let attrs = node.get("attrs").unwrap_or(&Value::Null);
    let images: Vec<Value> = attrs
        .get("images")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry.get("image").and_then(Value::as_str)?;
            // Вложение, которого нет в списке, пропускаем: имени вместо адреса не отдаём.
            let att = attachments.iter().find(|a| a.name == name || a.filename == name)?;
            let shown = att.preview_url.as_deref().filter(|u| !u.is_empty()).unwrap_or(&att.url);
            Some(json!({
                "url": absolute_url(shown),
                "originalUrl": att.original_address(),
                "width": att.width,
                "height": att.height,
            }))
        })
        .collect();
    json!({"type": "image", "attrs": {"images": images}})
}

// ----------------------------------------------------------------------- HTML

fn build_html(html: &str) -> (Doc, Vec<ParagraphSpan>) {
    let mut blocks = Vec::new();
    let mut spans = Vec::new();
    for (span, chunk) in split_html(html) {
        for (i, block) in Doc::from_html(chunk).blocks.into_iter().enumerate() {
            blocks.push(block);
            spans.push(if i == 0 { span } else { ParagraphSpan::NONE });
        }
    }
    (Doc { blocks }, spans)
}

/// Режет HTML на абзацы `<p>`, цитаты `<blockquote>` и всё остальное между ними. Номер
/// абзаца берётся из `data-paragraph-index`, а если его нет, считается по порядку.
/// Обычно сервер присылает только `<p>` и `<img>` верхнего уровня. Цитата режется
/// целиком: если резать её по `<p>`, от неё остались бы пустая цитата и абзац
/// без рамки. Номера абзацев внутри цитаты достаются её блоку, как в документе
/// ProseMirror.
fn split_html(html: &str) -> Vec<(ParagraphSpan, &str)> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let (mut pos, mut seq) = (0usize, 0u32);
    loop {
        let p = find_tag(&lower, pos, "p");
        let quote = find_tag(&lower, pos, "blockquote");
        let (start, end, span) = match (p, quote) {
            (_, Some(q)) if p.is_none_or(|p| q < p) => {
                let end = quote_end(&lower, q);
                let mut first = None;
                let mut inner = q;
                while let Some(at) = find_tag(&lower[..end], inner, "p") {
                    let Some(tag_len) = lower[at..end].find('>') else {
                        break;
                    };
                    seq = paragraph_index(&lower[at..=at + tag_len]).unwrap_or(seq + 1);
                    first.get_or_insert(seq);
                    inner = at + tag_len;
                }
                let span = first.map_or(ParagraphSpan::NONE, |first| ParagraphSpan {
                    first,
                    count: seq.saturating_sub(first) + 1,
                });
                (q, end, span)
            }
            (Some(start), _) => {
                let Some(tag_len) = lower[start..].find('>') else {
                    break;
                };
                let open_end = start + tag_len;
                let end = lower[open_end..].find("</p>").map_or(html.len(), |i| open_end + i + 4);
                seq = paragraph_index(&lower[start..=open_end]).unwrap_or(seq + 1);
                (start, end, ParagraphSpan { first: seq, count: 1 })
            }
            _ => break,
        };
        if start > pos {
            out.push((ParagraphSpan::NONE, &html[pos..start]));
        }
        out.push((span, &html[start..end]));
        pos = end;
    }
    if pos < html.len() {
        out.push((ParagraphSpan::NONE, &html[pos..]));
    }
    out
}

/// Начало открывающего тега `<name` не раньше `from`. `<pre>` не считается за `<p>`.
fn find_tag(lower: &str, from: usize, name: &str) -> Option<usize> {
    let needle = format!("<{name}");
    let mut at = from;
    while let Some(rel) = lower.get(at..)?.find(&needle) {
        let start = at + rel;
        let next = lower.as_bytes().get(start + needle.len());
        if matches!(next, Some(b'>' | b' ' | b'\n' | b'\t' | b'\r' | b'/')) {
            return Some(start);
        }
        at = start + needle.len();
    }
    None
}

/// Конец цитаты, которая начинается в `start`, с учётом вложенных цитат. Если
/// закрывающего тега нет, цитата тянется до конца текста.
fn quote_end(lower: &str, start: usize) -> usize {
    let (mut depth, mut at) = (0u32, start);
    loop {
        let open = find_tag(lower, at, "blockquote");
        let close = lower[at..].find("</blockquote").map(|i| at + i);
        match (open, close) {
            (Some(o), Some(c)) if o < c => {
                depth += 1;
                at = o + "<blockquote".len();
            }
            (_, Some(c)) => {
                depth = depth.saturating_sub(1);
                at = c + "</blockquote".len();
                if depth == 0 {
                    return lower[at..].find('>').map_or(lower.len(), |i| at + i + 1);
                }
            }
            _ => return lower.len(),
        }
    }
}

fn paragraph_index(open_tag: &str) -> Option<u32> {
    let rest = &open_tag[open_tag.find("data-paragraph-index")? + "data-paragraph-index".len()..];
    let rest = rest.trim_start().strip_prefix('=')?.trim_start();
    let rest = rest.trim_start_matches(['"', '\'']);
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|n| *n > 0)
}

// ------------------------------------------------------------------- картинки

fn image_url(picture: &Picture) -> &str {
    picture
        .original
        .as_deref()
        .filter(|url| !url.is_empty())
        .unwrap_or(&picture.url)
}

fn visit_pictures(blocks: &mut [Block], visit: &mut impl FnMut(&mut Picture)) {
    fn inlines(items: &mut [Inline], visit: &mut impl FnMut(&mut Picture)) {
        for item in items {
            match item {
                Inline::Image(p) => visit(p),
                Inline::Spoiler { content, .. } => inlines(content, visit),
                _ => {}
            }
        }
    }
    for block in blocks {
        match block {
            Block::Paragraph(items) | Block::Heading { content: items, .. } => inlines(items, visit),
            Block::Quote(inner) | Block::Spoiler { blocks: inner, .. } => visit_pictures(inner, visit),
            Block::List { items, .. } => items.iter_mut().for_each(|i| visit_pictures(i, visit)),
            Block::Images(pictures) => pictures.iter_mut().for_each(&mut *visit),
            Block::Sticker(p) => visit(p),
            Block::TitleCard { .. } | Block::Rule => {}
        }
    }
}

fn collect_pictures<'a>(blocks: &'a [Block], out: &mut Vec<&'a Picture>) {
    fn inlines<'a>(items: &'a [Inline], out: &mut Vec<&'a Picture>) {
        for item in items {
            match item {
                Inline::Image(p) => out.push(p),
                Inline::Spoiler { content, .. } => inlines(content, out),
                _ => {}
            }
        }
    }
    for block in blocks {
        match block {
            Block::Paragraph(items) | Block::Heading { content: items, .. } => inlines(items, out),
            Block::Quote(inner) | Block::Spoiler { blocks: inner, .. } => collect_pictures(inner, out),
            Block::List { items, .. } => items.iter().for_each(|i| collect_pictures(i, out)),
            Block::Images(pictures) => out.extend(pictures),
            Block::Sticker(picture) => out.push(picture),
            Block::TitleCard { .. } | Block::Rule => {}
        }
    }
}

// --------------------------------------------------------------------- запросы

impl Client {
    /// Глава ранобэ по тому и номеру из списка глав. `branch_id` берётся из
    /// `ChapterBranch::branch_id`; у части тайтлов он `null`, тогда передают `None`.
    /// Закрытая глава отвечает так же, как у манги: ошибкой.
    pub async fn ranobe_chapter(
        &self,
        slug_url: &str,
        volume: &str,
        number: &str,
        branch_id: Option<u64>,
    ) -> Result<RanobeChapter> {
        let data = self.ranobe_chapter_data(slug_url, volume, number, branch_id).await?;
        RanobeChapter::from_value(&data)
    }

    /// Возвращает исходный объект `data`, который загрузчик сохраняет вместе с иллюстрациями.
    pub async fn ranobe_chapter_data(
        &self,
        slug_url: &str,
        volume: &str,
        number: &str,
        branch_id: Option<u64>,
    ) -> Result<Value> {
        let mut query = vec![("volume", volume.to_string()), ("number", number.to_string())];
        if let Some(branch) = branch_id {
            query.push(("branch_id", branch.to_string()));
        }
        self.get_data(Site::RanobeLib, &format!("manga/{slug_url}/chapter"), &query)
            .await
    }

    /// То же по главе из списка `Client::chapters` с `Site::RanobeLib`.
    pub async fn ranobe_chapter_of(
        &self,
        slug_url: &str,
        chapter: &Chapter,
        branch_id: Option<u64>,
    ) -> Result<RanobeChapter> {
        let text = self
            .ranobe_chapter(slug_url, &chapter.volume, &chapter.number, branch_id)
            .await?;
        text.check_item_id(chapter.branch(branch_id).map(|branch| branch.id))?;
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn att(name: &str, dir: &str) -> Value {
        json!({"name": name, "filename": format!("{name}.png"), "extension": "png", "width": 100, "height": 50,
               "url": format!("/uploads/ranobe/{dir}/{name}.png"),
               "previewUrl": format!("/uploads/ranobe/{dir}/{name}.png"),
               "originalUrl": format!("/uploads/ranobe/{dir}/{name}.png")})
    }

    #[test]
    fn html_numbers_and_images() {
        let html = concat!(
            "<img loading=\"lazy\" src=\"https://ranobelib.me/uploads/ranobe/old-slug/chapters/5/a.jpg\" />",
            "<p data-paragraph-index=\"1\">Пролог</p>",
            "<p data-paragraph-index=\"2\">строка\nс переносом &amp; ещё</p>",
            "<p data-paragraph-index=\"3\"></p>",
            "<img src=\"/uploads/ranobe/old-slug/chapters/5/b.jpg\">",
            "<p data-paragraph-index=\"4\">конец</p>",
        );
        let data = json!({"id": 5, "manga_id": 9, "volume": "1", "number": "0", "content": html,
            "attachments": [{"name": "a", "filename": "a.jpg", "extension": "jpg", "width": 0, "height": 0,
                             "url": "/uploads/ranobe/WRONG-slug/chapters/5/a.jpg"}]});
        let ch = RanobeChapter::from_value(&data).unwrap();
        assert_eq!(ch.format, ContentFormat::Html);
        assert_eq!(ch.doc.blocks.len(), ch.spans.len());
        // Адреса из src, а не из attachments.
        assert_eq!(
            ch.image_urls(),
            [
                "https://ranobelib.me/uploads/ranobe/old-slug/chapters/5/a.jpg",
                "https://ranobelib.me/uploads/ranobe/old-slug/chapters/5/b.jpg"
            ]
        );
        assert_eq!(ch.paragraph_count(), 4);
        let at = |n| ch.block_of_paragraph(n).map(|i| &ch.doc.blocks[i]);
        let Some(Block::Paragraph(inl)) = at(2) else {
            panic!("нет абзаца 2")
        };
        assert!(matches!(&inl[0], Inline::Text { text, .. } if text == "строка с переносом & ещё"));
        // Пустой абзац 3 остаётся своим блоком, чтобы номера не съезжали.
        assert_ne!(ch.block_of_paragraph(3), ch.block_of_paragraph(2));
        assert!(matches!(at(3), Some(Block::Paragraph(i)) if i.is_empty()));
        // Номера за концом главы ведут к последнему абзацу.
        assert_eq!(ch.block_of_paragraph(99), ch.block_of_paragraph(4));
        let text = ch.doc.plain_text();
        assert!(text.starts_with("Пролог\n\nстрока с переносом & ещё") && text.ends_with("конец"));
    }

    #[test]
    fn html_quote_keeps_its_paragraphs() {
        let html = concat!(
            "<p>до</p>",
            "<blockquote><p data-paragraph-index=\"2\">цитата</p><blockquote><p>вложенная</p></blockquote></blockquote>",
            "<pre>код</pre>",
            "<p>после</p>",
            "<blockquote>без абзацев</blockquote>",
        );
        let ch = RanobeChapter::from_value(&json!({"id": 1, "content": html})).unwrap();
        assert_eq!(ch.doc.blocks.len(), ch.spans.len());
        let quote = ch.block_of_paragraph(2).unwrap();
        let Block::Quote(inner) = &ch.doc.blocks[quote] else {
            panic!("цитата не стала блоком цитаты: {:?}", ch.doc.blocks[quote])
        };
        assert!(
            matches!(&inner[0], Block::Paragraph(i) if matches!(&i[0], Inline::Text { text, .. } if text == "цитата"))
        );
        assert_eq!(ch.spans[quote], ParagraphSpan { first: 2, count: 2 });
        assert_eq!(ch.block_of_paragraph(3), Some(quote));
        // Пустых цитат от разрезанной по `<p>` цитаты нет.
        let empty_quotes = ch
            .doc
            .blocks
            .iter()
            .filter(|b| matches!(b, Block::Quote(inner) if inner.is_empty()))
            .count();
        assert_eq!(empty_quotes, 0);
        let after = ch.block_of_paragraph(4).unwrap();
        assert!(
            matches!(&ch.doc.blocks[after], Block::Paragraph(i) if matches!(&i[0], Inline::Text { text, .. } if text == "после"))
        );
        assert_eq!(ch.paragraph_count(), 4);
        assert!(ch.doc.plain_text().contains("без абзацев"));
    }

    #[test]
    fn foreign_schemes_are_not_glued_to_site() {
        let html = concat!(
            "<img src=\"data:image/svg+xml;base64,PHN2Zy8+\">",
            "<img src=\"//cdn.example.org/a.png\">",
            "<img src=\"uploads/a:b.png\">",
            "<p>текст</p>",
        );
        let ch = RanobeChapter::from_value(&json!({"id": 1, "content": html})).unwrap();
        assert_eq!(
            ch.image_urls(),
            [
                "data:image/svg+xml;base64,PHN2Zy8+",
                "https://cdn.example.org/a.png",
                "https://ranobelib.me/uploads/a:b.png"
            ]
        );
        assert!(!is_fetchable_url(&ch.image_urls()[0]));
        assert!(is_fetchable_url("HTTPS://ranobelib.me/a.png"));
        assert!(is_fetchable_url(&ch.image_urls()[1]));
    }

    #[test]
    fn removed_pictures_keep_paragraph_numbers() {
        let data = json!({"id": 6, "content": {"type": "doc", "content": [
            {"type": "image", "attrs": {"images": [{"image": "a"}, {"image": "b"}]}},
            {"type": "paragraph", "content": [{"type": "text", "text": "один"}]},
            {"type": "sticker", "attrs": {"stickers": [{"id": 5, "sticker_pack_id": 3, "name": "moon", "extension": "png"}]}},
            {"type": "blockquote", "content": [{"type": "image", "attrs": {"images": [{"image": "a"}]}}, {"type": "paragraph"}]}
        ]}, "attachments": [att("a", "1/chapters/6"), att("b", "1/chapters/6")]});
        let mut ch = RanobeChapter::from_value(&data).unwrap();
        let urls = ch.image_urls();
        assert_eq!(urls.len(), 3);
        let before = ch.spans.clone();
        let gone: HashSet<String> = [urls[0].clone(), urls[2].clone()].into();
        ch.remove_pictures(&gone);
        assert_eq!(ch.spans, before);
        assert_eq!(ch.doc.blocks.len(), ch.spans.len());
        assert_eq!(ch.image_urls(), [urls[1].clone()]);
        assert!(matches!(&ch.doc.blocks[2], Block::Images(p) if p.is_empty()));
        assert!(matches!(
            ch.doc.blocks[ch.block_of_paragraph(2).unwrap()],
            Block::Quote(_)
        ));
    }

    #[test]
    fn html_without_index_counts_in_order() {
        let (_, spans) = build_html("<p>один</p><p>два</p><p data-paragraph-index=\"7\">семь</p><p>восемь</p>");
        let firsts: Vec<u32> = spans.iter().map(|s| s.first).collect();
        assert_eq!(firsts, [1, 2, 7, 8]);
    }

    #[test]
    fn prosemirror_images_come_from_attachments() {
        let data = json!({"id": 6, "volume": "14", "number": "531",
            "content": {"type": "doc", "content": [
                {"type": "heading", "attrs": {"level": 3}, "content": [{"type": "text", "text": "Заголовок"}]},
                {"type": "paragraph", "content": [{"type": "text", "text": "один"}]},
                {"type": "image", "attrs": {"images": [{"image": "img-1"}], "description": null}},
                {"type": "paragraph", "content": [{"type": "hardBreak"}]},
                {"type": "blockquote", "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "цитата", "marks": [{"type": "italic"}]}]},
                    {"type": "paragraph"}
                ]},
                {"type": "paragraph", "content": [{"type": "text", "text": "после"}]}
            ]},
            "attachments": [att("img-1", "14841/chapters/6")]});
        let ch = RanobeChapter::from_value(&data).unwrap();
        assert_eq!(ch.format, ContentFormat::ProseMirror);
        assert_eq!(ch.doc.blocks.len(), ch.spans.len());
        assert_eq!(
            ch.image_urls(),
            ["https://ranobelib.me/uploads/ranobe/14841/chapters/6/img-1.png"]
        );
        // Заголовок и картинка абзацев не добавляют: один, пустой, два в цитате, последний.
        assert_eq!(ch.paragraph_count(), 5);
        let quote = ch.block_of_paragraph(3).unwrap();
        assert!(matches!(ch.doc.blocks[quote], Block::Quote(_)));
        assert_eq!(ch.spans[quote], ParagraphSpan { first: 3, count: 2 });
        assert_eq!(ch.block_of_paragraph(4), Some(quote));
        let last = ch.block_of_paragraph(5).unwrap();
        assert!(
            matches!(&ch.doc.blocks[last], Block::Paragraph(i) if matches!(&i[0], Inline::Text { text, .. } if text == "после"))
        );
        let pic = ch.pictures()[0];
        assert_eq!((pic.width, pic.height), (Some(100), Some(50)));
    }

    #[test]
    fn prosemirror_image_without_attachment_is_dropped() {
        let data = json!({"id": 1, "content": {"type": "doc", "content": [
            {"type": "image", "attrs": {"images": [{"image": "нет-такого"}]}},
            {"type": "paragraph", "content": [{"type": "text", "text": "текст"}]}
        ]}, "attachments": []});
        let ch = RanobeChapter::from_value(&data).unwrap();
        assert!(ch.image_urls().is_empty());
        assert_eq!(ch.doc.blocks.len(), ch.spans.len());
        assert_eq!(ch.block_of_paragraph(1), Some(0));
    }

    #[test]
    fn prosemirror_packed_into_string() {
        let packed =
            json!({"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "я"}]}]})
                .to_string();
        let ch = RanobeChapter::from_value(&json!({"id": 1, "content": packed})).unwrap();
        assert_eq!(ch.format, ContentFormat::ProseMirror);
        assert_eq!(ch.doc.plain_text(), "я");
    }

    #[test]
    fn button_becomes_link_without_number() {
        let data = json!({"id": 1, "content": {"type": "doc", "content": [
            {"type": "button", "attrs": {"text": "Читать", "href": "https://example.org"}},
            {"type": "paragraph", "content": [{"type": "text", "text": "текст"}]}
        ]}});
        let ch = RanobeChapter::from_value(&data).unwrap();
        assert_eq!(ch.doc.blocks.len(), 2);
        assert_eq!(ch.spans[0], ParagraphSpan::NONE);
        assert_eq!(ch.spans[1], ParagraphSpan { first: 1, count: 1 });
        let Block::Paragraph(inl) = &ch.doc.blocks[0] else {
            panic!("кнопка не стала абзацем")
        };
        let Inline::Text { marks, .. } = &inl[0] else { panic!() };
        assert_eq!(marks.link.as_deref(), Some("https://example.org"));
    }

    #[test]
    fn empty_or_missing_content() {
        let ch = RanobeChapter::from_value(&json!({"id": 1, "content": null})).unwrap();
        assert!(ch.doc.is_empty());
        assert_eq!(ch.paragraph_count(), 0);
        assert_eq!(ch.block_of_paragraph(1), None);
    }

    #[test]
    fn progress_and_place() {
        assert_eq!(paragraph_from_progress(" 17 "), Some(17));
        assert_eq!(paragraph_from_progress(""), None);
        assert_eq!(paragraph_from_progress("0"), None);
        let ch = RanobeChapter::from_value(&json!({"id": 42, "content": ""})).unwrap();
        let place = ch.bookmark_place(Some(3), 17);
        assert_eq!(
            (place.item_id, place.progress.as_deref(), place.item_number),
            (42, Some("17"), Some(3))
        );
    }

    #[test]
    fn title_formatting() {
        let ch = RanobeChapter::from_value(&json!({"id": 1, "volume": 1, "number": "0", "name": " Пролог "})).unwrap();
        assert_eq!(ch.title(), "Том 1 Глава 0 – Пролог");
        let ch = RanobeChapter::from_value(&json!({"id": 1, "volume": "2", "number": "5", "name": ""})).unwrap();
        assert_eq!(ch.title(), "Том 2 Глава 5");
    }
}
