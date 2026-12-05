//! Карточки и строки главной. Адрес строки хранится рядом с её моделью.

use libsocial::Site;
use libsocial::feeds::{FeedTitle, HomeReview, NewsItem, TopGroup};
use libsocial::models::TitleShort;
use polka_core::feeds::Home;

use super::super::images::{ImageReq, Images};
use super::super::models::{self, CardList, RowList};
use super::super::{HomeBlock, Route, RowData, TitleCardData};

#[derive(Clone)]
pub(super) enum Action {
    Page(Route),
    Article { slug: String, heading: String },
    Review { id: u64, heading: String },
}

impl Action {
    pub fn article(item: &NewsItem) -> Self {
        Self::Article {
            slug: item.slug_url.clone(),
            heading: item.title.clone(),
        }
    }

    pub fn title(site: Site, title: &TitleShort) -> Self {
        Self::Page(Route::Title(title.site().unwrap_or(site), title.slug_url.clone()))
    }
}

#[derive(Default)]
pub(super) struct Block {
    pub data: HomeBlock,
    pub cards: CardList,
    pub rows: RowList,
    pub actions: Vec<Action>,
}

impl Block {
    fn new(heading: &str) -> Self {
        Self {
            data: HomeBlock {
                heading: heading.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn card(&mut self, images: &mut Images, site: Site, title: &TitleShort, card: TitleCardData) {
        self.cards
            .push(images, card, models::cover_req(title.site().unwrap_or(site), title));
        self.actions.push(Action::title(site, title));
    }

    fn row(&mut self, images: &mut Images, data: RowData, image: Option<ImageReq>, action: Action) {
        self.rows.push(images, data, image);
        self.actions.push(action);
    }

    fn finish(mut self, blocks: &mut Vec<Block>) {
        if !self.actions.is_empty() {
            self.data.cards = self.cards.rc();
            self.data.rows = self.rows.rc();
            blocks.push(self);
        }
    }
}

pub(super) fn feed_card(item: &FeedTitle) -> TitleCardData {
    let mut card = models::title_card(&item.title);
    if let Some(chapter) = item.items.first().filter(|chapter| !chapter.number.is_empty()) {
        let label = if chapter.is_episode() {
            "Серия"
        } else {
            "Глава"
        };
        card.chapter = format!("{label} {}", chapter.number).into();
    }
    card
}

pub(super) fn update_row(item: &FeedTitle) -> RowData {
    let mut parts = Vec::new();
    for group in item
        .items
        .chunk_by(|a, b| a.is_episode() == b.is_episode() && a.volume == b.volume && a.season == b.season)
    {
        let first = &group[0];
        let numbers = group.iter().map(|i| i.number.as_str()).collect::<Vec<_>>().join(", ");
        let label = if first.is_episode() {
            match &first.season {
                Some(season) => format!("Сезон {season} · Серия {numbers}"),
                None => format!("Серия {numbers}"),
            }
        } else if let Some(volume) = &first.volume {
            format!("Том {volume} Глава {numbers}")
        } else {
            format!("Глава {numbers}")
        };
        parts.push(label);
    }
    let at = item
        .last_item_at
        .as_ref()
        .or_else(|| item.items.first()?.created_at.as_ref());
    RowData {
        title: item.title.display_name().into(),
        sub: parts.join(" · ").into(),
        meta: at
            .map(|s| models::ago(s, libsocial::auth::now_secs()))
            .unwrap_or_default()
            .into(),
        shape: 2,
        ..Default::default()
    }
}

pub(super) fn news_row(item: &NewsItem, visited: bool) -> RowData {
    RowData {
        title: item.title.as_str().into(),
        sub: if item.kind.as_ref().is_some_and(|k| k.id == "changelog") {
            "Изменения"
        } else {
            "Новость"
        }
        .into(),
        meta: models::short_date(item.created_at.as_deref().unwrap_or_default()).into(),
        unread: !visited,
        ..Default::default()
    }
}

fn review_row(review: &HomeReview) -> RowData {
    let sub = [
        review.related.as_ref().map(TitleShort::display_name),
        review.user.as_ref().map(|u| u.username.as_str()),
        review.evaluation.as_ref().map(|e| e.label.as_str()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    RowData {
        title: review_heading(&review.title).into(),
        sub: sub.into(),
        ..Default::default()
    }
}

pub(super) fn review_heading(title: &str) -> &str {
    if title.is_empty() { "Отзыв" } else { title }
}

pub(super) fn build(home: &Home, site: Site, images: &mut Images) -> Vec<Block> {
    let mut blocks = Vec::new();
    let Some(page) = home.section().get() else {
        return blocks;
    };
    for (heading, items) in [
        ("Популярное", &page.popular),
        ("Горячие новинки", &page.hot_newest),
        ("Новое", &page.newest),
    ] {
        let mut block = Block::new(heading);
        for item in items {
            block.card(images, site, &item.title, feed_card(item));
        }
        block.finish(&mut blocks);
    }
    let mut heading = if site.is_anime() {
        "Сейчас смотрят"
    } else {
        "Сейчас читают"
    };
    for group in &page.currently_views.groups {
        let Some(kind) = TopGroup::from_id(group.popularity) else {
            continue;
        };
        if group.entries.is_empty() {
            continue;
        }
        let mut block = Block::new(heading);
        heading = "";
        block.data.group = kind.label().into();
        for entry in &group.entries {
            let mut card = models::title_card(&entry.title);
            card.meta = format!("Просмотры: {}", entry.views).into();
            block.card(images, site, &entry.title, card);
        }
        block.finish(&mut blocks);
    }

    let mut block = Block::new("Последние обновления");
    block.data.all_updates = true;
    for item in &page.latest_updates {
        block.row(
            images,
            update_row(item),
            models::cover_req(item.title.site().unwrap_or(site), &item.title),
            Action::title(site, &item.title),
        );
    }
    block.finish(&mut blocks);

    let mut block = Block::new("Новости");
    for item in &page.news {
        block.row(
            images,
            news_row(item, home.is_visited(item)),
            None,
            Action::article(item),
        );
    }
    block.finish(&mut blocks);

    let mut block = Block::new("Отзывы");
    for review in &page.reviews {
        block.row(
            images,
            review_row(review),
            None,
            Action::Review {
                id: review.id,
                heading: review_heading(&review.title).to_owned(),
            },
        );
    }
    block.finish(&mut blocks);

    let origin = libsocial::mirrors::web(site)[0];
    let mut block = Block::new("Обсуждают на форуме");
    for topic in &page.forum {
        let row = RowData {
            title: topic.title.as_str().into(),
            sub: topic
                .category
                .as_ref()
                .map(|c| c.name.as_str())
                .unwrap_or_default()
                .into(),
            ..Default::default()
        };
        block.row(
            images,
            row,
            None,
            Action::Page(Route::Topic(format!("{origin}/ru/forum/discussion/{}", topic.id))),
        );
    }
    block.finish(&mut blocks);

    let mut block = Block::new("Подборки");
    for collection in &page.collections {
        let row = RowData {
            title: collection.name.as_str().into(),
            meta: format!("В подборке: {}", collection.items_count).into(),
            ..Default::default()
        };
        block.row(
            images,
            row,
            None,
            Action::Page(Route::Collection(format!("{origin}/ru/collections/{}", collection.id))),
        );
    }
    block.finish(&mut blocks);

    let mut block = Block::new("Лучшие за неделю");
    for user in &page.weekly_top_users {
        let avatar = user
            .avatar
            .as_ref()
            .filter(|a| !a.url.is_empty())
            .map(|a| ImageReq::Url {
                site,
                url: a.url.clone(),
            });
        let row = RowData {
            title: user.username.as_str().into(),
            shape: 1,
            ..Default::default()
        };
        block.row(
            images,
            row,
            avatar,
            Action::Page(Route::User(format!("{origin}/ru/user/{}", user.id))),
        );
    }
    block.finish(&mut blocks);
    blocks
}
