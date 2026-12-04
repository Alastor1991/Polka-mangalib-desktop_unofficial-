//! Форматированный текст сайта (`libsocial::rich::Doc`) в строки `RichBlock` для
//! разметки. Оформление внутри абзаца передаётся через Markdown, который понимает
//! `StyledText` в Slint, картинки идут отдельными строками.

use std::rc::Rc;

use libsocial::Site;
use libsocial::rich::{Block, Doc, Inline, Marks, Picture};
use slint::{Image, Model, ModelRc, StyledText, VecModel};

use super::RichBlock;
use super::images::{ImageReq, Images};

pub const KIND_TEXT: i32 = 0;
const KIND_HEADING: i32 = 1;
const KIND_IMAGE: i32 = 2;
const KIND_RULE: i32 = 3;
const KIND_LABEL: i32 = 4;

/// Документ в разметке вместе с картинками, которые ему нужны.
#[derive(Default)]
pub struct RichDoc {
    pub model: Rc<VecModel<RichBlock>>,
    /// Ключ картинки у строки `RichBlock` с тем же номером.
    keys: Vec<Option<String>>,
    reqs: Vec<Option<ImageReq>>,
}

impl RichDoc {
    /// Собирает строки документа. Картинки грузятся по мере надобности через `load_images`.
    pub fn new(doc: &Doc, site: Site) -> RichDoc {
        let mut out = RichDoc::default();
        let mut rows = Vec::new();
        for (index, block) in doc.blocks.iter().enumerate() {
            push_block(block, index as i32, 0, false, site, &mut rows, &mut out.reqs);
        }
        out.keys = out.reqs.iter().map(|r| r.as_ref().map(ImageReq::key)).collect();
        out.model.set_vec(rows);
        out
    }

    pub fn rc(&self) -> ModelRc<RichBlock> {
        ModelRc::from(self.model.clone())
    }

    /// Номер блока документа у строки разметки.
    pub fn source_of(&self, row: usize) -> Option<usize> {
        self.model.row_data(row).and_then(|r| usize::try_from(r.source).ok())
    }

    /// Первая строка, которая показывает блок документа `source`.
    pub fn row_of(&self, source: usize) -> Option<usize> {
        (0..self.model.row_count()).find(|&i| self.source_of(i) == Some(source))
    }

    /// Картинка у строки разметки, если строка – картинка.
    pub fn req_of(&self, row: usize) -> Option<&ImageReq> {
        self.reqs.get(row)?.as_ref()
    }

    /// Ставит в загрузку все картинки документа.
    pub fn load_images(&self, images: &mut Images) {
        for (row, req) in self.reqs.iter().enumerate() {
            if let Some(req) = req
                && let Some(picture) = images.request(req)
            {
                self.set_image(row, picture.image());
            }
        }
    }

    pub fn image_ready(&self, key: &str, image: &Image) {
        for (row, k) in self.keys.iter().enumerate() {
            if k.as_deref() == Some(key) {
                self.set_image(row, image.clone());
            }
        }
    }

    fn set_image(&self, row: usize, image: Image) {
        if let Some(mut block) = self.model.row_data(row) {
            block.image = image;
            block.has_image = true;
            self.model.set_row_data(row, block);
        }
    }
}

fn text_row(kind: i32, markdown: &str, source: i32, indent: i32, quote: bool) -> RichBlock {
    RichBlock {
        kind,
        text: styled(markdown),
        image: Image::default(),
        has_image: false,
        aspect: 0.0,
        indent,
        quote,
        source,
    }
}

/// Markdown в оформленный текст. Если разбор не удался, текст показывается как есть.
pub fn styled(markdown: &str) -> StyledText {
    StyledText::from_markdown(markdown).unwrap_or_else(|_| StyledText::from_plain_text(markdown))
}

fn image_row(picture: &Picture, site: Site, source: i32, indent: i32, quote: bool) -> (RichBlock, Option<ImageReq>) {
    let aspect = match (picture.width, picture.height) {
        (Some(w), Some(h)) if w > 0 => h as f32 / w as f32,
        _ => 0.6,
    };
    let req = image_req(picture, site);
    (
        RichBlock {
            kind: KIND_IMAGE,
            text: StyledText::default(),
            image: Image::default(),
            has_image: false,
            aspect,
            indent,
            quote,
            source,
        },
        req,
    )
}

/// Картинка из сети или с диска (у скачанных глав ранобэ адрес заменён путём).
fn image_req(picture: &Picture, site: Site) -> Option<ImageReq> {
    let url = picture.url.trim();
    if url.is_empty() {
        return None;
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Some(ImageReq::Url {
            site,
            url: url.to_string(),
        });
    }
    let path = std::path::Path::new(url);
    path.is_absolute().then(|| ImageReq::LocalPage(path.to_path_buf()))
}

#[allow(clippy::too_many_arguments)]
fn push_block(
    block: &Block,
    source: i32,
    indent: i32,
    quote: bool,
    site: Site,
    rows: &mut Vec<RichBlock>,
    reqs: &mut Vec<Option<ImageReq>>,
) {
    let mut push = |row: RichBlock, req: Option<ImageReq>, rows: &mut Vec<RichBlock>| {
        rows.push(row);
        reqs.push(req);
    };
    match block {
        Block::Paragraph(items) => {
            let (text, pictures) = inlines(items);
            if !text.trim().is_empty() {
                push(text_row(KIND_TEXT, &text, source, indent, quote), None, rows);
            }
            for p in pictures {
                let (row, req) = image_row(&p, site, source, indent, quote);
                push(row, req, rows);
            }
        }
        Block::Heading { content, .. } => {
            let (text, _) = inlines(content);
            push(
                text_row(KIND_HEADING, &format!("**{text}**"), source, indent, quote),
                None,
                rows,
            );
        }
        Block::Quote(inner) => {
            for b in inner {
                push_block(b, source, indent, true, site, rows, reqs);
            }
        }
        Block::Spoiler { title, blocks } => {
            let label = if title.trim().is_empty() {
                "Спойлер"
            } else {
                title.trim()
            };
            push(
                text_row(KIND_LABEL, &format!("*{}*", escape(label)), source, indent, quote),
                None,
                rows,
            );
            for b in blocks {
                push_block(b, source, indent + 1, quote, site, rows, reqs);
            }
        }
        Block::List { ordered, items } => {
            for (n, item) in items.iter().enumerate() {
                let marker = if *ordered {
                    format!("{}\\.", n + 1)
                } else {
                    "•".into()
                };
                let start = rows.len();
                for b in item {
                    push_block(b, source, indent + 1, quote, site, rows, reqs);
                }
                // Метка пункта встаёт перед его первым абзацем.
                match rows.get_mut(start) {
                    Some(first) if first.kind == KIND_TEXT => {
                        let text = first_text(item);
                        first.text = styled(&format!("{marker} {text}"));
                    }
                    _ => {
                        rows.insert(start, text_row(KIND_TEXT, &marker, source, indent + 1, quote));
                        reqs.insert(start, None);
                    }
                }
            }
        }
        Block::Images(pictures) => {
            for p in pictures {
                let (row, req) = image_row(p, site, source, indent, quote);
                push(row, req, rows);
            }
        }
        Block::Sticker(p) => {
            let (row, req) = image_row(p, site, source, indent, quote);
            push(row, req, rows);
        }
        Block::TitleCard { href, title } => {
            let text = format!("[{}]({})", escape(title), href.replace(')', "%29"));
            push(text_row(KIND_TEXT, &text, source, indent, quote), None, rows);
        }
        Block::Rule => push(text_row(KIND_RULE, "", source, indent, quote), None, rows),
    }
}

/// Текст первого абзаца пункта списка в Markdown.
fn first_text(item: &[Block]) -> String {
    match item.first() {
        Some(Block::Paragraph(items)) => inlines(items).0,
        _ => String::new(),
    }
}

/// Текст абзаца в Markdown и картинки, которые в нём встретились.
fn inlines(items: &[Inline]) -> (String, Vec<Picture>) {
    let mut out = String::new();
    let mut pictures = Vec::new();
    collect(items, &mut out, &mut pictures);
    (out, pictures)
}

fn collect(items: &[Inline], out: &mut String, pictures: &mut Vec<Picture>) {
    for item in items {
        match item {
            Inline::Text { text, marks } => out.push_str(&marked(text, marks)),
            // Жёсткий перенос строки в Markdown: обратная косая черта в конце.
            Inline::Break => out.push_str("\\\n"),
            Inline::Spoiler { content, .. } => collect(content, out, pictures),
            Inline::Timecode { text, secs } => {
                out.push_str(&format!("[{}](polka-time:{secs})", escape(text)));
            }
            Inline::Image(p) => pictures.push(p.clone()),
        }
    }
}

/// Кусок текста с оформлением. Пробелы по краям выносятся наружу: Markdown не
/// считает `** жирный**` оформлением.
fn marked(text: &str, marks: &Marks) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return text.to_string();
    }
    let lead = &text[..text.len() - text.trim_start().len()];
    let tail = &text[text.trim_end().len()..];
    let mut s = escape(trimmed);
    if marks.bold {
        s = format!("**{s}**");
    }
    if marks.italic {
        s = format!("*{s}*");
    }
    if marks.strike {
        s = format!("~~{s}~~");
    }
    if marks.underline {
        s = format!("<u>{s}</u>");
    }
    if let Some(link) = marks.link.as_deref().filter(|l| !l.is_empty()) {
        s = format!("[{s}]({})", link.replace(' ', "%20").replace(')', "%29"));
    }
    format!("{lead}{s}{tail}")
}

/// Экранирует знаки, которые Markdown понял бы как оформление.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        if c == '\n' {
            out.push(' ');
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_markdown_punctuation() {
        assert_eq!(escape("1. *звезда* [x]"), "1\\. \\*звезда\\* \\[x\\]");
    }

    #[test]
    fn marks_wrap_trimmed_text() {
        let marks = Marks {
            bold: true,
            ..Default::default()
        };
        assert_eq!(marked(" жирный ", &marks), " **жирный** ");
        let link = Marks {
            link: Some("https://a.b/(c)".into()),
            ..Default::default()
        };
        assert_eq!(marked("тут", &link), "[тут](https://a.b/(c%29)");
    }

    #[test]
    fn paragraph_with_image_gives_two_rows() {
        let doc = Doc {
            blocks: vec![Block::Paragraph(vec![
                Inline::Text {
                    text: "Текст".into(),
                    marks: Marks::default(),
                },
                Inline::Image(Picture {
                    url: "https://img/x.jpg".into(),
                    original: None,
                    width: Some(100),
                    height: Some(50),
                }),
            ])],
        };
        let rich = RichDoc::new(&doc, Site::RanobeLib);
        assert_eq!(rich.model.row_count(), 2);
        assert_eq!(rich.model.row_data(1).unwrap().kind, KIND_IMAGE);
        assert_eq!(rich.keys[1].as_deref(), Some("url:https://img/x.jpg"));
        assert_eq!(rich.row_of(0), Some(0));
    }
}
