//! Общие помощники для моделей Slint: списки, карточки тайтлов, состояние списка.

use std::rc::Rc;

use libsocial::Site;
use libsocial::models::TitleShort;
use slint::{Image, Model, ModelRc, SharedString, VecModel};

use super::images::{ImageReq, Images};
use super::{ListState, TitleCardData};

/// Модель из строк.
pub fn strings<I, S>(items: I) -> ModelRc<SharedString>
where
    I: IntoIterator<Item = S>,
    S: Into<SharedString>,
{
    ModelRc::new(VecModel::from(items.into_iter().map(Into::into).collect::<Vec<_>>()))
}

/// Сетка карточек, которая знает, какая обложка у какой строки: когда обложка
/// загрузится, её надо поставить в нужные строки.
pub struct CardList {
    pub model: Rc<VecModel<TitleCardData>>,
    keys: Vec<Option<String>>,
}

impl Default for CardList {
    fn default() -> Self {
        CardList {
            model: Rc::new(VecModel::default()),
            keys: Vec::new(),
        }
    }
}

impl CardList {
    pub fn rc(&self) -> ModelRc<TitleCardData> {
        ModelRc::from(self.model.clone())
    }

    pub fn clear(&mut self) {
        self.model.set_vec(Vec::new());
        self.keys.clear();
    }

    /// Добавляет карточку. Обложку берёт из памяти или ставит в загрузку.
    pub fn push(&mut self, images: &mut Images, mut card: TitleCardData, cover: Option<ImageReq>) {
        if let Some(req) = &cover
            && let Some(picture) = images.request(req)
        {
            card.cover = picture.image();
            card.has_cover = true;
        }
        self.keys.push(cover.map(|r| r.key()));
        self.model.push(card);
    }

    /// Обложка загрузилась: ставим её во все строки с этим ключом.
    pub fn image_ready(&self, key: &str, image: &Image) {
        for (row, k) in self.keys.iter().enumerate() {
            if k.as_deref() == Some(key)
                && let Some(mut card) = self.model.row_data(row)
            {
                card.cover = image.clone();
                card.has_cover = true;
                self.model.set_row_data(row, card);
            }
        }
    }
}

/// Карточка тайтла из каталога, ленты или поиска.
pub fn title_card(t: &TitleShort) -> TitleCardData {
    let kind = t.kind.as_ref().map(|k| k.label.as_str()).unwrap_or("");
    let rating = t
        .rating
        .as_ref()
        .filter(|r| r.average > 0.0)
        .map(|r| format!("★ {:.1}", r.average))
        .unwrap_or_default();
    let badge = t
        .age_restriction
        .as_ref()
        .filter(|a| a.label.contains("18"))
        .map(|a| a.label.clone())
        .unwrap_or_default();
    TitleCardData {
        name: t.display_name().into(),
        meta: format!("{kind} {rating}").trim().into(),
        badge: badge.into(),
        cover: Image::default(),
        has_cover: false,
    }
}

/// Обложка карточки тайтла: маленькая, если сервер её дал.
pub fn cover_req(site: Site, t: &TitleShort) -> Option<ImageReq> {
    let url = t.cover.thumbnail.as_deref().or(t.cover.best())?;
    Some(ImageReq::Url {
        site,
        url: url.to_string(),
    })
}

pub struct ListStatus<'a> {
    pub loading: bool,
    pub error: Option<&'a str>,
    pub has_more: bool,
    pub empty: bool,
    pub empty_text: &'a str,
}

pub fn list_state(s: ListStatus<'_>) -> ListState {
    ListState {
        loading: s.loading,
        error: s.error.unwrap_or_default().into(),
        has_more: s.has_more,
        empty: s.empty,
        empty_text: s.empty_text.into(),
    }
}

/// `2026-10-13T17:05:00.000000Z` → `13.10.2026`.
pub fn short_date(iso: &str) -> String {
    let date = iso.get(..10).unwrap_or(iso);
    let parts: Vec<&str> = date.split('-').collect();
    match parts.as_slice() {
        [y, m, d] => format!("{d}.{m}.{y}"),
        _ => date.to_string(),
    }
}

/// Секунды как `12:34` или `1:02:03`.
pub fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_clock() {
        assert_eq!(short_date("2026-10-13T17:05:00.000000Z"), "13.10.2026");
        assert_eq!(short_date("бред"), "бред");
        assert_eq!(clock(75), "1:15");
        assert_eq!(clock(3723), "1:02:03");
    }
}
