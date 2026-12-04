//! Куда ведёт ссылка из текста сайта: на тайтл, на страницу человека или команды,
//! или наружу, в браузер.

use super::Route;
use libsocial::Site;
use libsocial::search::EntityKind;

#[derive(Debug, PartialEq, Eq)]
pub enum Link {
    Page(Route),
    Web(String),
    /// Служебная ссылка (таймкод видео), которой здесь некуда вести.
    Ignore,
}

/// Разбирает ссылку. Относительные (`/ru/manga/...`) относятся к `site`.
pub fn parse(url: &str, site: Site) -> Link {
    let url = url.trim();
    if url.starts_with("polka-time:") {
        return Link::Ignore;
    }
    let (site, path) = if let Some(path) = url.strip_prefix('/') {
        (site, path)
    } else {
        let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else {
            return Link::Web(url.to_string());
        };
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = host.trim_start_matches("www.");
        let Some(site) = Site::ALL.into_iter().find(|s| {
            s.domain() == host
                || libsocial::mirrors::web(*s)
                    .iter()
                    .any(|m| m.trim_start_matches("https://").trim_start_matches("www.") == host)
        }) else {
            return Link::Web(url.to_string());
        };
        (site, path)
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    let mut first = parts.next();
    if first == Some("ru") {
        first = parts.next();
    }
    let slug = parts.next().map(str::to_string);
    let web = || {
        if url.starts_with('/') {
            format!("{}{url}", site.origin())
        } else {
            url.to_string()
        }
    };
    let Some(slug) = slug.filter(|s| !s.is_empty()) else {
        return Link::Web(web());
    };
    match first {
        Some("manga" | "book" | "anime") => Link::Page(Route::Title(site, slug)),
        Some("user") => Link::Page(Route::User(web())),
        Some("forum") => Link::Page(Route::Topic(web())),
        Some("collection") => Link::Page(Route::Collection(web())),
        Some("messages") => Link::Page(Route::Dialog(web())),
        Some(kind) => match EntityKind::ALL
            .into_iter()
            .find(|k| k.path() == kind || k.model() == kind)
        {
            Some(kind) => Link::Page(Route::Entity(site, kind, slug)),
            None => Link::Web(web()),
        },
        None => Link::Web(web()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_links_open_inside() {
        assert_eq!(
            parse(
                "https://mangalib.me/ru/manga/7965--chainsaw-man?section=info",
                Site::AnimeLib
            ),
            Link::Page(Route::Title(Site::MangaLib, "7965--chainsaw-man".into()))
        );
        assert_eq!(
            parse("/ru/book/42--kniga", Site::RanobeLib),
            Link::Page(Route::Title(Site::RanobeLib, "42--kniga".into()))
        );
        assert_eq!(
            parse("https://mangalib.me/ru/people/113727--junji-itou", Site::MangaLib),
            Link::Page(Route::Entity(
                Site::MangaLib,
                EntityKind::People,
                "113727--junji-itou".into()
            ))
        );
        assert_eq!(
            parse("https://mangalib.me/ru/team/587--japit", Site::MangaLib),
            Link::Page(Route::Entity(Site::MangaLib, EntityKind::Team, "587--japit".into()))
        );
    }

    #[test]
    fn other_links_go_to_browser() {
        assert_eq!(
            parse("https://example.com/x", Site::MangaLib),
            Link::Web("https://example.com/x".into())
        );
        assert_eq!(
            parse("/ru/help", Site::MangaLib),
            Link::Web("https://mangalib.me/ru/help".into())
        );
        assert_eq!(parse("polka-time:12", Site::MangaLib), Link::Ignore);
    }
}
