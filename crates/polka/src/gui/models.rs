//! Общие помощники для моделей Slint: списки, карточки тайтлов, состояние списка.

use std::rc::Rc;

use libsocial::Site;
use libsocial::models::TitleShort;
use slint::{Image, Model, ModelRc, SharedString, VecModel};

use super::images::{ImageReq, Images};
use super::{ListState, RowData, TitleCardData};

/// Модель из строк.
pub fn strings<I, S>(items: I) -> ModelRc<SharedString>
where
    I: IntoIterator<Item = S>,
    S: Into<SharedString>,
{
    ModelRc::new(VecModel::from(items.into_iter().map(Into::into).collect::<Vec<_>>()))
}

/// Строка модели с одной картинкой: обложкой, аватаром, превью.
pub trait WithImage: Clone + 'static {
    fn set_image(&mut self, image: Image);
}

impl WithImage for TitleCardData {
    fn set_image(&mut self, image: Image) {
        self.cover = image;
        self.has_cover = true;
    }
}

impl WithImage for RowData {
    fn set_image(&mut self, image: Image) {
        self.image = image;
        self.has_image = true;
    }
}

/// Список, который знает, какая картинка у какой строки: когда картинка
/// загрузится, её надо поставить в нужные строки.
pub struct ImageList<T: WithImage> {
    pub model: Rc<VecModel<T>>,
    keys: Vec<Option<String>>,
}

/// Сетка карточек тайтлов.
pub type CardList = ImageList<TitleCardData>;
/// Строки со значком: новости, люди, темы форума.
pub type RowList = ImageList<RowData>;

impl<T: WithImage> Default for ImageList<T> {
    fn default() -> Self {
        ImageList {
            model: Rc::new(VecModel::default()),
            keys: Vec::new(),
        }
    }
}

impl<T: WithImage> ImageList<T> {
    pub fn rc(&self) -> ModelRc<T> {
        ModelRc::from(self.model.clone())
    }

    /// Сколько строк в списке.
    pub fn count(&self) -> usize {
        self.keys.len()
    }

    pub fn clear(&mut self) {
        self.model.set_vec(Vec::new());
        self.keys.clear();
    }

    /// Добавляет строку. Картинку берёт из памяти или ставит в загрузку.
    pub fn push(&mut self, images: &mut Images, mut row: T, image: Option<ImageReq>) {
        if let Some(req) = &image
            && let Some(picture) = images.request(req)
        {
            row.set_image(picture.image());
        }
        self.keys.push(image.map(|r| r.key()));
        self.model.push(row);
    }

    /// Меняет строку, не трогая её картинку.
    pub fn update(&self, index: usize, f: impl FnOnce(&mut T)) {
        if let Some(mut row) = self.model.row_data(index) {
            f(&mut row);
            self.model.set_row_data(index, row);
        }
    }

    /// Картинка загрузилась: ставим её во все строки с этим ключом.
    pub fn image_ready(&self, key: &str, image: &Image) {
        for (row, k) in self.keys.iter().enumerate() {
            if k.as_deref() == Some(key)
                && let Some(mut data) = self.model.row_data(row)
            {
                data.set_image(image.clone());
                self.model.set_row_data(row, data);
            }
        }
    }
}

/// Карточка тайтла из каталога, ленты или поиска.
pub fn title_card(t: &TitleShort) -> TitleCardData {
    let kind = t.kind.as_ref().map(|k| k.label.as_str()).unwrap_or("");
    let rating = t.rating.as_ref().filter(|r| r.average > 0.0);
    let rating_label = rating
        .map(|r| format!("★ {:.1}", r.average).replace('.', ","))
        .unwrap_or_default();
    let score = rating.map(|r| {
        r.average_formatted
            .clone()
            .unwrap_or_else(|| format!("{:.1}", r.average))
    });
    let badge = t
        .age_restriction
        .as_ref()
        .filter(|a| a.label.contains("18"))
        .map(|a| a.label.clone())
        .unwrap_or_default();
    TitleCardData {
        kind: kind.into(),
        score: score.unwrap_or_default().into(),
        name: t.display_name().into(),
        meta: [kind, rating_label.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
            .into(),
        badge: badge.into(),
        ..Default::default()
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

/// Время сервера (`2026-10-13T17:05:00.000000Z`, UTC) в секундах Unix.
pub fn iso_secs(iso: &str) -> Option<u64> {
    let year: i64 = iso.get(0..4)?.parse().ok()?;
    let month: i64 = iso.get(5..7)?.parse().ok()?;
    let day: i64 = iso.get(8..10)?.parse().ok()?;
    let (hour, minute, second): (i64, i64, i64) = match iso.get(11..19) {
        Some(t) => (
            t.get(0..2)?.parse().ok()?,
            t.get(3..5)?.parse().ok()?,
            t.get(6..8)?.parse().ok()?,
        ),
        None => (0, 0, 0),
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Дни от 1970-01-01 по григорианскому календарю (алгоритм Говарда Хиннанта).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + hour * 3600 + minute * 60 + second).ok()
}

/// «5 мин назад», «3 ч назад», «вчера», дальше дата. Не зависит от часового пояса.
pub fn ago(iso: &str, now: u64) -> String {
    let Some(at) = iso_secs(iso) else {
        return short_date(iso);
    };
    let d = now.saturating_sub(at);
    match d {
        0..60 => "только что".into(),
        60..3600 => format!("{} мин назад", d / 60),
        3600..86400 => format!("{} ч назад", d / 3600),
        86400..172800 => "вчера".into(),
        172800..604800 => format!("{} дн. назад", d / 86400),
        _ => short_date(iso),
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
        assert_eq!(iso_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_secs("2026-10-13T17:05:00.000000Z"), Some(1_791_911_100));
        let at = 1_791_911_100;
        assert_eq!(ago("2026-10-13T17:05:00Z", at + 30), "только что");
        assert_eq!(ago("2026-10-13T17:05:00Z", at + 7200), "2 ч назад");
        assert_eq!(ago("2026-10-13T17:05:00Z", at + 30 * 86400), "13.10.2026");
    }
}
