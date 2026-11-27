//! Коллекционные карты. Оболочка выполняет запросы по меткам, а прогресс альбома,
//! остаток осколков и содержимое папок подтверждает сервер.

use std::collections::BTreeSet;

use libsocial::cards::{
    AlbumDetails, AlbumEntry, AlbumQuery, AlbumsOverview, Card, CardConstants, CardFolders, CardOwner, CardQuery,
    CardStatistics, InventoryItem, InventoryPage, InventoryQuery, Rank, ShardExchange, SlotsQuery, TitleKind,
    TitleShards, UserAlbum, UserAlbumsQuery,
};
use libsocial::{Client, Error, Page, Result};

use crate::paging::{Busy, Listing, Pending, Section, Ticket};

/// Справочник нужен ещё до выбора фильтра каталога.
#[derive(Debug)]
pub struct ConstantsRequest;

impl ConstantsRequest {
    /// Названия и оформление рангов общие для всех страниц.
    pub async fn run(self, client: &Client) -> Result<CardConstants> {
        client.card_constants().await
    }
}

/// Условия каталога остаются теми, с которыми началось листание.
#[derive(Debug)]
pub struct CatalogRequest(CardQuery);

impl CatalogRequest {
    /// Номер страницы уже выбран списком.
    pub async fn run(self, client: &Client) -> Result<Page<Card>> {
        client.cards(&self.0).await
    }
}

/// Каталог карт сохраняет справочник при смене условий поиска.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    query: CardQuery,
    list: Listing<Card>,
    constants: Section<CardConstants>,
}

impl Catalog {
    /// Первую страницу определяет список, в том числе при открытии с готовым фильтром.
    pub fn new(query: CardQuery) -> Self {
        Self {
            query,
            ..Self::default()
        }
    }

    /// Номер страницы из формы не влияет на уже загруженные строки.
    pub fn set_filter(&mut self, query: CardQuery) {
        let old = &self.query;
        if old.text != query.text
            || old.limit != query.limit
            || old.sort != query.sort
            || old.descending != query.descending
            || old.rank != query.rank
            || old.site != query.site
            || old.site_id != query.site_id
            || old.animated_only != query.animated_only
            || old.media != query.media
            || old.trade_catalog != query.trade_catalog
        {
            self.query = query;
            self.reload();
        }
    }

    /// Обновление сохраняет выбранные условия.
    pub fn reload(&mut self) {
        self.list.reset();
    }

    /// По списку оболочка определяет, нужна ли кнопка продолжения.
    pub fn list(&self) -> &Listing<Card> {
        &self.list
    }

    /// Следующая страница доступна после ответа на предыдущую.
    pub fn next_request(&mut self) -> Option<(Ticket, CatalogRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            CatalogRequest(CardQuery {
                page,
                ..self.query.clone()
            }),
        ))
    }

    /// При сдвиге границ страниц строки сохраняют своё место.
    pub fn apply(&mut self, ticket: Ticket, result: Result<Page<Card>>) -> Result<()> {
        self.list.apply(ticket, result, |row| row.id).map(drop)
    }

    /// Имена и оформление нужны независимо от состояния поиска.
    pub fn constants(&self) -> &Section<CardConstants> {
        &self.constants
    }

    /// Один справочник подходит всем страницам каталога.
    pub fn start_constants(&mut self) -> Option<(Ticket, ConstantsRequest)> {
        Some((self.constants.start()?, ConstantsRequest))
    }

    /// Ответ для прежнего экрана не меняет подписи фильтров.
    pub fn constants_loaded(&mut self, ticket: Ticket, result: Result<CardConstants>) {
        self.constants.finish(ticket, result);
    }
}

/// Карту можно открыть по ссылке со slug или по числовому id.
#[derive(Debug)]
pub struct CardRequest(String);

impl CardRequest {
    /// Подробности карты приходят отдельно от каталога.
    pub async fn run(self, client: &Client) -> Result<Card> {
        client.card(&self.0).await
    }
}

/// У владельцев отдельная пагинация, привязанная к числовому id карты.
#[derive(Debug)]
pub struct OwnersRequest {
    card_id: u64,
    available_for_exchange: bool,
    page: u32,
}

impl OwnersRequest {
    /// Фильтр означает наличие свободного экземпляра у владельца.
    pub async fn run(self, client: &Client) -> Result<Page<CardOwner>> {
        client
            .card_owners(self.card_id, self.available_for_exchange, self.page, None)
            .await
    }
}

/// Ссылка может содержать только slug. Id для запроса владельцев даст сама карта.
#[derive(Debug, Clone)]
pub struct CardPage {
    id_or_slug: String,
    section: Section<Card>,
    owners: Listing<CardOwner>,
    available_for_exchange: bool,
}

impl CardPage {
    /// У каждой открытой карты свои метки запросов.
    pub fn new(id_or_slug: impl ToString) -> Self {
        Self {
            id_or_slug: id_or_slug.to_string(),
            section: Section::new(),
            owners: Listing::new(),
            available_for_exchange: false,
        }
    }

    /// Полные данные и ошибка загрузки нужны оболочке отдельно от списка владельцев.
    pub fn section(&self) -> &Section<Card> {
        &self.section
    }

    /// Старые ответы утрачивают силу и для карты, и для её владельцев.
    pub fn reload(&mut self) {
        self.section.reset();
        self.owners.reset();
    }

    /// После ошибки ссылку можно открыть повторно.
    pub fn start_load(&mut self) -> Option<(Ticket, CardRequest)> {
        Some((self.section.start()?, CardRequest(self.id_or_slug.clone())))
    }

    /// Другая карта в ответе не должна стать источником id для владельцев.
    pub fn loaded(&mut self, ticket: Ticket, result: Result<Card>) {
        self.section.finish(
            ticket,
            result.and_then(|card| {
                let matches = match self.id_or_slug.parse::<u64>() {
                    Ok(id) => card.id == id,
                    Err(_) => self.id_or_slug == card.slug || self.id_or_slug == card.slug_url,
                };
                if matches && card.id != 0 && !self.id_or_slug.is_empty() {
                    Ok(card)
                } else {
                    Err(Error::Other("Пришла другая карта. Обновите страницу.".into()))
                }
            }),
        );
    }

    /// Фильтр наличия свободных экземпляров не меняет саму карту.
    pub fn set_available_for_exchange(&mut self, available: bool) {
        if self.available_for_exchange != available {
            self.available_for_exchange = available;
            self.owners.reset();
        }
    }

    /// Предпросмотр внутри карты может содержать лишь часть владельцев.
    pub fn owners(&self) -> &Listing<CardOwner> {
        &self.owners
    }

    /// Запросу нужен id карты даже при переходе по slug.
    pub fn next_owners_request(&mut self) -> Option<(Ticket, OwnersRequest)> {
        let card_id = self.section.get()?.id;
        let (ticket, page) = self.owners.start()?;
        Some((
            ticket,
            OwnersRequest {
                card_id,
                available_for_exchange: self.available_for_exchange,
                page,
            },
        ))
    }

    /// Несколько экземпляров не превращают владельца в несколько строк.
    pub fn apply_owners(&mut self, ticket: Ticket, result: Result<Page<CardOwner>>) -> Result<()> {
        self.owners.apply(ticket, result, |owner| owner.id).map(drop)
    }
}

/// Страница относится к одному профилю и фильтру.
#[derive(Debug)]
pub struct InventoryRequest(u64, InventoryQuery);

impl InventoryRequest {
    /// Вместе со строками приходят сведения об ограничениях сайта.
    pub async fn run(self, client: &Client) -> Result<InventoryPage> {
        client.inventory(self.0, &self.1).await
    }
}

/// Папки профиля нужны и для фильтра, и для переноса.
#[derive(Debug)]
pub struct FoldersRequest(u64);

impl FoldersRequest {
    /// Сервер учитывает доступность приватных папок.
    pub async fn run(self, client: &Client) -> Result<CardFolders> {
        client.card_folders(self.0).await
    }
}

/// Счётчики по рангам относятся ко всему инвентарю.
#[derive(Debug)]
pub struct StatisticsRequest(u64);

impl StatisticsRequest {
    /// Фильтр открытой страницы на статистику не влияет.
    pub async fn run(self, client: &Client) -> Result<CardStatistics> {
        client.card_statistics(self.0).await
    }
}

/// Ручная блокировка относится к экземпляру, даже если в списке две одинаковые карты.
#[derive(Debug)]
pub struct LockStep {
    instance_id: u64,
    locked: bool,
}

impl LockStep {
    /// Для снятия блокировки 404 может означать исчезновение экземпляра.
    /// Ошибка доходит до экрана, чтобы тот перечитал список.
    pub async fn run(self, client: &Client) -> Result<()> {
        if self.locked {
            client.lock_instance(self.instance_id).await
        } else {
            client.unlock_instance(self.instance_id).await
        }
    }
}

#[derive(Debug)]
enum FolderAction {
    Create {
        name: String,
        public: bool,
    },
    Update {
        id: u64,
        name: String,
        color: Option<String>,
        public: bool,
    },
    Delete(u64),
    Reorder(Vec<u64>),
    Move {
        ids: Vec<u64>,
        folder: Option<u64>,
    },
}

/// Параметры записи отделены от формы, которую можно менять во время запроса.
#[derive(Debug)]
pub struct FolderStep(FolderAction);

impl FolderStep {
    /// Сервер может подтвердить запись без данных для показа папки.
    pub async fn run(self, client: &Client) -> Result<()> {
        match self.0 {
            FolderAction::Create { name, public } => client.create_card_folder(&name, public).await.map(drop),
            FolderAction::Update {
                id,
                name,
                color,
                public,
            } => client
                .update_card_folder(id, &name, color.as_deref(), public)
                .await
                .map(drop),
            FolderAction::Delete(id) => deleted(client.delete_card_folder(id).await),
            FolderAction::Reorder(ids) => client.reorder_card_folders(&ids).await,
            FolderAction::Move { ids, folder } => client.move_to_card_folder(&ids, folder).await,
        }
    }
}

// Повторный DELETE уже удалённой папки подтверждает нужное состояние.
fn deleted(result: Result<()>) -> Result<()> {
    match result {
        Err(Error::NotFound) => Ok(()),
        other => other,
    }
}

#[derive(Debug)]
enum FolderChange {
    Edit,
    Delete,
    Move(Vec<u64>),
}

/// Инвентарь можно читать в чужом профиле. Для записи важен владелец открытого экрана.
#[derive(Debug)]
pub struct Inventory {
    user_id: u64,
    viewer_id: Option<u64>,
    query: InventoryQuery,
    list: Listing<InventoryItem>,
    hidden_site_cards_count: u64,
    folders: Section<CardFolders>,
    statistics: Section<CardStatistics>,
    selection: BTreeSet<u64>,
    locks: Busy<bool>,
    // Список может быть уже сброшен фильтром, а блокировки его строк ещё в пути.
    locks_in_flight: usize,
    folder_change: Pending<FolderChange>,
}

impl Clone for Inventory {
    fn clone(&self) -> Self {
        Self {
            user_id: self.user_id,
            viewer_id: self.viewer_id,
            query: self.query.clone(),
            list: self.list.clone(),
            hidden_site_cards_count: self.hidden_site_cards_count,
            folders: self.folders.clone(),
            statistics: self.statistics.clone(),
            selection: self.selection.clone(),
            locks: Busy::new(),
            locks_in_flight: 0,
            folder_change: Pending(None),
        }
    }
}

impl Inventory {
    /// Для гостя оболочка передаёт пустой id зрителя.
    pub fn new(user_id: u64, viewer_id: Option<u64>, query: InventoryQuery) -> Self {
        Self {
            user_id,
            viewer_id,
            query,
            list: Listing::new(),
            hidden_site_cards_count: 0,
            folders: Section::new(),
            statistics: Section::new(),
            selection: BTreeSet::new(),
            locks: Busy::new(),
            locks_in_flight: 0,
            folder_change: Pending(None),
        }
    }

    /// Даже доступный для чтения чужой профиль нельзя менять.
    pub fn is_own(&self) -> bool {
        self.viewer_id == Some(self.user_id)
    }

    /// Чтение новых страниц ждёт окончания записей по старым строкам.
    pub fn is_busy(&self) -> bool {
        self.locks_in_flight != 0 || self.folder_pending()
    }

    /// Во время переноса или правки папок кнопки записи ждут общего ответа.
    pub fn folder_pending(&self) -> bool {
        self.folder_change.is_busy()
    }

    /// У разных экземпляров одной карты кнопки блокировки независимы.
    pub fn lock_pending(&self, instance_id: u64) -> bool {
        self.locks.contains(instance_id)
    }

    /// При смене фильтра старый выбор не должен попасть в перенос с новой страницы.
    pub fn set_filter(&mut self, query: InventoryQuery) {
        let old = &self.query;
        if old.text != query.text
            || old.limit != query.limit
            || old.sort != query.sort
            || old.descending != query.descending
            || old.rank != query.rank
            || old.kind != query.kind
            || old.element != query.element
            || old.site_id != query.site_id
            || old.folder_id != query.folder_id
            || old.only_free != query.only_free
            || old.user_locked != query.user_locked
            || old.only_duplicates != query.only_duplicates
            || old.locked_last != query.locked_last
        {
            self.query = query;
            self.reset_list();
            self.selection.clear();
        }
    }

    fn reset_list(&mut self) {
        self.list.reset();
        self.hidden_site_cards_count = 0;
    }

    /// Уже отправленные записи переживают обновление профиля.
    pub fn reload(&mut self) {
        self.reset_list();
        self.selection.clear();
        self.folders.reset();
        self.statistics.reset();
    }

    /// Строки различаются по экземпляру, даже если у них общий шаблон карты.
    pub fn list(&self) -> &Listing<InventoryItem> {
        &self.list
    }

    /// Для подписи об ограничениях сайта нужен счётчик последней принятой страницы.
    pub fn hidden_site_cards_count(&self) -> u64 {
        self.hidden_site_cards_count
    }

    /// Метка страницы действует только при текущем фильтре.
    pub fn next_request(&mut self) -> Option<(Ticket, InventoryRequest)> {
        if self.is_busy() {
            return None;
        }
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            InventoryRequest(
                self.user_id,
                InventoryQuery {
                    page,
                    ..self.query.clone()
                },
            ),
        ))
    }

    /// Устаревшая страница не меняет даже подпись о скрытых картах.
    pub fn apply(&mut self, ticket: Ticket, result: Result<InventoryPage>) -> Result<()> {
        if ticket != self.list.fresh_ticket() {
            return Ok(());
        }
        let page = result.map(|reply| {
            self.hidden_site_cards_count = reply.hidden_site_cards_count;
            reply.page
        });
        self.list.apply(ticket, page, |item| item.id).map(drop)
    }

    /// Количество карт в папке подтверждает сервер после переноса.
    pub fn folders(&self) -> &Section<CardFolders> {
        &self.folders
    }

    /// Чтение после записи увидит новые названия и счётчики.
    pub fn start_folders(&mut self) -> Option<(Ticket, FoldersRequest)> {
        if self.is_busy() {
            return None;
        }
        Some((self.folders.start()?, FoldersRequest(self.user_id)))
    }

    /// Папки прежнего профиля не попадут в меню переноса.
    pub fn folders_loaded(&mut self, ticket: Ticket, result: Result<CardFolders>) {
        self.folders.finish(ticket, result);
    }

    /// Сводка по рангам не зависит от открытой папки.
    pub fn statistics(&self) -> &Section<CardStatistics> {
        &self.statistics
    }

    /// Статистику можно прочитать отдельно от списка.
    pub fn start_statistics(&mut self) -> Option<(Ticket, StatisticsRequest)> {
        if self.is_busy() {
            return None;
        }
        Some((self.statistics.start()?, StatisticsRequest(self.user_id)))
    }

    /// Сводку другого пользователя нельзя показывать над инвентарём.
    pub fn statistics_loaded(&mut self, ticket: Ticket, result: Result<CardStatistics>) {
        self.statistics.finish(
            ticket,
            result.and_then(|stats| {
                if stats.user_id == self.user_id {
                    Ok(stats)
                } else {
                    Err(Error::Other(
                        "Пришла статистика другого профиля. Обновите страницу.".into(),
                    ))
                }
            }),
        );
    }

    /// Ручную блокировку меняет владелец, если сервер разрешил это для строки.
    pub fn set_locked(&mut self, instance_id: u64, locked: bool) -> Option<(Ticket, LockStep)> {
        if !self.is_own() || self.folder_pending() {
            return None;
        }
        let row = self.list.find(|row| row.id == instance_id)?;
        if !row.can_manage_user_lock || row.user_locked == locked {
            return None;
        }
        let ticket = self.locks.begin(instance_id, locked)?;
        self.locks_in_flight += 1;
        Some((ticket, LockStep { instance_id, locked }))
    }

    /// Метка связывает ответ с экземпляром. При фильтре по ручной блокировке список
    /// нужно перечитать, поскольку изменился его состав. Без фильтра достаточно обновить строку.
    /// При ошибке экземпляр мог исчезнуть, поэтому снимаем с него выбор и перечитываем список.
    pub fn finish_lock(&mut self, ticket: Ticket, result: Result<()>) -> Result<()> {
        let Some((instance_id, locked)) = self.locks.end_ticket(ticket) else {
            return Ok(());
        };
        self.locks_in_flight -= 1;
        if let Err(error) = result {
            self.selection.remove(&instance_id);
            self.reset_list();
            return Err(error);
        }
        if self.query.user_locked.is_some() {
            self.reset_list();
        } else if let Some(row) = self.list.find_mut(|row| row.id == instance_id) {
            row.user_locked = locked;
        }
        Ok(())
    }

    /// Выбор хранит id экземпляров, которые API принимает как `item_user_id`.
    pub fn selection(&self) -> &BTreeSet<u64> {
        &self.selection
    }

    /// Выбор можно менять, пока сервер переносит ранее отмеченные строки.
    pub fn set_selected(&mut self, instance_id: u64, selected: bool) {
        if !selected {
            self.selection.remove(&instance_id);
        } else if self.is_own() && self.list.find(|row| row.id == instance_id).is_some() {
            self.selection.insert(instance_id);
        }
    }

    fn begin_folder(&mut self, action: FolderAction, change: FolderChange) -> Option<(Ticket, FolderStep)> {
        if !self.is_own() || self.is_busy() {
            return None;
        }
        Some((self.folder_change.start(change)?, FolderStep(action)))
    }

    /// Пустое после обрезки пробелов имя сайт не примет.
    pub fn create_folder(&mut self, name: &str, public: bool) -> Option<(Ticket, FolderStep)> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        self.begin_folder(
            FolderAction::Create {
                name: name.into(),
                public,
            },
            FolderChange::Edit,
        )
    }

    /// Название, цвет и видимость уходят одним снимком формы.
    pub fn update_folder(
        &mut self,
        id: u64,
        name: &str,
        color: Option<String>,
        public: bool,
    ) -> Option<(Ticket, FolderStep)> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        self.begin_folder(
            FolderAction::Update {
                id,
                name: name.into(),
                color,
                public,
            },
            FolderChange::Edit,
        )
    }

    /// После удаления экземпляры могут потерять прежний id папки.
    pub fn delete_folder(&mut self, id: u64) -> Option<(Ticket, FolderStep)> {
        self.begin_folder(FolderAction::Delete(id), FolderChange::Delete)
    }

    /// Устаревший порядок из формы не должен затереть добавленную папку.
    pub fn reorder_folders(&mut self, order: &[u64]) -> Option<(Ticket, FolderStep)> {
        let folders = &self.folders.get()?.folders;
        let ids: BTreeSet<_> = folders.iter().map(|folder| folder.id).collect();
        if ids.is_empty() || order.len() != ids.len() || ids != order.iter().copied().collect() {
            return None;
        }
        self.begin_folder(FolderAction::Reorder(order.to_vec()), FolderChange::Edit)
    }

    /// Пустое назначение убирает выбранные экземпляры из папок.
    /// В запрос попадают только строки текущего списка: после перечитывания часть выбора могла исчезнуть.
    pub fn move_selected(&mut self, folder: Option<u64>) -> Option<(Ticket, FolderStep)> {
        let mut ids: Vec<_> = self
            .list
            .items()
            .iter()
            .map(|row| row.id)
            .filter(|id| self.selection.contains(id))
            .collect();
        if ids.is_empty() {
            return None;
        }
        ids.sort_unstable();
        self.begin_folder(
            FolderAction::Move {
                ids: ids.clone(),
                folder,
            },
            FolderChange::Move(ids),
        )
    }

    /// Счётчики приходится перечитать и при потере ответа. Только подтверждённый
    /// перенос снимает выбор, причём лишь со строк отправленного снимка.
    pub fn finish_folder(&mut self, ticket: Ticket, result: Result<()>) -> Result<()> {
        let Some(change) = self.folder_change.finish(ticket) else {
            return Ok(());
        };
        self.folders.reset();
        match change {
            FolderChange::Edit => {}
            FolderChange::Delete => self.reset_list(),
            FolderChange::Move(ids) => {
                self.reset_list();
                if result.is_ok() {
                    for id in ids {
                        self.selection.remove(&id);
                    }
                }
            }
        }
        result
    }
}

/// Снимок условий общего каталога альбомов.
#[derive(Debug)]
pub struct AlbumCatalogRequest(AlbumQuery);

impl AlbumCatalogRequest {
    /// Состав страницы и порядок определяет сервер.
    pub async fn run(self, client: &Client) -> Result<Page<AlbumEntry>> {
        client.card_albums(&self.0).await
    }
}

/// Общий каталог альбомов доступен независимо от открытого профиля.
#[derive(Debug, Clone, Default)]
pub struct AlbumCatalog {
    query: AlbumQuery,
    list: Listing<AlbumEntry>,
}

impl AlbumCatalog {
    /// Первую страницу определяет список, в том числе при открытии с готовым фильтром.
    pub fn new(query: AlbumQuery) -> Self {
        Self {
            query,
            ..Self::default()
        }
    }

    /// Номер страницы из формы не влияет на уже загруженные строки.
    pub fn set_filter(&mut self, query: AlbumQuery) {
        let old = &self.query;
        if old.text != query.text
            || old.site_id != query.site_id
            || old.sort != query.sort
            || old.descending != query.descending
            || old.kind != query.kind
            || old.status != query.status
            || old.liked_by_me != query.liked_by_me
            || old.user_status != query.user_status
        {
            self.query = query;
            self.reload();
        }
    }

    /// Обновление сохраняет выбранные условия.
    pub fn reload(&mut self) {
        self.list.reset();
    }

    /// По списку оболочка определяет, нужна ли кнопка продолжения.
    pub fn list(&self) -> &Listing<AlbumEntry> {
        &self.list
    }

    /// Следующая страница доступна после ответа на предыдущую.
    pub fn next_request(&mut self) -> Option<(Ticket, AlbumCatalogRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            AlbumCatalogRequest(AlbumQuery {
                page,
                ..self.query.clone()
            }),
        ))
    }

    /// При сдвиге границ страниц строки сохраняют своё место.
    pub fn apply(&mut self, ticket: Ticket, result: Result<Page<AlbumEntry>>) -> Result<()> {
        self.list.apply(ticket, result, |row| row.album.album_id).map(drop)
    }
}

/// Прогресс в списке относится к владельцу открытого профиля.
#[derive(Debug)]
pub struct UserAlbumsRequest(u64, UserAlbumsQuery);

impl UserAlbumsRequest {
    /// Список запрашивается со своей сортировкой.
    pub async fn run(self, client: &Client) -> Result<Page<UserAlbum>> {
        client.user_albums(self.0, &self.1).await
    }
}

/// Сводка учитывает сайт из фильтра профиля.
#[derive(Debug)]
pub struct OverviewRequest(u64, Option<u8>);

impl OverviewRequest {
    /// Для сводки не нужны отдельные страницы списка.
    pub async fn run(self, client: &Client) -> Result<AlbumsOverview> {
        client.user_albums_overview(self.0, self.1).await
    }
}

/// Слоты и право на награду приходят в подробном альбоме.
#[derive(Debug)]
pub struct AlbumRequest(u64, SlotsQuery);

impl AlbumRequest {
    /// Страница слотов соответствует выбору при открытии запроса.
    pub async fn run(self, client: &Client) -> Result<AlbumDetails> {
        client.card_album(self.0, &self.1).await
    }
}

/// Одна явная попытка забрать награду своего альбома.
#[derive(Debug)]
pub struct ClaimStep {
    user_id: u64,
    album_id: u64,
}

impl ClaimStep {
    /// После POST актуальный прогресс нужно прочитать у сервера.
    pub async fn run(self, client: &Client) -> Result<()> {
        client.claim_album_reward(self.user_id, self.album_id).await.map(drop)
    }
}

/// Список профиля и открытый из него альбом делят сводку, которую меняет награда.
#[derive(Debug)]
pub struct Albums {
    user_id: Option<u64>,
    viewer_id: Option<u64>,
    query: UserAlbumsQuery,
    list: Listing<UserAlbum>,
    overview: Section<AlbumsOverview>,
    album_id: Option<u64>,
    slots: SlotsQuery,
    album: Section<AlbumDetails>,
    claim: Pending<()>,
    // После POST обе вкладки должны получить подтверждённый прогресс.
    needs_overview: bool,
}

impl Clone for Albums {
    fn clone(&self) -> Self {
        let mut copy = Self {
            user_id: self.user_id,
            viewer_id: self.viewer_id,
            query: self.query.clone(),
            list: self.list.clone(),
            overview: self.overview.clone(),
            album_id: self.album_id,
            slots: self.slots.clone(),
            album: self.album.clone(),
            claim: Pending(None),
            needs_overview: self.needs_overview,
        };
        if self.claim.is_busy() {
            copy.refresh_reward();
        }
        copy
    }
}

impl Albums {
    /// В каталоге без профиля `user_id` пуст. Слоты доступны и при таком переходе,
    /// а для запроса награды понадобится профиль самого зрителя.
    pub fn new(user_id: Option<u64>, viewer_id: Option<u64>, query: UserAlbumsQuery) -> Self {
        Self {
            user_id,
            viewer_id,
            query,
            list: Listing::new(),
            overview: Section::new(),
            album_id: None,
            slots: SlotsQuery::default(),
            album: Section::new(),
            claim: Pending(None),
            needs_overview: false,
        }
    }

    /// Сводка зависит от сайта, сортировка списка её не меняет.
    pub fn set_filter(&mut self, query: UserAlbumsQuery) {
        let old = &self.query;
        if old.site_id != query.site_id {
            self.overview.reset();
        }
        if old.site_id != query.site_id
            || old.per_page != query.per_page
            || old.sort != query.sort
            || old.descending != query.descending
            || old.status != query.status
        {
            self.query = query;
            self.list.reset();
        }
    }

    /// При обновлении сохраняются выбранный альбом и условия просмотра.
    pub fn reload(&mut self) {
        self.list.reset();
        self.overview.reset();
        self.album.reset();
    }

    /// У строк профиля свой прогресс и своя пагинация.
    pub fn list(&self) -> &Listing<UserAlbum> {
        &self.list
    }

    /// Чтение после награды увидит подтверждённое состояние профиля.
    pub fn next_request(&mut self) -> Option<(Ticket, UserAlbumsRequest)> {
        if self.is_claiming() {
            return None;
        }
        let user_id = self.user_id?;
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            UserAlbumsRequest(
                user_id,
                UserAlbumsQuery {
                    page,
                    ..self.query.clone()
                },
            ),
        ))
    }

    /// Один альбом занимает одну строку и при сдвиге страниц.
    pub fn apply(&mut self, ticket: Ticket, result: Result<Page<UserAlbum>>) -> Result<()> {
        self.list.apply(ticket, result, |row| row.album_id).map(drop)
    }

    /// Сводку можно показать до загрузки списка.
    pub fn overview(&self) -> &Section<AlbumsOverview> {
        &self.overview
    }

    /// Прогресс запрашивается для сайта, выбранного в профиле.
    pub fn start_overview(&mut self) -> Option<(Ticket, OverviewRequest)> {
        if self.is_claiming() {
            return None;
        }
        let user_id = self.user_id?;
        Some((self.overview.start()?, OverviewRequest(user_id, self.query.site_id)))
    }

    /// Только прочитанная сводка разрешает следующую попытку после награды.
    pub fn overview_loaded(&mut self, ticket: Ticket, result: Result<AlbumsOverview>) {
        self.overview.finish(ticket, result);
        if self.overview.get().is_some() {
            self.needs_overview = false;
        }
    }

    /// При переходе к другому альбому его слоты открываются с первой страницы.
    pub fn open_album(&mut self, id: u64) {
        if self.album_id != Some(id) {
            self.album_id = Some(id);
            self.slots = SlotsQuery::default();
            self.album.reset();
        }
    }

    /// Страница слотов приходит внутри альбома, поэтому её номер тоже часть запроса.
    pub fn set_slots(&mut self, query: SlotsQuery) {
        let old = &self.slots;
        if old.page.max(1) != query.page.max(1)
            || old.per_page != query.per_page
            || old.status != query.status
            || old.rank != query.rank
            || old.version != query.version
            || old.only_duplicates != query.only_duplicates
            || old.sort != query.sort
            || old.descending != query.descending
        {
            self.slots = query;
            self.album.reset();
        }
    }

    /// Право на награду берётся из подробностей открытого альбома.
    pub fn album(&self) -> &Section<AlbumDetails> {
        &self.album
    }

    /// Смена фильтра во время записи откладывает чтение до её ответа.
    pub fn start_album(&mut self) -> Option<(Ticket, AlbumRequest)> {
        if self.is_claiming() {
            return None;
        }
        let id = self.album_id?;
        Some((self.album.start()?, AlbumRequest(id, self.slots.clone())))
    }

    /// Ошибочный id не должен разрешить награду другого альбома.
    pub fn album_loaded(&mut self, ticket: Ticket, result: Result<AlbumDetails>) {
        self.album.finish(
            ticket,
            result.and_then(|album| {
                if Some(album.entry.album.album_id) == self.album_id {
                    Ok(album)
                } else {
                    Err(Error::Other("Пришёл другой альбом. Обновите страницу.".into()))
                }
            }),
        );
    }

    /// Повторное нажатие не должно потратить цену награды дважды.
    pub fn is_claiming(&self) -> bool {
        self.claim.is_busy()
    }

    /// Оболочка вызывает POST по явному выбору владельца при свежем разрешении сервера.
    pub fn claim_reward(&mut self) -> Option<(Ticket, ClaimStep)> {
        let user_id = self.user_id?;
        if self.viewer_id != Some(user_id) || self.needs_overview || !self.album.get()?.entry.can_claim {
            return None;
        }
        let album_id = self.album_id?;
        Some((self.claim.start(())?, ClaimStep { user_id, album_id }))
    }

    fn refresh_reward(&mut self) {
        self.reload();
        self.needs_overview = true;
    }

    /// Потерянный ответ не доказывает, что награда осталась доступна.
    pub fn finish_claim(&mut self, ticket: Ticket, result: Result<()>) -> Result<()> {
        if self.claim.finish(ticket).is_none() {
            return Ok(());
        }
        self.refresh_reward();
        result
    }
}

/// Баланс ведётся отдельно для каждого тайтла.
#[derive(Debug)]
pub struct ShardsRequest(TitleKind, u64);

impl ShardsRequest {
    /// Вид тайтла нужен и при совпадении числовых id.
    pub async fn run(self, client: &Client) -> Result<TitleShards> {
        client.title_shards(self.0, self.1).await
    }
}

/// Выбранный ранг фиксируется до расходования осколков.
#[derive(Debug)]
pub struct ExchangeStep {
    kind: TitleKind,
    title_id: u64,
    rank: Rank,
}

impl ExchangeStep {
    /// Из ответа оболочке нужны и полученная карта, и исходные данные обмена.
    pub async fn run(self, client: &Client) -> Result<ShardExchange> {
        client.exchange_shards(self.kind, self.title_id, self.rank).await
    }
}

/// Баланс и последний результат обмена принадлежат одному тайтлу.
#[derive(Debug)]
pub struct Shards {
    kind: TitleKind,
    title_id: u64,
    section: Section<TitleShards>,
    exchange: Pending<()>,
    last_exchange: Option<ShardExchange>,
}

impl Clone for Shards {
    fn clone(&self) -> Self {
        Self {
            kind: self.kind,
            title_id: self.title_id,
            // Копия не получит ответа на расход осколков, ей нужен свежий баланс.
            section: if self.is_exchanging() {
                Section::new()
            } else {
                self.section.clone()
            },
            exchange: Pending(None),
            last_exchange: self.last_exchange.clone(),
        }
    }
}

impl Shards {
    /// При совпадении числовых id манга и аниме всё равно имеют разные балансы.
    pub fn new(kind: TitleKind, title_id: u64) -> Self {
        Self {
            kind,
            title_id,
            section: Section::new(),
            exchange: Pending(None),
            last_exchange: None,
        }
    }

    /// В разделе есть и баланс, и цены доступных рангов.
    pub fn section(&self) -> &Section<TitleShards> {
        &self.section
    }

    /// Обновление баланса сохраняет результат обмена для показа.
    pub fn reload(&mut self) {
        self.section.reset();
    }

    /// Чтение ждёт завершения расходной операции.
    pub fn start_load(&mut self) -> Option<(Ticket, ShardsRequest)> {
        if self.is_exchanging() {
            return None;
        }
        Some((self.section.start()?, ShardsRequest(self.kind, self.title_id)))
    }

    /// Для обмена должны совпасть id и тип тайтла из ответа. Сервер указывает `manga` и для ранобэ.
    pub fn loaded(&mut self, ticket: Ticket, result: Result<TitleShards>) {
        self.section.finish(
            ticket,
            result.and_then(|shards| {
                if shards.title.id == self.title_id && shards.title.kind == self.kind.as_str() {
                    Ok(shards)
                } else {
                    Err(Error::Other("Пришли осколки другого тайтла. Обновите страницу.".into()))
                }
            }),
        );
    }

    /// Пока не пришёл ответ, кнопки всех рангов ждут одного обмена.
    pub fn is_exchanging(&self) -> bool {
        self.exchange.is_busy()
    }

    /// Обмен требует явного выбора ранга, доступного при прочитанном балансе.
    pub fn exchange(&mut self, rank: Rank) -> Option<(Ticket, ExchangeStep)> {
        if rank == Rank::S || !self.section.get()?.option(rank)?.can_exchange {
            return None;
        }
        Some((
            self.exchange.start(())?,
            ExchangeStep {
                kind: self.kind,
                title_id: self.title_id,
                rank,
            },
        ))
    }

    /// Даже ответ без карты завершает обмен. После ошибки баланс тоже неизвестен.
    pub fn finish_exchange(&mut self, ticket: Ticket, result: Result<ShardExchange>) -> Result<()> {
        if self.exchange.finish(ticket).is_none() {
            return Ok(());
        }
        self.reload();
        self.last_exchange = Some(result?);
        Ok(())
    }

    /// Сервер может подтвердить обмен без изображения полученной карты.
    pub fn last_exchange(&self) -> Option<&ShardExchange> {
        self.last_exchange.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsocial::cards::{CardFolder, ExchangeOption, ShardTitle, SlotStatus};
    use serde_json::json;

    fn card(id: u64) -> Card {
        serde_json::from_value(json!({"id": id, "slug": "karta", "slug_url": format!("{id}--karta")})).unwrap()
    }

    #[test]
    fn catalog_restarts_filter_and_keeps_constants() {
        let mut catalog = Catalog::default();
        let (constants, _) = catalog.start_constants().unwrap();
        catalog.constants_loaded(Ticket::new(), Err(Error::NotFound));
        assert!(catalog.start_constants().is_none());
        let (first, _) = catalog.next_request().unwrap();
        catalog
            .apply(
                first,
                Ok(Page {
                    items: vec![card(3)],
                    has_next: true,
                    ..Page::empty()
                }),
            )
            .unwrap();
        let (old, request) = catalog.next_request().unwrap();
        assert_eq!(request.0.page, 2);
        let filter = CardQuery {
            rank: Some(Rank::A),
            page: 9,
            ..Default::default()
        };
        catalog.set_filter(filter.clone());
        let (current, request) = catalog.next_request().unwrap();
        assert_eq!((request.0.page, request.0.rank), (1, Some(Rank::A)));
        catalog.set_filter(CardQuery { page: 5, ..filter });
        catalog.apply(old, Err(Error::Forbidden)).unwrap();
        catalog.apply(Ticket::new(), Ok(Page::empty())).unwrap();
        assert!(catalog.list().is_loading());
        assert!(catalog.list().items().is_empty());
        catalog
            .apply(
                current,
                Ok(Page {
                    items: vec![card(7), card(7)],
                    ..Page::empty()
                }),
            )
            .unwrap();
        assert_eq!(catalog.list().items().len(), 1);
        assert!(catalog.next_request().is_none());
        catalog.constants_loaded(constants, Ok(CardConstants::default()));
        assert!(catalog.constants().get().is_some());
        assert!(catalog.start_constants().is_none());
    }

    #[test]
    fn card_checks_id_or_slug_and_releases_odd_answers() {
        for key in ["7", "karta", "7--karta"] {
            let mut page = CardPage::new(key);
            let (stale, req) = page.start_load().unwrap();
            assert_eq!(req.0, key);
            page.reload();
            let (current, _) = page.start_load().unwrap();
            page.loaded(stale, Ok(card(7)));
            page.loaded(Ticket::new(), Err(Error::Forbidden));
            assert!(page.section().is_loading());
            let mut wrong = card(99);
            wrong.slug = "drugaya".into();
            page.loaded(current, Ok(wrong));
            assert!(page.section().error().is_some());
            assert!(page.next_owners_request().is_none());
            let (retry, _) = page.start_load().unwrap();
            page.loaded(retry, Ok(card(7)));
            assert_eq!(page.section().get().unwrap().id, 7);
        }
    }

    #[test]
    fn owners_switch_restarts_for_loaded_card() {
        let mut page = CardPage::new("7--karta");
        let (load, _) = page.start_load().unwrap();
        page.loaded(load, Ok(card(7)));
        let (first, request) = page.next_owners_request().unwrap();
        assert_eq!(
            (request.card_id, request.available_for_exchange, request.page),
            (7, false, 1)
        );
        page.apply_owners(
            first,
            Ok(Page {
                has_next: true,
                ..Page::empty()
            }),
        )
        .unwrap();
        let (old, second) = page.next_owners_request().unwrap();
        assert_eq!(second.page, 2);
        page.set_available_for_exchange(true);
        let (current, request) = page.next_owners_request().unwrap();
        assert_eq!(
            (request.card_id, request.available_for_exchange, request.page),
            (7, true, 1)
        );
        page.set_available_for_exchange(true);
        page.apply_owners(old, Err(Error::NotFound)).unwrap();
        assert!(page.owners().is_loading());
        page.apply_owners(
            current,
            Ok(Page {
                items: vec![CardOwner {
                    id: 2,
                    ..Default::default()
                }],
                ..Page::empty()
            }),
        )
        .unwrap();
        assert_eq!(page.owners().items()[0].id, 2);
    }

    fn inventory_page(hidden: u64) -> InventoryPage {
        InventoryPage {
            page: Page {
                items: [6, 7, 8]
                    .map(|id| {
                        serde_json::from_value(json!({
                            "id": id, "item": {"id": 123}, "locked": true, "can_manage_user_lock": true
                        }))
                        .unwrap()
                    })
                    .to_vec(),
                has_next: true,
                ..Page::empty()
            },
            hidden_site_cards_count: hidden,
        }
    }

    fn folders() -> CardFolders {
        CardFolders {
            folders: [1, 2]
                .map(|id| CardFolder {
                    id,
                    ..Default::default()
                })
                .to_vec(),
            ..Default::default()
        }
    }

    fn inventory(viewer: Option<u64>) -> Inventory {
        let mut inv = Inventory::new(5, viewer, InventoryQuery::default());
        let (first, request) = inv.next_request().unwrap();
        assert_eq!((request.0, request.1.page), (5, 1));
        inv.apply(first, Ok(inventory_page(3))).unwrap();
        let (t, req) = inv.start_folders().unwrap();
        assert_eq!(req.0, 5);
        inv.folders_loaded(t, Ok(folders()));
        inv
    }

    #[test]
    fn inventory_filter_and_last_page_count_follow_ticket() {
        let mut inv = inventory(Some(5));
        let (second, req) = inv.next_request().unwrap();
        assert_eq!(req.1.page, 2);
        inv.apply(second, Ok(inventory_page(7))).unwrap();
        assert_eq!(inv.hidden_site_cards_count(), 7);
        assert_eq!(inv.list().items().len(), 3);
        let (stale, _) = inv.next_request().unwrap();
        inv.set_selected(6, true);
        let query = InventoryQuery {
            folder_id: Some(1),
            page: 17,
            ..Default::default()
        };
        inv.set_filter(query.clone());
        assert!(inv.selection().is_empty());
        let (t, req) = inv.next_request().unwrap();
        assert_eq!((req.1.folder_id, req.1.page), (Some(1), 1));
        inv.set_filter(query);
        inv.apply(stale, Ok(inventory_page(9))).unwrap();
        inv.apply(Ticket::new(), Err(Error::NotFound)).unwrap();
        assert!(inv.list().is_loading());
        assert_eq!(inv.hidden_site_cards_count(), 0);
        inv.apply(t, Ok(inventory_page(4))).unwrap();
        assert_eq!(inv.hidden_site_cards_count(), 4);
        assert!(inv.folders().get().is_some());
    }

    #[test]
    fn statistics_rejects_other_profile_and_can_retry() {
        let mut inv = inventory(None);
        let (t, req) = inv.start_statistics().unwrap();
        assert_eq!(req.0, 5);
        inv.statistics_loaded(Ticket::new(), Err(Error::NotFound));
        assert!(inv.statistics().is_loading());
        inv.statistics_loaded(
            t,
            Ok(CardStatistics {
                user_id: 1,
                ..Default::default()
            }),
        );
        assert!(inv.statistics().error().is_some());
        let (t, _) = inv.start_statistics().unwrap();
        inv.statistics_loaded(
            t,
            Ok(CardStatistics {
                user_id: 5,
                total: 25,
                ..Default::default()
            }),
        );
        assert_eq!(inv.statistics().get().unwrap().total, 25);
    }

    #[test]
    fn guest_and_foreign_inventory_have_no_actions() {
        for viewer in [None, Some(11)] {
            let mut inv = inventory(viewer);
            assert!(!inv.is_own());
            assert!(inv.set_locked(6, true).is_none());
            assert!(inv.create_folder("имя", true).is_none());
            assert!(inv.update_folder(1, "имя", None, false).is_none());
            assert!(inv.delete_folder(1).is_none());
            assert!(inv.reorder_folders(&[2, 1]).is_none());
            inv.set_selected(6, true);
            assert!(inv.selection().is_empty());
            assert!(inv.move_selected(Some(1)).is_none());
        }
    }

    #[test]
    fn lock_ticket_updates_only_its_instance_in_place() {
        let mut inv = inventory(Some(5));
        let (page, _) = inv.next_request().unwrap();
        assert!(inv.set_locked(123, true).is_none());
        inv.list.find_mut(|row| row.id == 8).unwrap().can_manage_user_lock = false;
        assert!(inv.set_locked(8, true).is_none());
        let (a, req) = inv.set_locked(6, true).unwrap();
        assert_eq!((req.instance_id, req.locked), (6, true));
        let (b, _) = inv.set_locked(7, true).unwrap();
        assert!(inv.set_locked(6, true).is_none());
        assert!(inv.lock_pending(6));
        assert!(!inv.list().items()[0].user_locked);
        inv.finish_lock(a, Ok(())).unwrap();
        assert!(!inv.lock_pending(6));
        assert!(inv.lock_pending(7));
        assert!(inv.list().items()[0].user_locked);
        assert!(!inv.list().items()[1].user_locked);
        inv.finish_lock(b, Ok(())).unwrap();
        assert!(!inv.is_busy());
        assert!(inv.list().items()[1].user_locked);
        // Запоздавший дубль первой строки несёт старый флаг.
        inv.apply(page, Ok(inventory_page(1))).unwrap();
        assert!(inv.list().items()[0].user_locked);
        let (t, req) = inv.set_locked(6, false).unwrap();
        assert!(!req.locked);
        assert!(inv.list().items()[0].user_locked);
        inv.finish_lock(t, Ok(())).unwrap();
        assert!(!inv.list().items()[0].user_locked);
        assert!(inv.list().items()[0].locked);
        assert_eq!(inv.list().items().iter().map(|r| r.id).collect::<Vec<_>>(), [6, 7, 8]);
    }

    #[test]
    fn confirmed_lock_change_restarts_lock_filtered_list() {
        for locked in [false, true] {
            let query = InventoryQuery {
                user_locked: Some(locked),
                ..Default::default()
            };
            let mut inv = Inventory::new(5, Some(5), query);
            let (first, _) = inv.next_request().unwrap();
            let mut page = inventory_page(3);
            for row in &mut page.page.items {
                row.user_locked = locked;
            }
            inv.apply(first, Ok(page)).unwrap();
            let (stale, _) = inv.next_request().unwrap();
            let (ticket, _) = inv.set_locked(6, !locked).unwrap();
            inv.finish_lock(ticket, Ok(())).unwrap();
            inv.apply(stale, Ok(inventory_page(9))).unwrap();
            assert!(inv.list().items().is_empty());
            assert_eq!(inv.hidden_site_cards_count(), 0);
            let (_, req) = inv.next_request().unwrap();
            assert_eq!((req.1.page, req.1.user_locked), (1, Some(locked)));
        }
    }

    #[test]
    fn unlock_not_found_drops_selection_before_next_move() {
        let mut inv = inventory(Some(5));
        let (t, _) = inv.set_locked(6, true).unwrap();
        inv.finish_lock(t, Ok(())).unwrap();
        inv.set_selected(6, true);
        let (stale, _) = inv.next_request().unwrap();
        let (t, _) = inv.set_locked(6, false).unwrap();
        assert!(matches!(inv.finish_lock(t, Err(Error::NotFound)), Err(Error::NotFound)));
        assert!(inv.selection().is_empty());
        assert_eq!(inv.hidden_site_cards_count(), 0);
        let (fresh, req) = inv.next_request().unwrap();
        assert_eq!(req.1.page, 1);
        inv.apply(stale, Ok(inventory_page(9))).unwrap();
        assert!(inv.list().items().is_empty());
        let mut page = inventory_page(1);
        page.page.items.retain(|row| row.id == 7);
        inv.apply(fresh, Ok(page)).unwrap();
        inv.set_selected(7, true);
        let (_, req) = inv.move_selected(Some(1)).unwrap();
        assert!(matches!(req.0, FolderAction::Move {ids, ..} if ids == [7]));
    }

    #[test]
    fn reload_waits_for_all_locks_and_clone_drops_them() {
        let mut inv = inventory(Some(5));
        let (a, _) = inv.set_locked(6, true).unwrap();
        let (b, _) = inv.set_locked(7, true).unwrap();
        let mut copy = inv.clone();
        copy.finish_lock(a, Ok(())).unwrap();
        assert!(!copy.is_busy());
        assert!(!copy.list().items()[0].user_locked);
        assert!(copy.set_locked(6, true).is_some());
        inv.reload();
        inv.finish_lock(a, Ok(())).unwrap();
        assert!(inv.next_request().is_none());
        assert!(inv.start_folders().is_none());
        assert!(inv.start_statistics().is_none());
        inv.finish_lock(b, Ok(())).unwrap();
        assert!(inv.next_request().is_some());
        assert!(inv.start_folders().is_some());
        assert!(inv.start_statistics().is_some());
    }

    #[test]
    fn folder_validation_and_confirmed_rereads() {
        let mut inv = inventory(Some(5));
        assert!(inv.create_folder("  ", true).is_none());
        assert!(inv.update_folder(1, "  ", None, false).is_none());
        for invalid in [&[][..], &[1], &[1, 1], &[1, 3], &[1, 2, 3]] {
            assert!(inv.reorder_folders(invalid).is_none());
        }
        let (t, req) = inv.create_folder("  имя ", true).unwrap();
        assert!(matches!(req.0, FolderAction::Create {name, public: true} if name == "имя"));
        assert!(inv.delete_folder(1).is_none());
        inv.finish_folder(Ticket::new(), Err(Error::Forbidden)).unwrap();
        assert!(inv.folders().get().is_some());
        assert!(inv.is_busy());
        let mut copy = inv.clone();
        copy.finish_folder(t, Ok(())).unwrap();
        assert!(copy.folders().get().is_some());
        assert!(!copy.is_busy());
        inv.finish_folder(t, Ok(())).unwrap();
        assert!(inv.folders().get().is_none());
        let (read, _) = inv.start_folders().unwrap();
        inv.folders_loaded(read, Ok(folders()));
        let (t, req) = inv.update_folder(2, " имя ", Some("blue".into()), false).unwrap();
        assert!(
            matches!(req.0, FolderAction::Update {id: 2, name, color: Some(color), public: false} if name == "имя" && color == "blue")
        );
        inv.finish_folder(t, Ok(())).unwrap();
        let (read, _) = inv.start_folders().unwrap();
        inv.folders_loaded(read, Ok(folders()));
        let (t, req) = inv.reorder_folders(&[2, 1]).unwrap();
        assert!(matches!(req.0, FolderAction::Reorder(ids) if ids == [2, 1]));
        inv.finish_folder(t, Ok(())).unwrap();
        let (read, _) = inv.start_folders().unwrap();
        inv.folders_loaded(read, Ok(folders()));
        let (t, req) = inv.delete_folder(2).unwrap();
        assert!(matches!(req.0, FolderAction::Delete(2)));
        inv.finish_folder(t, deleted(Err(Error::NotFound))).unwrap();
        assert!(inv.folders().get().is_none());
        assert!(inv.list().items().is_empty());
    }

    #[test]
    fn folder_delete_maps_only_not_found() {
        assert!(deleted(Ok(())).is_ok());
        assert!(deleted(Err(Error::NotFound)).is_ok());
        assert!(matches!(deleted(Err(Error::Forbidden)), Err(Error::Forbidden)));
    }

    #[test]
    fn folder_error_releases_writer_and_refreshes_folders() {
        let mut inv = inventory(Some(5));
        inv.set_selected(6, true);
        let (ticket, _) = inv.create_folder("имя", false).unwrap();
        assert!(inv.folder_pending());
        assert!(inv.move_selected(Some(1)).is_none());
        assert!(inv.set_locked(6, true).is_none());
        assert!(inv.next_request().is_none());
        assert!(inv.folders().get().is_some());
        assert!(matches!(
            inv.finish_folder(ticket, Err(Error::Forbidden)),
            Err(Error::Forbidden)
        ));
        assert!(!inv.folder_pending());
        assert!(inv.folders().get().is_none());
        assert!(inv.start_folders().is_some());
        assert_eq!(inv.selection(), &BTreeSet::from([6]));
    }

    #[test]
    fn bulk_move_snapshots_selection_and_invalidates_earlier_reads() {
        let mut inv = inventory(Some(5));
        for target in [None, Some(1)] {
            assert!(inv.move_selected(target).is_none());
        }
        let (old_page, _) = inv.next_request().unwrap();
        inv.set_selected(123, true);
        assert!(inv.selection().is_empty());
        inv.set_selected(6, true);
        inv.set_selected(7, true);
        let (t, req) = inv.move_selected(Some(1)).unwrap();
        assert!(matches!(req.0, FolderAction::Move {ids, folder: Some(1)} if ids == [6, 7]));
        inv.set_selected(7, false);
        inv.set_selected(8, true);
        assert!(inv.move_selected(None).is_none());
        inv.finish_folder(Ticket::new(), Err(Error::Forbidden)).unwrap();
        assert!(inv.is_busy());
        let mut copy = inv.clone();
        copy.finish_folder(t, Ok(())).unwrap();
        assert!(!copy.is_busy());
        assert_eq!(copy.selection(), &BTreeSet::from([6, 8]));
        inv.finish_folder(t, Ok(())).unwrap();
        assert_eq!(inv.selection(), &BTreeSet::from([8]));
        assert!(inv.list().items().is_empty());
        assert!(inv.folders().get().is_none());
        assert_eq!(inv.hidden_site_cards_count(), 0);
        inv.apply(old_page, Ok(inventory_page(9))).unwrap();
        assert!(inv.list().items().is_empty());
        let (fresh, req) = inv.next_request().unwrap();
        assert_eq!(req.1.page, 1);
        inv.apply(fresh, Ok(inventory_page(1))).unwrap();
        assert_eq!(inv.list().items().len(), 3);
        let (folder_read, _) = inv.start_folders().unwrap();
        let (t, req) = inv.move_selected(None).unwrap();
        assert!(matches!(req.0, FolderAction::Move {ids, folder: None} if ids == [8]));
        assert!(inv.finish_folder(t, Err(Error::Forbidden)).is_err());
        inv.folders_loaded(folder_read, Ok(folders()));
        assert!(inv.folders().get().is_none());
        assert_eq!(inv.selection(), &BTreeSet::from([8]));
        assert!(inv.move_selected(None).is_none());
        let (fresh, _) = inv.next_request().unwrap();
        let mut page = inventory_page(0);
        page.page.items.retain(|row| row.id != 8);
        inv.apply(fresh, Ok(page)).unwrap();
        inv.set_selected(7, true);
        let (_, req) = inv.move_selected(None).unwrap();
        assert!(matches!(req.0, FolderAction::Move {ids, ..} if ids == [7]));
    }

    fn album(id: u64, can_claim: bool) -> AlbumDetails {
        serde_json::from_value(json!({"album":{"album_id":id}, "can_claim":can_claim})).unwrap()
    }

    #[test]
    fn album_catalog_restarts_and_deduplicates_by_album_id() {
        let mut catalog = AlbumCatalog::default();
        let (t, _) = catalog.next_request().unwrap();
        catalog
            .apply(
                t,
                Ok(Page {
                    items: vec![album(6, false).entry],
                    has_next: true,
                    ..Page::empty()
                }),
            )
            .unwrap();
        let (old, second) = catalog.next_request().unwrap();
        assert_eq!(second.0.page, 2);
        let query = AlbumQuery {
            liked_by_me: true,
            page: 11,
            ..Default::default()
        };
        catalog.set_filter(query.clone());
        let (t, req) = catalog.next_request().unwrap();
        assert_eq!((req.0.page, req.0.liked_by_me), (1, true));
        catalog.set_filter(query);
        catalog.apply(old, Err(Error::NotFound)).unwrap();
        assert!(catalog.list().is_loading());
        catalog
            .apply(
                t,
                Ok(Page {
                    items: vec![album(2, false).entry, album(2, false).entry],
                    ..Page::empty()
                }),
            )
            .unwrap();
        assert_eq!(catalog.list().items().len(), 1);
        assert_eq!(catalog.list().items()[0].album.album_id, 2);
    }

    #[test]
    fn user_album_filters_scope_list_and_overview() {
        let mut profile = Albums::new(Some(7), None, UserAlbumsQuery::default());
        let (t, req) = profile.next_request().unwrap();
        assert_eq!((req.0, req.1.page), (7, 1));
        profile
            .apply(
                t,
                Ok(Page {
                    has_next: true,
                    ..Page::empty()
                }),
            )
            .unwrap();
        let (old, req) = profile.next_request().unwrap();
        assert_eq!(req.1.page, 2);
        let (old_overview, _) = profile.start_overview().unwrap();
        let query = UserAlbumsQuery {
            site_id: Some(3),
            status: Some("completed".into()),
            page: 8,
            ..Default::default()
        };
        profile.set_filter(query.clone());
        let (current, req) = profile.next_request().unwrap();
        assert_eq!((req.1.page, req.1.status.as_deref()), (1, Some("completed")));
        let (overview, req) = profile.start_overview().unwrap();
        assert_eq!((req.0, req.1), (7, Some(3)));
        profile.set_filter(query.clone());
        profile.apply(old, Err(Error::Forbidden)).unwrap();
        profile.overview_loaded(old_overview, Err(Error::NotFound));
        assert!(profile.list().is_loading());
        assert!(profile.overview().is_loading());
        let row = UserAlbum {
            album_id: 9,
            ..Default::default()
        };
        profile
            .apply(
                current,
                Ok(Page {
                    items: vec![row.clone(), row],
                    ..Page::empty()
                }),
            )
            .unwrap();
        assert_eq!(profile.list().items().len(), 1);
        profile.overview_loaded(overview, Ok(AlbumsOverview::default()));
        profile.set_filter(UserAlbumsQuery { status: None, ..query });
        assert!(profile.overview().get().is_some());
        assert!(profile.list().items().is_empty());
    }

    #[test]
    fn slot_filter_reloads_album_and_rejects_odd_id() {
        let mut profile = Albums::new(None, None, UserAlbumsQuery::default());
        assert!(profile.next_request().is_none());
        assert!(profile.start_overview().is_none());
        assert!(profile.start_album().is_none());
        profile.open_album(3);
        let (old, _) = profile.start_album().unwrap();
        let query = SlotsQuery {
            status: Some(SlotStatus::OwnedNow),
            page: 2,
            ..Default::default()
        };
        profile.set_slots(query.clone());
        let (t, req) = profile.start_album().unwrap();
        assert_eq!((req.0, req.1.page, req.1.status), (3, 2, Some(SlotStatus::OwnedNow)));
        profile.set_slots(query);
        profile.album_loaded(old, Ok(album(3, true)));
        profile.album_loaded(Ticket::new(), Ok(album(3, true)));
        assert!(profile.album().is_loading());
        profile.album_loaded(t, Ok(album(8, true)));
        assert!(profile.album().error().is_some());
        assert!(profile.claim_reward().is_none());
        let (retry, _) = profile.start_album().unwrap();
        profile.open_album(4);
        let (t, req) = profile.start_album().unwrap();
        assert_eq!((req.0, req.1.status), (4, None));
        profile.album_loaded(retry, Ok(album(3, true)));
        profile.album_loaded(t, Ok(album(4, false)));
        assert_eq!(profile.album().get().unwrap().entry.album.album_id, 4);
    }

    fn profile(viewer: Option<u64>, can_claim: bool) -> Albums {
        let mut profile = Albums::new(Some(7), viewer, UserAlbumsQuery::default());
        profile.open_album(3);
        let (t, _) = profile.start_album().unwrap();
        profile.album_loaded(t, Ok(album(3, can_claim)));
        let (t, _) = profile.start_overview().unwrap();
        profile.overview_loaded(t, Ok(AlbumsOverview::default()));
        profile
    }

    #[test]
    fn claim_requires_owner_and_server_permission() {
        for (viewer, allowed) in [(None, true), (Some(8), true), (Some(7), false)] {
            assert!(profile(viewer, allowed).claim_reward().is_none());
        }
    }

    #[test]
    fn claim_once_then_reread_after_success_or_error() {
        for lost in [false, true] {
            let mut profile = profile(Some(7), true);
            let (t, req) = profile.claim_reward().unwrap();
            assert_eq!((req.user_id, req.album_id), (7, 3));
            profile.finish_claim(Ticket::new(), Err(Error::Forbidden)).unwrap();
            assert!(profile.is_claiming());
            assert!(profile.claim_reward().is_none());
            assert!(profile.album().get().unwrap().entry.can_claim);
            assert!(profile.start_album().is_none());
            assert!(profile.next_request().is_none());
            assert!(profile.overview().get().is_some());
            let outcome = if lost { Err(Error::Forbidden) } else { Ok(()) };
            assert_eq!(profile.finish_claim(t, outcome).is_err(), lost);
            assert!(!profile.is_claiming());
            assert!(profile.album().get().is_none());
            assert!(profile.overview().get().is_none());
            assert!(profile.claim_reward().is_none());
            let (details, _) = profile.start_album().unwrap();
            profile.album_loaded(details, Ok(album(3, true)));
            assert!(profile.claim_reward().is_none());
            let (overview, _) = profile.start_overview().unwrap();
            profile.overview_loaded(overview, Err(Error::Forbidden));
            assert!(profile.claim_reward().is_none());
            let (overview, _) = profile.start_overview().unwrap();
            profile.overview_loaded(overview, Ok(AlbumsOverview::default()));
            assert!(!profile.is_claiming());
            assert!(profile.claim_reward().is_some());
        }
    }

    #[test]
    fn pending_claim_clone_rereads_and_ignores_original() {
        let mut original = profile(Some(7), true);
        let (t, _) = original.claim_reward().unwrap();
        let mut copy = original.clone();
        original.reload();
        assert!(original.start_overview().is_none());
        assert!(original.start_album().is_none());
        assert!(!copy.is_claiming());
        assert!(copy.claim_reward().is_none());
        let (album_ticket, _) = copy.start_album().unwrap();
        let (overview, _) = copy.start_overview().unwrap();
        copy.finish_claim(t, Err(Error::NotFound)).unwrap();
        copy.album_loaded(album_ticket, Ok(album(3, true)));
        copy.overview_loaded(overview, Ok(AlbumsOverview::default()));
        assert!(copy.claim_reward().is_some());
        assert!(original.is_claiming());
    }

    fn balance(id: u64) -> TitleShards {
        TitleShards {
            title: ShardTitle {
                id,
                kind: "anime".into(),
                ..Default::default()
            },
            exchange_options: [Rank::E, Rank::D, Rank::S]
                .map(|rank| ExchangeOption {
                    rank: rank.code().into(),
                    can_exchange: rank != Rank::D,
                    ..Default::default()
                })
                .to_vec(),
            ..Default::default()
        }
    }

    fn shards() -> Shards {
        let mut shards = Shards::new(TitleKind::Anime, 22);
        let (t, req) = shards.start_load().unwrap();
        assert_eq!((req.0, req.1), (TitleKind::Anime, 22));
        shards.loaded(t, Ok(balance(22)));
        shards
    }

    #[test]
    fn manga_exchange_requires_explicit_manga_title_type() {
        let mut shards = Shards::new(TitleKind::Manga, 22);
        for title in [json!({"id": 22}), json!({"id": 22, "type": "unknown"})] {
            let (ticket, _) = shards.start_load().unwrap();
            let mut reply = balance(22);
            reply.title = serde_json::from_value(title).unwrap();
            shards.loaded(ticket, Ok(reply));
            assert!(shards.section().error().is_some());
            assert!(shards.exchange(Rank::E).is_none());
        }
        let (ticket, _) = shards.start_load().unwrap();
        let mut reply = balance(22);
        reply.title = serde_json::from_value(json!({"id": 22, "type": "manga", "model": "book"})).unwrap();
        shards.loaded(ticket, Ok(reply));
        assert!(shards.exchange(Rank::E).is_some());
    }

    #[test]
    fn shards_require_matching_title_and_refuse_rank_s() {
        let mut shards = Shards::new(TitleKind::Anime, 22);
        assert!(shards.exchange(Rank::E).is_none());
        let (old, _) = shards.start_load().unwrap();
        shards.reload();
        let (t, _) = shards.start_load().unwrap();
        shards.loaded(old, Ok(balance(22)));
        shards.loaded(Ticket::new(), Ok(balance(22)));
        assert!(shards.section().is_loading());
        shards.loaded(t, Ok(balance(10)));
        assert!(shards.section().error().is_some());
        let (t, _) = shards.start_load().unwrap();
        let mut wrong = balance(22);
        wrong.title.kind = "manga".into();
        shards.loaded(t, Ok(wrong));
        assert!(shards.section().error().is_some());
        let (t, _) = shards.start_load().unwrap();
        shards.loaded(t, Ok(balance(22)));
        assert!(shards.exchange(Rank::S).is_none());
        assert!(shards.exchange(Rank::D).is_none());
        assert!(shards.exchange(Rank::A).is_none());
        assert!(!shards.is_exchanging());
        assert!(shards.exchange(Rank::E).is_some());
    }

    #[test]
    fn exchange_once_then_reread_after_success_or_error() {
        for lost in [false, true] {
            let mut shards = shards();
            let (t, req) = shards.exchange(Rank::E).unwrap();
            assert_eq!((req.kind, req.title_id, req.rank), (TitleKind::Anime, 22, Rank::E));
            shards.finish_exchange(Ticket::new(), Err(Error::Forbidden)).unwrap();
            assert!(shards.exchange(Rank::E).is_none());
            assert!(shards.is_exchanging());
            assert!(shards.section().get().is_some());
            let outcome = if lost {
                Err(Error::Forbidden)
            } else {
                Ok(ShardExchange {
                    card: None,
                    raw: json!({"received":1}),
                })
            };
            assert_eq!(shards.finish_exchange(t, outcome).is_err(), lost);
            assert!(!shards.is_exchanging());
            assert!(shards.exchange(Rank::E).is_none());
            let (read, _) = shards.start_load().unwrap();
            shards.loaded(read, Err(Error::Forbidden));
            assert!(shards.exchange(Rank::E).is_none());
            let (read, _) = shards.start_load().unwrap();
            shards.loaded(read, Ok(balance(22)));
            assert!(!shards.is_exchanging());
            if lost {
                assert!(shards.last_exchange().is_none());
            } else {
                let result = shards.last_exchange().unwrap();
                assert!(result.card.is_none());
                assert_eq!(result.raw, json!({"received":1}));
            }
            assert!(shards.exchange(Rank::E).is_some());
        }
    }

    #[test]
    fn pending_exchange_clone_reads_independently() {
        let mut original = shards();
        let (t, _) = original.exchange(Rank::E).unwrap();
        let mut copy = original.clone();
        original.reload();
        assert!(original.start_load().is_none());
        assert!(!copy.is_exchanging());
        assert!(copy.exchange(Rank::E).is_none());
        let (read, _) = copy.start_load().unwrap();
        copy.finish_exchange(t, Err(Error::NotFound)).unwrap();
        assert!(copy.section().is_loading());
        copy.loaded(read, Ok(balance(22)));
        assert!(copy.exchange(Rank::E).is_some());
        assert!(original.is_exchanging());
    }
}
