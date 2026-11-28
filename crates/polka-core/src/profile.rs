//! Профиль без интерфейса: карточка своего и чужого профиля, статистика, история,
//! избранное, вкладка «Контент», правка формы «Информация» и настройки аккаунта.
//!
//! Разделы грузятся отдельно, списки по страницам. Формы
//! держат сохранённое и черновик: черновик можно править и во время сохранения, а
//! «есть изменения» считается по разнице с тем, что сервер уже принял.
//!
//! Оболочка вызывает `Client::change_email`, `Client::send_email_confirmation`,
//! `Client::delete_profile` и `Client::unlink_oauth` напрямую. После ответа она
//! сбрасывает карточку (`profile.card.reset()`) и запрашивает её заново.

use std::collections::HashSet;

use libsocial::comments::Uploaded;
use libsocial::media::{Favorite, FavoriteEntry};
use libsocial::search::EntityKind;
use libsocial::users::{
    HistoryEntry, HistoryKind, PremiumStatus, ProfileInfo, UploadState, UploadedChapters, UploadedCharacter,
    UserProfile, UserStats, ViewStatistics,
};
use libsocial::{Client, Page, Site};
use serde::Serialize;

use crate::paging::{Listing, Pending, Section, Ticket};

/// Профиль одного пользователя. Запросы разделов: `Client::user_profile` с полями
/// `ProfileInfo::FIELDS`, `user_stats` по `stats_site`, `user_view_statistics`,
/// у своего профиля ещё `premium_status`.
#[derive(Debug, Clone)]
pub struct Profile {
    pub user_id: u64,
    /// Свой профиль: доступны история, правка, настройки и Premium.
    pub own: bool,
    pub card: Section<UserProfile>,
    stats_site: Site,
    pub stats: Section<UserStats>,
    pub view_stats: Section<ViewStatistics>,
    /// Только у своего профиля: чужой сервер не отдаёт.
    pub premium: Section<Option<PremiumStatus>>,
}

impl Profile {
    /// `me` – вошедший пользователь (`Core::user_id`).
    pub fn new(user_id: u64, me: Option<u64>) -> Profile {
        Profile {
            user_id,
            own: me == Some(user_id),
            card: Section::new(),
            stats_site: Site::MangaLib,
            stats: Section::new(),
            view_stats: Section::new(),
            premium: Section::new(),
        }
    }

    pub fn stats_site(&self) -> Site {
        self.stats_site
    }

    /// Статистика другого сайта: набор жанров и тегов у каждого свой.
    pub fn set_stats_site(&mut self, site: Site) {
        if self.stats_site != site {
            self.stats_site = site;
            self.stats.reset();
        }
    }
}

/// Запрос страницы истории. Выполняет его оболочка через `run`.
#[derive(Debug, Clone)]
pub struct HistoryRequest {
    ticket: Ticket,
    pub kind: HistoryKind,
    pub site: Site,
    pub page: u32,
}

impl HistoryRequest {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub async fn run(&self, client: &Client) -> libsocial::Result<Page<HistoryEntry>> {
        client.view_history(self.kind, self.site, self.page).await
    }
}

/// Своя история чтения или просмотра.
#[derive(Debug, Clone)]
pub struct History {
    kind: HistoryKind,
    site: Site,
    list: Listing<HistoryEntry>,
}

// В пределах одного списка бывают либо главы, либо серии. У серверных id
// свободен старший бит: он отличает главу или серию от тайтла с тем же id.
fn history_key(entry: &HistoryEntry) -> u64 {
    match &entry.item {
        Some(item) => item.id | (1 << 63),
        None => entry.media.id,
    }
}

impl History {
    pub fn new(kind: HistoryKind, site: Site) -> History {
        History {
            kind,
            site,
            list: Listing::new(),
        }
    }

    pub fn kind(&self) -> HistoryKind {
        self.kind
    }

    pub fn site(&self) -> Site {
        self.site
    }

    /// Другой вид или сайт: список с первой страницы. У аниме сайт всегда AnimeLib.
    pub fn set(&mut self, kind: HistoryKind, site: Site) {
        if (self.kind, self.site) != (kind, site) {
            self.kind = kind;
            self.site = site;
            self.list.reset();
        }
    }

    pub fn reload(&mut self) {
        self.list.reset();
    }

    pub fn items(&self) -> &[HistoryEntry] {
        self.list.items()
    }

    pub fn has_next(&self) -> bool {
        self.list.has_next()
    }

    pub fn is_loading(&self) -> bool {
        self.list.is_loading()
    }

    pub fn next_request(&mut self) -> Option<HistoryRequest> {
        let (ticket, page) = self.list.start()?;
        Some(HistoryRequest {
            ticket,
            kind: self.kind,
            site: self.site,
            page,
        })
    }

    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<HistoryEntry>, E>) -> Result<&[HistoryEntry], E> {
        self.list.apply(ticket, result, history_key)
    }
}

/// Запрос страницы избранного. Выполняет его оболочка через `run`.
#[derive(Debug, Clone)]
pub struct FavoritesRequest {
    ticket: Ticket,
    pub user_id: u64,
    pub kind: EntityKind,
    pub text: String,
    pub page: u32,
}

impl FavoritesRequest {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub async fn run(&self, client: &Client) -> libsocial::Result<Page<FavoriteEntry>> {
        client
            .favorites_list(self.user_id, self.kind, &self.text, self.page)
            .await
    }
}

/// Избранное пользователя одного вида: команды, люди, персонажи, франшизы,
/// издатели.
#[derive(Debug)]
pub struct Favorites {
    user_id: u64,
    kind: EntityKind,
    text: String,
    list: Listing<FavoriteEntry>,
    /// Записи, подписку на которые сейчас переключают.
    busy: Vec<(Ticket, EntityKind, u64)>,
    /// Звёздочки, снятые, пока страница в пути. Её запросили до ответа сервера, и
    /// она может их вернуть. Следующий запрос уже покажет, что есть на сервере:
    /// запись могли снова добавить со страницы тайтла.
    removed_since_request: HashSet<u64>,
}

impl Clone for Favorites {
    fn clone(&self) -> Self {
        Self {
            user_id: self.user_id,
            kind: self.kind,
            text: self.text.clone(),
            list: self.list.clone(),
            busy: Vec::new(),
            removed_since_request: HashSet::new(),
        }
    }
}

impl Favorites {
    pub fn new(user_id: u64, kind: EntityKind) -> Favorites {
        Favorites {
            user_id,
            kind,
            text: String::new(),
            list: Listing::new(),
            busy: Vec::new(),
            removed_since_request: HashSet::new(),
        }
    }

    pub fn kind(&self) -> EntityKind {
        self.kind
    }

    pub fn set_kind(&mut self, kind: EntityKind) {
        if self.kind != kind {
            self.kind = kind;
            self.reload();
        }
    }

    /// Поиск по имени или названию.
    pub fn set_text(&mut self, text: &str) {
        let text = text.trim();
        if self.text != text {
            self.text = text.to_string();
            self.reload();
        }
    }

    pub fn reload(&mut self) {
        self.list.reset();
    }

    pub fn items(&self) -> &[FavoriteEntry] {
        self.list.items()
    }

    pub fn has_next(&self) -> bool {
        self.list.has_next()
    }

    pub fn is_loading(&self) -> bool {
        self.list.is_loading()
    }

    pub fn next_request(&mut self) -> Option<FavoritesRequest> {
        let (ticket, page) = self.list.start()?;
        self.removed_since_request.clear();
        Some(FavoritesRequest {
            ticket,
            user_id: self.user_id,
            kind: self.kind,
            text: self.text.clone(),
            page,
        })
    }

    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<FavoriteEntry>, E>) -> Result<&[FavoriteEntry], E> {
        let filtered = result.map(|mut page| {
            page.items
                .retain(|f| !self.removed_since_request.contains(&f.favorite.source_id));
            page
        });
        self.list.apply(ticket, filtered, |f| f.favorite.source_id)
    }

    pub fn is_busy(&self, source_id: u64) -> bool {
        self.busy
            .iter()
            .any(|&(_, kind, id)| (kind, id) == (self.kind, source_id))
    }

    /// Оболочка вызывает `Client::toggle_favorite` один раз: повтор снятия
    /// звёздочки снова включил бы подписку.
    pub fn begin(&mut self, source_id: u64) -> Option<Ticket> {
        if self.is_busy(source_id) || !self.items().iter().any(|f| f.favorite.source_id == source_id) {
            return None;
        }
        let ticket = Ticket::new();
        self.busy.push((ticket, self.kind, source_id));
        Some(ticket)
    }

    fn end(&mut self, ticket: Ticket) -> Option<(EntityKind, u64)> {
        let index = self.busy.iter().position(|entry| entry.0 == ticket)?;
        let (_, kind, id) = self.busy.swap_remove(index);
        Some((kind, id))
    }

    /// Запрос завершён даже при странном ответе. Запись для обновления определяет
    /// запрос, поэтому ответ с чужим id или видом не затронет соседнюю звёздочку.
    /// Ответ без `is_subscribed` состояния не сообщает: список перечитывается.
    pub fn done(&mut self, ticket: Ticket, favorite: Favorite) {
        let Some((kind, id)) = self.end(ticket) else { return };
        if favorite.source_id != id || (!favorite.source_type.is_empty() && favorite.source_type != kind.model()) {
            return;
        }
        if self.kind != kind {
            return;
        }
        match favorite.is_subscribed {
            None => self.reload(),
            Some(false) => {
                if self.list.is_loading() {
                    self.removed_since_request.insert(id);
                }
                self.list.remove(|f| f.favorite.source_id == id);
            }
            Some(true) => {
                if let Some(f) = self.list.find_mut(|f| f.favorite.source_id == id) {
                    f.favorite = favorite;
                }
            }
        }
    }

    /// После ошибки звёздочка остаётся на месте, и подписку можно переключить снова.
    pub fn failed(&mut self, ticket: Ticket) {
        self.end(ticket);
    }
}

/// Вид записей во вкладке «Контент». Стадию проверки выбирают отдельно, в `UploadState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadKind {
    /// Главы, собранные по тайтлам.
    Chapters,
    /// Персонажи, по строке на каждого.
    Characters,
    /// Карточки сырым JSON: устройство записи не снято.
    Cards,
}

/// Строка вкладки «Контент». У трёх видов свой формат ответа, а оболочка листает
/// одну страницу строк.
#[derive(Debug, Clone)]
pub enum UploadRow {
    /// Главы одного тайтла, в списке их различает id тайтла.
    Chapters(UploadedChapters),
    /// Персонаж, в списке его различает свой id.
    Character(UploadedCharacter),
    /// Карточка как пришла. Id бывает числом или строкой с числом, а строку без id
    /// список отбрасывает.
    Card(serde_json::Value),
}

impl UploadRow {
    fn key(&self, kind: UploadKind) -> Option<u64> {
        match (kind, self) {
            (UploadKind::Chapters, Self::Chapters(group)) => Some(group.manga.id),
            (UploadKind::Characters, Self::Character(character)) => Some(character.card.id),
            (UploadKind::Cards, Self::Card(card)) => {
                let id = card.get("id")?;
                id.as_u64().or_else(|| id.as_str()?.trim().parse().ok())
            }
            _ => None,
        }
    }
}

/// Запрос страницы «Контента». Вид и стадия запоминаются в момент запроса, поэтому
/// смена фильтра не меняет уже выданный запрос.
#[derive(Debug, Clone)]
pub struct UploadsRequest {
    ticket: Ticket,
    pub user_id: u64,
    pub kind: UploadKind,
    pub state: UploadState,
    pub page: u32,
}

impl UploadsRequest {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub async fn run(&self, client: &Client) -> libsocial::Result<Page<UploadRow>> {
        fn rows<T>(page: Page<T>, row: impl Fn(T) -> UploadRow) -> Page<UploadRow> {
            Page {
                items: page.items.into_iter().map(row).collect(),
                has_next: page.has_next,
                total: page.total,
                page: page.page,
                per_page: page.per_page,
                last_page: page.last_page,
                meta: page.meta,
            }
        }
        let (user, state, page) = (self.user_id, self.state, self.page);
        Ok(match self.kind {
            UploadKind::Chapters => rows(client.uploaded_chapters(user, state, page).await?, UploadRow::Chapters),
            UploadKind::Characters => rows(
                client.uploaded_characters(user, state, page).await?,
                UploadRow::Character,
            ),
            UploadKind::Cards => rows(client.uploaded_cards(user, state, page).await?, UploadRow::Card),
        })
    }
}

/// Список вкладки «Контент». При смене вида или стадии проверки страницы запрашиваются
/// заново, чтобы в списке остались только записи выбранного фильтра.
#[derive(Debug, Clone)]
pub struct Uploads {
    user_id: u64,
    kind: UploadKind,
    state: UploadState,
    list: Listing<UploadRow>,
}

impl Uploads {
    pub fn new(user_id: u64, kind: UploadKind, state: UploadState) -> Self {
        Self {
            user_id,
            kind,
            state,
            list: Listing::new(),
        }
    }

    pub fn kind(&self) -> UploadKind {
        self.kind
    }

    pub fn state(&self) -> UploadState {
        self.state
    }

    pub fn set(&mut self, kind: UploadKind, state: UploadState) {
        if (self.kind, self.state) != (kind, state) {
            self.kind = kind;
            self.state = state;
            self.reload();
        }
    }

    pub fn reload(&mut self) {
        self.list.reset();
    }

    pub fn items(&self) -> &[UploadRow] {
        self.list.items()
    }

    pub fn has_next(&self) -> bool {
        self.list.has_next()
    }

    pub fn is_loading(&self) -> bool {
        self.list.is_loading()
    }

    pub fn next_request(&mut self) -> Option<UploadsRequest> {
        let (ticket, page) = self.list.start()?;
        Some(UploadsRequest {
            ticket,
            user_id: self.user_id,
            kind: self.kind,
            state: self.state,
            page,
        })
    }

    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<UploadRow>, E>) -> Result<&[UploadRow], E> {
        let kind = self.kind;
        let filtered = result.map(|mut page| {
            page.items.retain(|row| row.key(kind).is_some());
            page
        });
        self.list.apply(ticket, filtered, |row| {
            row.key(kind).expect("строка прошла фильтр по id")
        })
    }
}

/// Какая картинка профиля загружается.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileImage {
    /// `Client::upload_avatar`.
    Avatar,
    /// `Client::upload_background`.
    Background,
}

/// Форма «Информация»: ник, пол, «о себе», аватар и фон. Сервер принимает её
/// целиком (`Client::update_profile_info`).
#[derive(Debug, Clone)]
pub struct ProfileEditor {
    saved: ProfileInfo,
    pub draft: ProfileInfo,
    /// Что ушло на сервер, пока ответа нет.
    sending: Pending<ProfileInfo>,
    uploading: Pending<(ProfileImage, Option<String>)>,
}

impl ProfileEditor {
    /// Форма по профилю, запрошенному с полями `ProfileInfo::FIELDS`.
    pub fn new(profile: &UserProfile) -> ProfileEditor {
        let info = ProfileInfo::from_profile(profile);
        ProfileEditor {
            saved: info.clone(),
            draft: info,
            sending: Pending(None),
            uploading: Pending(None),
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.draft != self.saved
    }

    pub fn is_saving(&self) -> bool {
        self.sending.is_busy()
    }

    pub fn uploading(&self) -> Option<ProfileImage> {
        self.uploading.0.as_ref().map(|(_, (image, _))| *image)
    }

    /// Начинает загрузку картинки. По одной за раз: иначе в форму попала бы та, что
    /// ответила последней.
    pub fn start_upload(&mut self, image: ProfileImage) -> Option<Ticket> {
        if self.is_saving() {
            return None;
        }
        let original = match image {
            ProfileImage::Avatar => &self.draft.avatar,
            ProfileImage::Background => &self.draft.cover,
        };
        self.uploading.start((image, original.clone()))
    }

    /// Имя файла встаёт в черновик. На сайте картинка меняется только после
    /// сохранения формы. Ответ без имени оставляет прежнюю картинку. Если поле
    /// за время загрузки поменяли или откатили, ответ его не трогает, иначе он
    /// затёр бы правку.
    pub fn uploaded(&mut self, ticket: Ticket, file: Uploaded) {
        let Some((image, original)) = self.uploading.finish(ticket) else {
            return;
        };
        let (field, name) = match image {
            ProfileImage::Avatar => (
                &mut self.draft.avatar,
                file.filename.filter(|s| !s.trim().is_empty()).unwrap_or(file.name),
            ),
            ProfileImage::Background => (&mut self.draft.cover, file.name),
        };
        if *field == original && !name.trim().is_empty() {
            *field = Some(name);
        }
    }

    pub fn upload_failed(&mut self, ticket: Ticket) {
        self.uploading.finish(ticket);
    }

    /// Форма для `Client::update_profile_info`, если есть что сохранять, ник не
    /// пустой, картинка не грузится и прежнее сохранение вернулось.
    pub fn start_save(&mut self) -> Option<(Ticket, ProfileInfo)> {
        if self.is_saving() || self.uploading.is_busy() || !self.is_dirty() || self.draft.username.trim().is_empty() {
            return None;
        }
        let ticket = self.sending.start(self.draft.clone())?;
        Some((ticket, self.draft.clone()))
    }

    /// Сервер принял форму. Если черновик поменяли за время сохранения, изменения
    /// остаются несохранёнными.
    pub fn saved(&mut self, ticket: Ticket) {
        if let Some(sent) = self.sending.finish(ticket) {
            self.saved = sent;
        }
    }

    /// Сервер не принял форму: черновик остаётся, можно исправить и повторить.
    pub fn save_failed(&mut self, ticket: Ticket) {
        self.sending.finish(ticket);
    }

    /// Вернуть черновик к сохранённому.
    pub fn revert(&mut self) {
        self.draft = self.saved.clone();
    }
}

/// Настройки, которые сервер принимает целым объектом: приватность, оповещения (без
/// пяти полей оповещений папок, их `libsocial` не отправляет), персонализация, правила
/// фильтра контента. Загрузка – `start_load`, правка –
/// `draft_mut`, сохранение – `start_save`, затем `saved` или `save_failed`.
#[derive(Debug, Clone)]
pub struct SettingsForm<T> {
    saved: Option<T>,
    draft: Option<T>,
    sending: Pending<T>,
    loading: Pending<()>,
}

impl<T> Default for SettingsForm<T> {
    fn default() -> Self {
        SettingsForm {
            saved: None,
            draft: None,
            loading: Pending(None),
            sending: Pending(None),
        }
    }
}

impl<T: Clone + Serialize> SettingsForm<T> {
    pub fn new() -> SettingsForm<T> {
        SettingsForm::default()
    }

    /// Перечитать можно и открытую форму. Чтение и запись не пересекаются,
    /// чтобы запоздавшее чтение не вернуло прежнее сохранённое значение.
    pub fn start_load(&mut self) -> Option<Ticket> {
        if self.is_saving() {
            return None;
        }
        self.loading.start(())
    }

    pub fn is_loading(&self) -> bool {
        self.loading.is_busy()
    }

    pub fn load_failed(&mut self, ticket: Ticket) {
        self.loading.finish(ticket);
    }

    /// Настройки с сервера. Черновик заменяется, если в нём нет несохранённого.
    pub fn loaded(&mut self, ticket: Ticket, value: T) {
        if self.loading.finish(ticket).is_none() {
            return;
        }
        if !self.is_dirty() {
            self.draft = Some(value.clone());
        }
        self.saved = Some(value);
    }

    pub fn is_loaded(&self) -> bool {
        self.saved.is_some()
    }

    pub fn draft(&self) -> Option<&T> {
        self.draft.as_ref()
    }

    pub fn draft_mut(&mut self) -> Option<&mut T> {
        self.draft.as_mut()
    }

    /// Черновик отличается от того, что сервер уже принял. Сравнивается то, что
    /// уйдёт на сервер: у настроек нет своего сравнения, и поля, которых клиент не
    /// знает, тоже в счёт.
    pub fn is_dirty(&self) -> bool {
        match (&self.saved, &self.draft) {
            (Some(saved), Some(draft)) => serde_json::to_value(saved).ok() != serde_json::to_value(draft).ok(),
            _ => false,
        }
    }

    pub fn is_saving(&self) -> bool {
        self.sending.is_busy()
    }

    /// Объект для отправки, если есть изменения и прежнее сохранение вернулось.
    pub fn start_save(&mut self) -> Option<(Ticket, T)> {
        if self.is_loading() || self.is_saving() || !self.is_dirty() {
            return None;
        }
        let draft = self.draft.as_ref()?;
        let ticket = self.sending.start(draft.clone())?;
        Some((ticket, draft.clone()))
    }

    /// Сервер принял настройки.
    pub fn saved(&mut self, ticket: Ticket) {
        if let Some(sent) = self.sending.finish(ticket) {
            self.saved = Some(sent);
        }
    }

    /// Сервер не принял настройки: черновик остаётся.
    pub fn save_failed(&mut self, ticket: Ticket) {
        self.sending.finish(ticket);
    }

    pub fn revert(&mut self) {
        self.draft = self.saved.clone();
    }
}

#[cfg(test)]
mod tests {
    use libsocial::users::{ContentFilterRule, FilterKind, PrivacySettings};
    use serde_json::{Value, json};

    use super::*;

    fn page<T: serde::de::DeserializeOwned>(items: Vec<Value>, has_next: bool) -> Page<T> {
        let mut page = Page::empty();
        page.items = items.into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
        page.has_next = has_next;
        page
    }

    #[test]
    fn profile_sections_follow_owner_and_site() {
        let mut p = Profile::new(5, Some(5));
        assert!(p.own);
        assert!(!Profile::new(5, Some(6)).own);
        assert!(!Profile::new(5, None).own);
        let ticket = p.stats.start().unwrap();
        p.set_stats_site(Site::AnimeLib);
        p.stats.finish::<&str>(ticket, Ok(UserStats::default()));
        assert!(p.stats.get().is_none());
        assert!(p.stats.start().is_some());
    }

    #[test]
    fn card_refresh_rejects_old_and_foreign_answers() {
        let mut p = Profile::new(5, Some(5));
        let old = p.card.start().unwrap();
        let mut copy = p.clone();
        let own = copy.card.start().unwrap();
        copy.card.finish::<&str>(old, Ok(profile()));
        assert!(copy.card.is_loading());
        copy.card.finish(own, Err("сеть"));
        assert_eq!(copy.card.error(), Some("сеть"));
        let retry = copy.card.start().unwrap();
        copy.card.finish::<&str>(retry, Ok(profile()));
        assert!(copy.card.get().is_some() && p.card.get().is_none());

        // После действия с аккаунтом оболочка запрашивает карточку заново.
        p.card.reset();
        let fresh = p.card.start().unwrap();
        p.card.finish(old, Err("сеть"));
        p.card.finish::<&str>(fresh, Ok(profile()));
        assert_eq!(p.card.get().unwrap().user.id, 5);
    }

    fn history(media: u64, item: Option<u64>) -> Value {
        json!({"media": {"id": media, "name": "x", "slug_url": "x"}, "item": item.map(|id| json!({"id": id}))})
    }

    #[test]
    fn history_switches_kind_and_keeps_chapters_of_one_title() {
        let mut h = History::new(HistoryKind::Chapters, Site::MangaLib);
        let req = h.next_request().unwrap();
        assert_eq!(
            (req.kind, req.site, req.page),
            (HistoryKind::Chapters, Site::MangaLib, 1)
        );
        h.apply::<()>(
            req.ticket(),
            Ok(page(
                vec![history(1, Some(10)), history(1, Some(11)), history(2, None)],
                true,
            )),
        )
        .unwrap();
        assert_eq!(h.items().len(), 3);
        h.set(HistoryKind::Anime, Site::AnimeLib);
        assert!(h.items().is_empty());
        assert_eq!(h.next_request().unwrap().kind, HistoryKind::Anime);
    }

    #[test]
    fn history_keeps_item_and_title_with_the_same_id() {
        let mut h = History::new(HistoryKind::Chapters, Site::MangaLib);
        let rows = vec![history(1, Some(7)), history(7, None)];
        let first = h.next_request().unwrap();
        assert_eq!(
            h.apply::<()>(first.ticket(), Ok(page(rows.clone(), true)))
                .unwrap()
                .len(),
            2
        );
        let second = h.next_request().unwrap();
        assert!(
            h.apply::<()>(second.ticket(), Ok(page(rows, false)))
                .unwrap()
                .is_empty()
        );
        assert_eq!(h.items().len(), 2);
    }

    #[test]
    fn history_retries_failed_page_and_rejects_foreign_and_stale_answers() {
        let mut h = History::new(HistoryKind::Chapters, Site::MangaLib);
        let first = h.next_request().unwrap();
        assert!(h.next_request().is_none());
        h.apply::<()>(first.ticket(), Ok(page(vec![history(1, None)], true)))
            .unwrap();
        let second = h.next_request().unwrap();
        assert_eq!(second.page, 2);
        assert!(h.apply(second.ticket(), Err("сеть")).is_err());
        let retry = h.next_request().unwrap();
        assert_eq!(retry.page, 2);
        let mut copy = h.clone();
        let own = copy.next_request().unwrap();
        assert_eq!(own.page, 2);
        copy.apply::<()>(retry.ticket(), Ok(Page::empty())).unwrap();
        assert!(copy.is_loading());
        copy.apply::<()>(own.ticket(), Ok(page(vec![history(2, None)], false)))
            .unwrap();
        assert_eq!(copy.items().len(), 2);
        assert!(copy.next_request().is_none());

        h.set(HistoryKind::Anime, Site::AnimeLib);
        let fresh = h.next_request().unwrap();
        h.apply::<()>(retry.ticket(), Ok(page(vec![history(3, None)], false)))
            .unwrap();
        assert!(h.items().is_empty() && h.is_loading());
        h.apply::<()>(fresh.ticket(), Ok(Page::empty())).unwrap();
        assert!(!h.has_next());
    }

    fn favorite(id: u64) -> Value {
        json!({"is_subscribed": true, "source_type": "people", "source_id": id, "relation": null})
    }

    #[test]
    fn favorites_unsubscribe_after_server() {
        let mut f = Favorites::new(1, EntityKind::People);
        let req = f.next_request().unwrap();
        f.apply::<()>(req.ticket(), Ok(page(vec![favorite(7), favorite(8)], false)))
            .unwrap();
        let first = f.begin(7).unwrap();
        assert!(f.begin(7).is_none() && f.begin(99).is_none());
        assert_eq!(f.items().len(), 2);
        f.failed(first);
        let retry = f.begin(7).unwrap();
        f.failed(first);
        assert!(f.is_busy(7));
        f.done(
            retry,
            serde_json::from_value(json!({"is_subscribed": false, "source_id": 7})).unwrap(),
        );
        assert_eq!(f.items().len(), 1);
        assert!(!f.is_busy(7));
        f.set_kind(EntityKind::Team);
        assert!(f.items().is_empty());
    }

    fn favorite_rows(kind: EntityKind, ids: &[u64]) -> Page<FavoriteEntry> {
        page(
            ids.iter()
                .map(|id| {
                    let mut row = favorite(*id);
                    row["source_type"] = json!(kind.model());
                    row
                })
                .collect(),
            false,
        )
    }

    fn unsubscribed(kind: EntityKind, source_id: u64) -> Favorite {
        Favorite {
            is_subscribed: Some(false),
            source_type: kind.model().into(),
            source_id,
        }
    }

    #[test]
    fn unknown_favorite_state_requires_list_reload() {
        let mut f = Favorites::new(1, EntityKind::People);
        let rows = || favorite_rows(EntityKind::People, &[7]);
        let first = f.next_request().unwrap();
        f.apply::<()>(first.ticket(), Ok(rows())).unwrap();
        let toggle = f.begin(7).unwrap();
        f.done(toggle, serde_json::from_value(json!({"source_id": 7})).unwrap());
        assert!(f.begin(7).is_none());
        let fresh = f.next_request().unwrap();
        f.apply::<()>(fresh.ticket(), Ok(rows())).unwrap();
        assert!(f.begin(7).is_some());
    }

    #[test]
    fn favorite_toggles_survive_filters_and_are_scoped_by_kind() {
        let mut f = Favorites::new(4, EntityKind::People);
        let people = || favorite_rows(EntityKind::People, &[7]);
        let teams = || favorite_rows(EntityKind::Team, &[7]);
        let first = f.next_request().unwrap();
        f.apply::<()>(first.ticket(), Ok(people())).unwrap();
        let person = f.begin(7).unwrap();
        f.reload();
        let again = f.next_request().unwrap();
        f.apply::<()>(again.ticket(), Ok(people())).unwrap();
        assert!(f.begin(7).is_none());
        f.set_text("  имя ");
        let search = f.next_request().unwrap();
        assert_eq!(search.text, "имя");
        f.apply::<()>(search.ticket(), Ok(people())).unwrap();
        assert!(f.begin(7).is_none());

        f.set_kind(EntityKind::Team);
        let next = f.next_request().unwrap();
        f.apply::<()>(next.ticket(), Ok(teams())).unwrap();
        let team = f.begin(7).unwrap();
        f.done(person, unsubscribed(EntityKind::People, 7));
        assert!(f.is_busy(7));
        assert_eq!(f.items().len(), 1);
        f.set_kind(EntityKind::People);
        let next = f.next_request().unwrap();
        assert_eq!(
            f.apply::<()>(next.ticket(), Ok(people())).unwrap()[0]
                .favorite
                .source_id,
            7
        );
        f.set_kind(EntityKind::Team);
        let next = f.next_request().unwrap();
        f.apply::<()>(next.ticket(), Ok(teams())).unwrap();
        assert!(f.begin(7).is_none());
        f.failed(team);
        assert!(f.begin(7).is_some());
    }

    #[test]
    fn confirmed_unsubscribe_survives_late_page_search_and_reload() {
        let mut f = Favorites::new(1, EntityKind::People);
        let rows = || favorite_rows(EntityKind::People, &[7, 8]);
        let first = f.next_request().unwrap();
        f.apply::<()>(first.ticket(), Ok(rows())).unwrap();
        let toggle = f.begin(7).unwrap();
        f.set_text("поиск");
        let late = f.next_request().unwrap();
        f.done(toggle, unsubscribed(EntityKind::People, 7));
        let added = f.apply::<()>(late.ticket(), Ok(rows())).unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].favorite.source_id, 8);
        for mut list in [f.clone(), f] {
            list.reload();
            list.set_text("");
            let next = list.next_request().unwrap();
            list.apply::<()>(next.ticket(), Ok(rows())).unwrap();
            assert_eq!(list.items().len(), 2);
            assert!(list.begin(7).is_some());
        }
    }

    #[test]
    fn reload_shows_favorite_added_again_after_unsubscribe() {
        let mut f = Favorites::new(1, EntityKind::People);
        let rows = || favorite_rows(EntityKind::People, &[7]);
        let first = f.next_request().unwrap();
        f.apply::<()>(first.ticket(), Ok(rows())).unwrap();
        let toggle = f.begin(7).unwrap();
        f.done(toggle, unsubscribed(EntityKind::People, 7));
        assert!(f.items().is_empty());

        f.reload();
        let fresh = f.next_request().unwrap();
        f.apply::<()>(fresh.ticket(), Ok(rows())).unwrap();
        assert_eq!(f.items()[0].favorite.source_id, 7);
    }

    #[test]
    fn favorite_answers_release_only_the_requested_toggle() {
        let mut f = Favorites::new(1, EntityKind::People);
        let req = f.next_request().unwrap();
        f.apply::<()>(req.ticket(), Ok(favorite_rows(EntityKind::People, &[7, 8])))
            .unwrap();
        let original = f.begin(7).unwrap();
        let mut copy = f.clone();
        let own = copy.begin(7).unwrap();
        let other = copy.begin(8).unwrap();
        copy.failed(original);
        copy.done(original, unsubscribed(EntityKind::People, 7));
        assert!(copy.is_busy(7));
        copy.done(own, unsubscribed(EntityKind::People, 8));
        assert!(!copy.is_busy(7) && copy.is_busy(8));
        copy.done(other, unsubscribed(EntityKind::Team, 8));
        assert!(!copy.is_busy(8));
        assert_eq!(copy.items().len(), 2);
        assert!(f.is_busy(7));
        let retry = copy.begin(7).unwrap();
        copy.done(own, unsubscribed(EntityKind::People, 7));
        assert!(copy.is_busy(7));
        let subscribed = Favorite {
            is_subscribed: Some(true),
            source_id: 7,
            ..Default::default()
        };
        copy.done(retry, subscribed);
        assert!(!copy.is_busy(7));
        assert_eq!(copy.items()[0].favorite.is_subscribed, Some(true));
    }

    fn profile() -> UserProfile {
        serde_json::from_value(json!({
            "id": 5, "username": "me", "avatar": {"filename": "a.jpg", "url": "https://x/a.jpg"},
            "about": "привет", "gender": {"id": 1, "label": "м"}
        }))
        .unwrap()
    }

    #[test]
    fn profile_editor_saves_once_and_keeps_later_edits() {
        let mut e = ProfileEditor::new(&profile());
        assert_eq!(e.draft.avatar.as_deref(), Some("a.jpg"));
        assert!(e.start_save().is_none());
        e.draft.about = "новое".into();
        let upload = e.start_upload(ProfileImage::Avatar).unwrap();
        // Пока картинка грузится, сохранить нельзя и вторую не начать.
        assert!(e.start_save().is_none());
        assert!(e.start_upload(ProfileImage::Background).is_none());
        // Ответ не о той картинке ничего не меняет.
        e.uploaded(
            Ticket::new(),
            serde_json::from_value(json!({"name": "bg.jpg"})).unwrap(),
        );
        assert_eq!(e.draft.cover, None);
        e.uploaded(
            upload,
            serde_json::from_value(json!({"name": "b", "filename": "b.jpg"})).unwrap(),
        );
        assert_eq!(e.draft.avatar.as_deref(), Some("b.jpg"));
        let (save, sent) = e.start_save().unwrap();
        assert_eq!(sent.about, "новое");
        assert!(e.start_save().is_none());
        e.draft.about = "ещё новее".into();
        e.saved(save);
        assert!(e.is_dirty());
        e.revert();
        assert_eq!(e.draft.about, "новое");
        e.draft.username = " ".into();
        assert!(e.start_save().is_none());
    }

    #[test]
    fn uploaded_image_preserves_edited_field() {
        for image in [ProfileImage::Avatar, ProfileImage::Background] {
            let mut editor = ProfileEditor::new(&profile());
            editor.draft.cover = Some("cover.jpg".into());
            let upload = editor.start_upload(image).unwrap();
            match image {
                ProfileImage::Avatar => editor.draft.avatar = None,
                ProfileImage::Background => editor.draft.cover = None,
            }
            let edited = editor.draft.clone();
            editor.uploaded(upload, serde_json::from_value(json!({"name": "new.jpg"})).unwrap());
            assert_eq!(editor.draft, edited);
            assert!(editor.uploading().is_none());
        }
    }

    #[test]
    fn uploaded_image_preserves_reverted_field() {
        for image in [ProfileImage::Avatar, ProfileImage::Background] {
            let mut editor = ProfileEditor::new(&profile());
            match image {
                ProfileImage::Avatar => editor.draft.avatar = None,
                ProfileImage::Background => editor.draft.cover = Some("draft.jpg".into()),
            }
            let upload = editor.start_upload(image).unwrap();
            editor.revert();
            editor.uploaded(upload, serde_json::from_value(json!({"name": "new.jpg"})).unwrap());
            assert!(!editor.is_dirty());
            assert!(editor.uploading().is_none());
        }
    }

    #[test]
    fn editor_matches_uploads_and_saves_across_clones_and_retries() {
        let mut editor = ProfileEditor::new(&profile());
        let original = editor.start_upload(ProfileImage::Background).unwrap();
        let mut copy = editor.clone();
        let own = copy.start_upload(ProfileImage::Background).unwrap();
        let file: Uploaded = serde_json::from_value(json!({"name":"фон", "filename":"аватар"})).unwrap();
        copy.uploaded(original, file.clone());
        copy.upload_failed(original);
        assert_eq!(copy.uploading(), Some(ProfileImage::Background));
        assert_eq!(copy.draft.cover, None);
        copy.upload_failed(own);
        let retry = copy.start_upload(ProfileImage::Background).unwrap();
        copy.uploaded(own, file.clone());
        assert_eq!(copy.draft.cover, None);
        copy.uploaded(retry, file);
        assert_eq!(copy.draft.cover.as_deref(), Some("фон"));
        assert_eq!(editor.uploading(), Some(ProfileImage::Background));
        editor.uploaded(original, serde_json::from_value(json!({})).unwrap());
        assert!(editor.uploading().is_none() && !editor.is_dirty());

        let (original, _) = copy.start_save().unwrap();
        let mut retry_form = copy.clone();
        let (own, _) = retry_form.start_save().unwrap();
        retry_form.saved(original);
        retry_form.save_failed(original);
        assert!(retry_form.is_saving() && retry_form.is_dirty());
        assert!(retry_form.start_upload(ProfileImage::Avatar).is_none());
        retry_form.save_failed(own);
        let (retry, _) = retry_form.start_save().unwrap();
        retry_form.saved(own);
        assert!(retry_form.is_saving());
        retry_form.saved(retry);
        assert!(!retry_form.is_saving() && !retry_form.is_dirty());
        assert!(copy.is_saving() && copy.is_dirty());
    }

    #[test]
    fn settings_form_tracks_what_server_accepted() {
        let mut f: SettingsForm<Vec<ContentFilterRule>> = SettingsForm::new();
        assert!(f.draft_mut().is_none() && f.start_save().is_none());
        let load = f.start_load().unwrap();
        f.loaded(load, Vec::new());
        let rule = ContentFilterRule {
            value: 3,
            kind: FilterKind::Genre,
            site_id: 1,
        };
        f.draft_mut().unwrap().push(rule);
        assert!(f.is_dirty());
        let (save, sent) = f.start_save().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(f.start_save().is_none());
        f.save_failed(save);
        assert!(f.is_dirty());
        let (save, _) = f.start_save().unwrap();
        f.saved(save);
        assert!(!f.is_dirty());
        // Свежие настройки с сервера не затирают несохранённый черновик.
        f.draft_mut().unwrap().clear();
        let load = f.start_load().unwrap();
        f.loaded(load, vec![rule]);
        assert!(f.draft().unwrap().is_empty());

        let mut p = SettingsForm::new();
        let load = p.start_load().unwrap();
        p.loaded(load, PrivacySettings::default());
        assert!(!p.is_dirty());
    }

    #[test]
    fn settings_match_loads_and_saves_across_clones_and_retries() {
        let mut form = SettingsForm::new();
        let original = form.start_load().unwrap();
        let mut copy = form.clone();
        let own = copy.start_load().unwrap();
        assert!(copy.start_load().is_none());
        copy.loaded(original, 9);
        copy.load_failed(original);
        assert!(copy.is_loading() && !copy.is_loaded());
        copy.load_failed(own);
        let retry = copy.start_load().unwrap();
        copy.loaded(own, 9);
        assert!(copy.is_loading());
        copy.loaded(retry, 1);
        *copy.draft_mut().unwrap() = 2;
        let refresh = copy.start_load().unwrap();
        assert!(copy.start_save().is_none());
        copy.loaded(refresh, 3);
        assert_eq!(copy.draft(), Some(&2));
        copy.revert();
        assert_eq!(copy.draft(), Some(&3));

        *copy.draft_mut().unwrap() = 4;
        let (original_save, _) = copy.start_save().unwrap();
        let mut saving = copy.clone();
        let (own, value) = saving.start_save().unwrap();
        assert_eq!(value, 4);
        saving.saved(original_save);
        saving.save_failed(original_save);
        assert!(saving.is_saving() && saving.is_dirty() && saving.start_load().is_none());
        saving.save_failed(own);
        let (retry, _) = saving.start_save().unwrap();
        saving.saved(own);
        assert!(saving.is_saving());
        *saving.draft_mut().unwrap() = 5;
        saving.saved(retry);
        assert!(saving.is_dirty());
        saving.revert();
        assert_eq!(saving.draft(), Some(&4));
        assert!(form.is_loading() && copy.is_saving());
    }

    fn upload_page(items: Vec<UploadRow>, has_next: bool) -> Page<UploadRow> {
        Page {
            items,
            has_next,
            ..Page::empty()
        }
    }

    #[test]
    fn uploads_page_chapter_groups_and_characters_by_filter() {
        let mut u = Uploads::new(14, UploadKind::Chapters, UploadState::Accepted);
        let first = u.next_request().unwrap();
        assert_eq!(
            (first.user_id, first.kind, first.state, first.page),
            (14, UploadKind::Chapters, UploadState::Accepted, 1)
        );
        let group = |title, chapter| {
            UploadRow::Chapters(
                serde_json::from_value(json!({
                    "manga": {"id": title, "slug_url": "x"}, "chapters": [{"id": chapter}]
                }))
                .unwrap(),
            )
        };
        u.apply::<()>(first.ticket(), Ok(upload_page(vec![group(8, 1), group(9, 2)], true)))
            .unwrap();
        let second = u.next_request().unwrap();
        assert_eq!(second.page, 2);
        let added = u
            .apply::<()>(second.ticket(), Ok(upload_page(vec![group(8, 3), group(10, 4)], true)))
            .unwrap();
        assert!(matches!(added, [UploadRow::Chapters(group)] if group.manga.id == 10));
        let old = u.next_request().unwrap();
        u.set(UploadKind::Chapters, UploadState::Rejected);
        let rejected = u.next_request().unwrap();
        assert_eq!((rejected.state, rejected.page), (UploadState::Rejected, 1));
        u.apply::<()>(old.ticket(), Ok(upload_page(vec![group(8, 1)], false)))
            .unwrap();
        assert!(u.items().is_empty() && u.is_loading());
        u.set(UploadKind::Characters, UploadState::Rejected);
        let characters = u.next_request().unwrap();
        assert_eq!((characters.kind, characters.page), (UploadKind::Characters, 1));
        u.apply(rejected.ticket(), Err("сеть")).unwrap();
        assert!(u.is_loading());
        let character = |id| UploadRow::Character(serde_json::from_value(json!({"id":id})).unwrap());
        let added = u
            .apply::<()>(
                characters.ticket(),
                Ok(upload_page(vec![character(8), character(8), character(9)], false)),
            )
            .unwrap();
        assert!(
            matches!(added, [UploadRow::Character(a), UploadRow::Character(b)] if (a.card.id, b.card.id) == (8, 9))
        );
        assert!(!u.has_next());
    }

    #[test]
    fn uploads_skip_unkeyed_cards_and_continue_paging() {
        let mut u = Uploads::new(14, UploadKind::Cards, UploadState::Draft);
        let first = u.next_request().unwrap();
        assert_eq!((first.kind, first.state), (UploadKind::Cards, UploadState::Draft));
        let cards = |values: Vec<Value>, more| upload_page(values.into_iter().map(UploadRow::Card).collect(), more);
        let invalid = cards(
            vec![json!({}), json!({"id":null}), json!({"id":-1}), json!({"id":"нет"})],
            true,
        );
        assert!(u.apply::<()>(first.ticket(), Ok(invalid)).unwrap().is_empty());
        let second = u.next_request().unwrap();
        assert_eq!(second.page, 2);
        let mut copy = u.clone();
        let own = copy.next_request().unwrap();
        copy.apply::<()>(second.ticket(), Ok(Page::empty())).unwrap();
        assert!(copy.is_loading() && copy.next_request().is_none());
        let valid = cards(
            vec![json!({"id":0}), json!({"id":8}), json!({"id":"8"}), json!({"id":"9"})],
            false,
        );
        let added = copy.apply::<()>(own.ticket(), Ok(valid)).unwrap();
        assert_eq!(added.len(), 3);
        assert!(matches!(&added[2], UploadRow::Card(card) if card["id"] == "9"));
        assert!(!copy.has_next() && !copy.is_loading());
        assert!(u.is_loading());
        u.reload();
        let fresh = u.next_request().unwrap();
        u.apply(second.ticket(), Err("сеть")).unwrap();
        assert!(u.is_loading() && fresh.page == 1);
    }
}
