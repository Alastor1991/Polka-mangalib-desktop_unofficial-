//! Справка доступна по разделам и по прямой ссылке на статью.

use libsocial::faq::{FaqArticle, FaqArticleShort, FaqCategory};
use libsocial::{Client, Error};

use crate::paging::{Section, Ticket};

/// Дерево разделов общее для всех страниц справки.
#[derive(Debug)]
pub struct CategoriesRequest;

impl CategoriesRequest {
    /// Родители и подразделы приходят вместе, без отдельных запросов.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<FaqCategory>> {
        client.faq_categories().await
    }
}

/// Параметры списка сохраняются при переходе в другой раздел.
#[derive(Debug)]
pub struct ArticlesRequest(u64, bool);

impl ArticlesRequest {
    /// Сайт сам включает вложенные разделы, если их выбрал читатель.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<FaqArticleShort>> {
        client.faq_articles(self.0, self.1).await
    }
}

/// Статью можно открыть по ссылке до загрузки дерева.
#[derive(Debug)]
pub struct ArticleRequest(String);

impl ArticleRequest {
    /// Полный текст с адресами картинок нужен только открытой статье.
    pub async fn run(self, client: &Client) -> libsocial::Result<FaqArticle> {
        client.faq_article(&self.0).await
    }
}

/// Переход по справке сохраняет дерево, пока читатель выбирает разделы и статьи.
#[derive(Debug, Clone, Default)]
pub struct Faq {
    categories: Section<Vec<FaqCategory>>,
    category: Option<(u64, bool)>,
    articles: Section<Vec<FaqArticleShort>>,
    slug: Option<String>,
    article: Section<FaqArticle>,
}

impl Faq {
    /// Дерево можно рисовать, пока список статей ещё грузится.
    pub fn categories(&self) -> &Section<Vec<FaqCategory>> {
        &self.categories
    }

    /// При возврате к дереву уже загруженные категории доступны сразу.
    pub fn start_categories(&mut self) -> Option<(Ticket, CategoriesRequest)> {
        Some((self.categories.start()?, CategoriesRequest))
    }

    /// Ответ от закрытой справки не заменяет дерево новой.
    pub fn categories_loaded(&mut self, ticket: Ticket, result: libsocial::Result<Vec<FaqCategory>>) {
        self.categories.finish(ticket, result);
    }

    /// Ошибку списка можно показать рядом с выбранным разделом.
    pub fn articles(&self) -> &Section<Vec<FaqArticleShort>> {
        &self.articles
    }

    /// Смена раздела или охвата подразделов закрывает статью и отменяет прежнюю выборку.
    pub fn start_articles(&mut self, category_id: u64, with_subcategories: bool) -> Option<(Ticket, ArticlesRequest)> {
        let category = (category_id, with_subcategories);
        if self.category != Some(category) {
            self.category = Some(category);
            self.articles.reset();
            self.slug = None;
            self.article.reset();
        }
        Some((self.articles.start()?, ArticlesRequest(category_id, with_subcategories)))
    }

    /// Статьи подраздела допустимы в списке родителя, принадлежность запроса определяет метка.
    pub fn articles_loaded(&mut self, ticket: Ticket, result: libsocial::Result<Vec<FaqArticleShort>>) {
        self.articles.finish(ticket, result);
    }

    /// Оболочке доступен и разобранный документ, и исходное содержимое сайта.
    pub fn article(&self) -> &Section<FaqArticle> {
        &self.article
    }

    /// При быстром переходе старый текст не должен появиться под новой ссылкой.
    pub fn start_article(&mut self, slug_url: &str) -> Option<(Ticket, ArticleRequest)> {
        if self.slug.as_deref() != Some(slug_url) {
            self.slug = Some(slug_url.to_owned());
            self.article.reset();
        }
        Some((self.article.start()?, ArticleRequest(slug_url.to_owned())))
    }

    /// Другую статью в ответе можно запросить заново по исходной ссылке.
    pub fn article_loaded(&mut self, ticket: Ticket, result: libsocial::Result<FaqArticle>) {
        self.article.finish(
            ticket,
            result.and_then(|article| {
                if self.slug.as_deref() == Some(article.item.slug_url.as_str()) {
                    Ok(article)
                } else {
                    Err(Error::Other("Пришла другая статья. Откройте статью ещё раз.".into()))
                }
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_categories_ticket_keeps_loading() {
        let mut faq = Faq::default();
        let (foreign, _) = Faq::default().start_categories().unwrap();
        let (current, _) = faq.start_categories().unwrap();
        faq.categories_loaded(foreign, Err(Error::NotFound));
        assert!(faq.categories().is_loading());
        faq.categories_loaded(current, Ok(vec![]));
        assert!(faq.categories().get().unwrap().is_empty());
    }

    #[test]
    fn category_change_drops_late_articles() {
        let mut faq = Faq::default();
        let (old, _) = faq.start_articles(1, false).unwrap();
        let (article, _) = faq.start_article("1--a").unwrap();
        let (current, _) = faq.start_articles(2, false).unwrap();
        faq.articles_loaded(old, Ok(vec![]));
        faq.article_loaded(article, Err(Error::NotFound));
        assert!(faq.articles().is_loading());
        assert!(faq.article().error().is_none());
        faq.articles_loaded(current, Ok(vec![]));
        assert!(faq.start_articles(2, false).is_none());
        assert!(faq.start_articles(2, true).is_some());
    }

    #[test]
    fn wrong_article_ends_matching_load() {
        let mut faq = Faq::default();
        let (ticket, _) = faq.start_article("1--a").unwrap();
        faq.article_loaded(
            ticket,
            Ok(FaqArticle {
                item: serde_json::from_value(serde_json::json!({"id": 2, "slug_url": "2--b"})).unwrap(),
                content: libsocial::rich::Doc::default(),
                content_raw: serde_json::Value::Null,
            }),
        );
        assert!(faq.article().error().is_some());
        assert!(faq.start_article("1--a").is_some());
    }
}
