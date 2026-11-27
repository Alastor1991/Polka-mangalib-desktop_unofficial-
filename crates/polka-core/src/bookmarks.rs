//! Управление закладками аккаунта. После подтверждённой правки папок или массовой
//! операции оболочка перечитывает `Client::bookmark_folders` в `Core::folders`:
//! один ответ о записи не содержит новых счётчиков всех затронутых папок.

use std::collections::{BTreeSet, HashSet};

use libsocial::bookmarks_ext::{
    BookmarkListQuery, BookmarkMetaUpdate, BookmarkSort, BookmarkType, FolderUpdate, NOTE_ENTRIES_MAX, NoteEntry,
    NoteGroup, NoteNumber, NoteSave, Rewatch,
};
use libsocial::listing::SortOrder;
use libsocial::{Bookmark, BookmarkFolder, Client, Error, Page, Site};

use crate::paging::{Listing, Pending, Ticket};

// Повтор DELETE после потери ответа может уже не найти удалённую запись.
fn deleted(result: libsocial::Result<()>) -> libsocial::Result<()> {
    match result {
        Err(Error::NotFound) => Ok(()),
        other => other,
    }
}

/// Запись в папки одного сайта. Полный список после неё читает оболочка.
#[derive(Debug)]
pub struct FolderStep {
    site: Site,
    action: FolderAction,
}

#[derive(Debug)]
enum FolderAction {
    Create(String),
    Update(u64, FolderUpdate),
    Delete(u64, Option<u64>),
    Reorder(Vec<u64>),
    Notifications(Vec<(u64, bool)>),
}

impl FolderStep {
    /// Серверный ответ относится к одной папке, для общего списка его недостаточно.
    pub async fn run(self, client: &Client) -> libsocial::Result<()> {
        match self.action {
            FolderAction::Create(name) => client.create_bookmark_folder(self.site, &name).await.map(drop),
            FolderAction::Update(id, update) => client.update_bookmark_folder(self.site, id, &update).await.map(drop),
            FolderAction::Delete(id, to) => deleted(client.delete_bookmark_folder(self.site, id, to).await),
            FolderAction::Reorder(order) => client.reorder_bookmark_folders(self.site, &order).await,
            FolderAction::Notifications(values) => client.set_bookmark_folder_notifications(self.site, &values).await,
        }
    }
}

/// Черновики управления папками. Список для проверки порядка берётся из ядра при отправке.
#[derive(Debug, Clone)]
pub struct Folders {
    site: Site,
    /// Поля переименования и оформления, которые пользователь собирается сохранить.
    pub draft: FolderUpdate,
    /// Желаемая последовательность id папок выбранного сайта.
    pub order: Vec<u64>,
    pending: Pending<()>,
}

impl Folders {
    /// Начальный порядок соответствует папкам сайта в общем списке.
    pub fn new(site: Site, folders: &[BookmarkFolder]) -> Self {
        Self {
            site,
            order: folders.iter().filter(|f| f.is_for(site)).map(|f| f.id).collect(),
            draft: FolderUpdate::default(),
            pending: Pending(None),
        }
    }

    fn begin(&mut self, action: FolderAction) -> Option<(Ticket, FolderStep)> {
        Some((
            self.pending.start(())?,
            FolderStep {
                site: self.site,
                action,
            },
        ))
    }

    /// Пока папки меняются, остальные кнопки формы недоступны.
    pub fn is_busy(&self) -> bool {
        self.pending.is_busy()
    }

    /// Название из одних пробелов сервер не примет.
    pub fn create(&mut self, name: &str) -> Option<(Ticket, FolderStep)> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        self.begin(FolderAction::Create(name.to_owned()))
    }

    /// Системные папки нельзя переименовать. В запрос уходит снимок черновика.
    pub fn update(&mut self, folder: &BookmarkFolder) -> Option<(Ticket, FolderStep)> {
        if !folder.is_custom()
            || !folder.is_for(self.site)
            || self.draft.name.as_ref().is_some_and(|s| s.trim().is_empty())
        {
            return None;
        }
        self.begin(FolderAction::Update(folder.id, self.draft.clone()))
    }

    /// Закладки можно перенести только в другую папку того же сайта.
    pub fn delete(
        &mut self,
        folder: &BookmarkFolder,
        move_to: Option<&BookmarkFolder>,
    ) -> Option<(Ticket, FolderStep)> {
        if !folder.is_custom()
            || !folder.is_for(self.site)
            || move_to.is_some_and(|to| to.id == folder.id || !to.is_for(self.site))
        {
            return None;
        }
        self.begin(FolderAction::Delete(folder.id, move_to.map(|f| f.id)))
    }

    /// Устаревший черновик не должен потерять папку, добавленную после открытия формы.
    pub fn reorder(&mut self, folders: &[BookmarkFolder]) -> Option<(Ticket, FolderStep)> {
        let ids: HashSet<_> = folders.iter().filter(|f| f.is_for(self.site)).map(|f| f.id).collect();
        if ids.is_empty() || self.order.len() != ids.len() || ids != self.order.iter().copied().collect() {
            return None;
        }
        self.begin(FolderAction::Reorder(self.order.clone()))
    }

    /// Уведомления нескольких папок меняются одним запросом сайта.
    pub fn notifications(&mut self, values: Vec<(u64, bool)>) -> Option<(Ticket, FolderStep)> {
        if values.is_empty() {
            return None;
        }
        self.begin(FolderAction::Notifications(values))
    }

    /// При `Ok(true)` оболочка заменяет общий список свежим ответом `bookmark_folders`.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<(), E>) -> Result<bool, E> {
        if self.pending.finish(ticket).is_none() {
            return Ok(false);
        }
        result.map(|()| true)
    }
}

/// Страница запоминает поиск и сортировку, действовавшие в момент запроса.
#[derive(Debug)]
pub struct FolderRequest {
    site: Site,
    query: BookmarkListQuery,
}

impl FolderRequest {
    /// Список запрашивается отдельно для каждого сайта даже у общей папки манги.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<Bookmark>> {
        client.bookmark_list(self.site, &self.query).await
    }
}

/// Действие над выбранными тайтлами одной страницы папки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkAction {
    /// Добавить тайтлы в указанную папку.
    Add(u64),
    /// Перенести закладки в указанную папку.
    Move(u64),
    /// Убрать выбранные тайтлы из закладок.
    Remove,
}

/// Снимок выбора: дальнейшие нажатия не меняют отправленные id.
#[derive(Debug, Clone)]
pub struct BulkStep {
    site: Site,
    ids: Vec<u64>,
    action: BulkAction,
}

impl BulkStep {
    /// Все выбранные тайтлы уходят одним запросом.
    pub async fn run(self, client: &Client) -> libsocial::Result<()> {
        match self.action {
            BulkAction::Add(to) => client.bookmarks_bulk_add(self.site, &self.ids, to).await,
            BulkAction::Move(to) => client.bookmarks_bulk_move(self.site, &self.ids, to).await,
            BulkAction::Remove => deleted(client.bookmarks_bulk_remove(self.site, &self.ids).await),
        }
    }
}

fn media_id(b: &Bookmark) -> Option<u64> {
    b.media_id.or_else(|| b.media.as_ref().map(|m| m.id))
}

/// Страница одной папки. Ключ выбора и массового запроса – id тайтла.
#[derive(Debug, Clone)]
pub struct FolderPage {
    site: Site,
    query: BookmarkListQuery,
    list: Listing<Bookmark>,
    /// Выбор можно менять, пока прежний набор обрабатывается сервером.
    pub selection: BTreeSet<u64>,
    pending: Pending<BulkStep>,
    // Listing помнит все виденные id. Оставляем строку скрытой, чтобы свежий
    // ответ мог обновить её на месте, даже если вернулся прежний id закладки.
    hidden: HashSet<u64>,
    removed_since_request: HashSet<u64>,
}

impl FolderPage {
    /// Для другой папки оболочка открывает отдельный экран со своей меткой.
    pub fn new(site: Site, user_id: u64, folder: u64) -> Self {
        Self {
            site,
            query: BookmarkListQuery {
                user_id,
                folder: Some(folder),
                ..Default::default()
            },
            list: Listing::new(),
            pending: Pending(None),
            selection: BTreeSet::new(),
            hidden: HashSet::new(),
            removed_since_request: HashSet::new(),
        }
    }

    /// Смена условий начинает листание с первой страницы.
    pub fn set_filter(&mut self, sort: Option<BookmarkSort>, order: Option<SortOrder>, text: &str) {
        let text = text.trim();
        if (sort, order, text) != (self.query.sort, self.query.order, self.query.text.as_str()) {
            self.query.sort = sort;
            self.query.order = order;
            self.query.text = text.to_owned();
            self.reload();
        }
    }

    /// Массовая операция переживает обновление страницы, её ответ ещё касается этой папки.
    pub fn reload(&mut self) {
        self.list.reset();
        self.selection.clear();
        self.hidden.clear();
        self.removed_since_request.clear();
    }

    /// Записи для показа с учётом уже подтверждённых переносов и удалений.
    pub fn items(&self) -> impl Iterator<Item = &Bookmark> {
        self.list.items().iter().filter(|b| !self.hidden.contains(&b.id))
    }

    /// Нужна ли оболочке кнопка следующей страницы.
    pub fn has_next(&self) -> bool {
        self.list.has_next()
    }

    /// Повторный запрос страницы ждёт ответа на первый.
    pub fn is_loading(&self) -> bool {
        self.list.is_loading()
    }

    /// Пока сервер обрабатывает выбор, следующее массовое действие недоступно.
    pub fn is_busy(&self) -> bool {
        self.pending.is_busy()
    }

    /// Новая страница уже учитывает прежние подтверждения сервера.
    pub fn next_request(&mut self) -> Option<(Ticket, FolderRequest)> {
        let (ticket, page) = self.list.start()?;
        self.removed_since_request.clear();
        Some((
            ticket,
            FolderRequest {
                site: self.site,
                query: BookmarkListQuery {
                    page,
                    ..self.query.clone()
                },
            },
        ))
    }

    /// Строку без id тайтла нельзя показать или выбрать, поэтому она не занимает id в списке.
    /// Запоздавшая страница добавляет остальные строки, не возвращая убранные тайтлы.
    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<Bookmark>, E>) -> Result<(), E> {
        if ticket != self.list.fresh_ticket() {
            return Ok(());
        }
        let page = result.map(|mut page| {
            page.items
                .retain(|b| media_id(b).is_some_and(|id| !self.removed_since_request.contains(&id)));
            for row in &page.items {
                if self.hidden.remove(&row.id)
                    && let Some(old) = self.list.find_mut(|b| b.id == row.id)
                {
                    *old = row.clone();
                }
            }
            page
        });
        self.list.apply(ticket, page, |b| b.id).map(drop)
    }

    /// Пустой выбор или перенос внутри той же папки не создаёт запроса.
    pub fn begin(&mut self, action: BulkAction) -> Option<(Ticket, BulkStep)> {
        if self.selection.is_empty() || matches!(action, BulkAction::Move(to) if Some(to) == self.query.folder) {
            return None;
        }
        let step = BulkStep {
            site: self.site,
            ids: self.selection.iter().copied().collect(),
            action,
        };
        Some((self.pending.start(step.clone())?, step))
    }

    /// При `Ok(true)` нужны свежие счётчики в `Core::folders`. После добавления
    /// в открытую папку оболочка может обновить и её страницу.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<(), E>) -> Result<bool, E> {
        let Some(step) = self.pending.finish(ticket) else {
            return Ok(false);
        };
        result?;
        let ids: HashSet<_> = step.ids.into_iter().collect();
        self.selection.retain(|id| !ids.contains(id));
        if !matches!(step.action, BulkAction::Add(_)) {
            self.hidden.extend(
                self.list
                    .items()
                    .iter()
                    .filter(|b| media_id(b).is_some_and(|id| ids.contains(&id)))
                    .map(|b| b.id),
            );
            if self.list.is_loading() {
                self.removed_since_request.extend(ids);
            }
        }
        Ok(true)
    }
}

/// Страница заметок относится к одной закладке, включая вид её тайтла.
#[derive(Debug)]
pub struct NotesRequest {
    bookmark_id: u64,
    kind: BookmarkType,
    page: u32,
}

impl NotesRequest {
    /// Вид закладки определяет, на каком сайте читать заметки.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<NoteGroup>> {
        client.bookmark_notes(self.bookmark_id, self.kind, self.page).await
    }
}

/// Заметки по главам или сериям. После записи из редактора оболочка обновляет список.
#[derive(Debug, Clone)]
pub struct Notes {
    bookmark_id: u64,
    kind: BookmarkType,
    list: Listing<NoteGroup>,
}

impl Notes {
    /// Вид берут из открытой закладки.
    pub fn new(bookmark_id: u64, kind: BookmarkType) -> Self {
        Self {
            bookmark_id,
            kind,
            list: Listing::new(),
        }
    }

    /// Только чтение, чтобы никто не сменил поколение списка в обход экрана.
    pub fn list(&self) -> &Listing<NoteGroup> {
        &self.list
    }

    /// После правки заметка могла появиться или исчезнуть с любой страницы.
    pub fn reload(&mut self) {
        self.list.reset();
    }

    /// Запрос несёт id закладки с собой: оболочка может выполнить его и после того,
    /// как экран сменился.
    pub fn next_request(&mut self) -> Option<(Ticket, NotesRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            NotesRequest {
                bookmark_id: self.bookmark_id,
                kind: self.kind,
                page,
            },
        ))
    }

    /// Строки без id нельзя отличить от повторов на границе страниц.
    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<NoteGroup>, E>) -> Result<(), E> {
        let result = result.map(|mut page| {
            page.items.retain(|g| g.id.is_some());
            page
        });
        self.list
            .apply(ticket, result, |g| g.id.expect("у строки есть id"))
            .map(drop)
    }
}

/// Адрес формы. Для чтения сайт принимает номер главы, для записи нужен ещё и её id.
#[derive(Debug, Clone)]
pub struct NoteRequest {
    bookmark_id: u64,
    kind: BookmarkType,
    number: NoteNumber,
}

impl NoteRequest {
    /// Отсутствующая заметка открывается как пустая форма.
    pub async fn run(self, client: &Client) -> libsocial::Result<Option<NoteGroup>> {
        client
            .bookmark_note(self.bookmark_id, self.kind, &self.number.first, &self.number.secondary)
            .await
    }
}

/// Сервер сохраняет заметку целиком, а удаляет по собственному id заметки.
#[derive(Debug)]
pub enum NoteStep {
    /// Все строки, включая ранее сохранённые.
    Save(NoteSave),
    /// Привязка к закладке нужна даже при известном id заметки.
    Delete {
        /// Id из прочитанной заметки.
        note_id: u64,
        /// Закладка, из которой открыта форма.
        bookmark_id: u64,
        /// Различает главу и серию.
        kind: BookmarkType,
    },
}

impl NoteStep {
    /// Запись не создаёт закладку и не меняет место чтения.
    pub async fn run(self, client: &Client) -> libsocial::Result<()> {
        match self {
            Self::Save(note) => client.save_bookmark_note(&note).await,
            Self::Delete {
                note_id,
                bookmark_id,
                kind,
            } => deleted(client.delete_bookmark_note(note_id, bookmark_id, kind).await),
        }
    }
}

#[derive(Debug)]
enum NoteWrite {
    Save(Vec<NoteEntry>),
    Delete(Vec<NoteEntry>),
}

/// Редактор одной главы или серии. Без закладки оболочка предлагает сначала добавить тайтл.
#[derive(Debug, Clone)]
pub struct NoteEditor {
    address: NoteRequest,
    item_id: u64,
    note_id: Option<u64>,
    saved: Option<Vec<NoteEntry>>,
    /// Правки во время записи остаются в форме.
    pub draft: Vec<NoteEntry>,
    loading: Pending<()>,
    writing: Pending<NoteWrite>,
}

impl NoteEditor {
    /// Нужен id существующей закладки: создание закладки может затереть место чтения.
    pub fn new(bookmark_id: u64, kind: BookmarkType, item_id: u64, number: NoteNumber) -> Self {
        Self {
            address: NoteRequest {
                bookmark_id,
                kind,
                number,
            },
            item_id,
            note_id: None,
            saved: None,
            draft: Vec::new(),
            loading: Pending(None),
            writing: Pending(None),
        }
    }

    /// Прочитана даже пустая форма: её уже можно заполнять.
    pub fn is_loaded(&self) -> bool {
        self.saved.is_some()
    }

    /// Чтение и запись не идут одновременно, чтобы старое чтение не отменило сохранение.
    pub fn is_busy(&self) -> bool {
        self.loading.is_busy() || self.writing.is_busy()
    }

    /// До первого чтения непустой черновик значит, что пользователь уже что-то набрал.
    pub fn is_dirty(&self) -> bool {
        self.saved.as_deref().unwrap_or_default() != self.draft
    }

    /// После создания заметки чтение даст её серверный id для удаления.
    pub fn start_load(&mut self) -> Option<(Ticket, NoteRequest)> {
        if self.writing.is_busy() {
            return None;
        }
        Some((self.loading.start(())?, self.address.clone()))
    }

    /// Прочитанная заметка становится сохранённой версией. Набранное в форме остаётся,
    /// даже если это первое чтение.
    pub fn loaded<E>(&mut self, ticket: Ticket, result: Result<Option<NoteGroup>, E>) -> Result<(), E> {
        if self.loading.finish(ticket).is_none() {
            return Ok(());
        }
        let group = result?;
        if let Some(group) = &group {
            let number = &self.address.number;
            if (!group.number.first.is_empty() && group.number.first != number.first)
                || (!group.number.secondary.is_empty() && group.number.secondary != number.secondary)
            {
                return Ok(());
            }
        }
        self.note_id = group.as_ref().and_then(|g| g.id);
        let entries = group.map(|g| g.notes).unwrap_or_default();
        if !self.is_dirty() {
            self.draft = entries.clone();
        }
        self.saved = Some(entries);
        Ok(())
    }

    /// Сначала читаем заметку, поскольку запись заменит её целиком.
    /// Каждой записи нужны позиция и текст. Пустую заметку удаляют отдельным действием.
    pub fn start_save(&mut self) -> Option<(Ticket, NoteStep)> {
        if !self.is_loaded()
            || self.is_busy()
            || !self.is_dirty()
            || !(1..=NOTE_ENTRIES_MAX).contains(&self.draft.len())
            || self
                .draft
                .iter()
                .any(|e| e.position.trim().is_empty() || e.text.trim().is_empty())
        {
            return None;
        }
        let ticket = self.writing.start(NoteWrite::Save(self.draft.clone()))?;
        Some((
            ticket,
            NoteStep::Save(NoteSave {
                bookmark_id: self.address.bookmark_id,
                kind: self.address.kind,
                item_id: self.item_id,
                number_first: self.address.number.first.clone(),
                number_secondary: self.address.number.secondary.clone(),
                entries: self.draft.clone(),
            }),
        ))
    }

    /// Удаление доступно по id из чтения, даже если черновик уже очищен.
    pub fn start_delete(&mut self) -> Option<(Ticket, NoteStep)> {
        if self.loading.is_busy() {
            return None;
        }
        let note_id = self.note_id?;
        let ticket = self.writing.start(NoteWrite::Delete(self.draft.clone()))?;
        Some((
            ticket,
            NoteStep::Delete {
                note_id,
                bookmark_id: self.address.bookmark_id,
                kind: self.address.kind,
            },
        ))
    }

    /// При успехе оболочка обновляет список заметок. Для новой заметки перечитывает
    /// и форму через `start_load`, поскольку ответ на запись не содержит id.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<(), E>) -> Result<bool, E> {
        let Some(write) = self.writing.finish(ticket) else {
            return Ok(false);
        };
        result?;
        self.saved = Some(match write {
            NoteWrite::Save(entries) => entries,
            NoteWrite::Delete(original) => {
                if self.draft == original {
                    self.draft.clear();
                }
                self.note_id = None;
                Vec::new()
            }
        });
        Ok(true)
    }

    /// Для отмены правок достаточно последней принятой сервером версии.
    pub fn revert(&mut self) {
        self.draft = self.saved.clone().unwrap_or_default();
    }
}

/// Поля метаданных, доступные в форме. Пустые значения очищают поля на сайте.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaDraft {
    /// Личный комментарий к тайтлу.
    pub comment: String,
    /// История целиком: сервер сам пересчитывает число пересмотров.
    pub history: Vec<Rewatch>,
}

impl MetaDraft {
    fn from_bookmark(b: &Bookmark) -> Self {
        Self {
            comment: b.meta.comment.clone().unwrap_or_default(),
            history: b.meta.rewatches_history.clone(),
        }
    }
}

/// Снимок изменённых полей. Папка могла смениться, пока форма была открыта.
#[derive(Debug)]
pub struct MetaSave {
    site: Site,
    slug: String,
    update: BookmarkMetaUpdate,
}

impl MetaSave {
    fn update_for(&self, current: Option<&Bookmark>) -> libsocial::Result<(u64, &BookmarkMetaUpdate)> {
        Ok((current.ok_or(Error::NotFound)?.status, &self.update))
    }

    /// Читаем папку перед записью, чтобы сохранить перенос и не создать удалённую закладку.
    pub async fn run(self, client: &Client) -> libsocial::Result<Bookmark> {
        let current = client.bookmark(self.site, &self.slug).await?;
        let (folder, update) = self.update_for(current.as_ref())?;
        client.update_bookmark_meta(self.site, &self.slug, folder, update).await
    }
}

/// Форма существующей закладки. Её id нужен для проверки ответа на запись.
#[derive(Debug, Clone)]
pub struct MetaEditor {
    site: Site,
    slug: String,
    bookmark_id: u64,
    saved: MetaDraft,
    /// Можно продолжать ввод, пока сервер сохраняет прежние значения.
    pub draft: MetaDraft,
    pending: Pending<BookmarkMetaUpdate>,
}

impl MetaEditor {
    /// Slug берётся из карточки: в ответе о закладке вложенного тайтла может не быть.
    pub fn new(site: Site, slug: &str, bookmark: &Bookmark) -> Self {
        let saved = MetaDraft::from_bookmark(bookmark);
        Self {
            site,
            slug: slug.to_owned(),
            bookmark_id: bookmark.id,
            draft: saved.clone(),
            saved,
            pending: Pending(None),
        }
    }

    /// Изменения относительно последней подтверждённой записи.
    pub fn is_dirty(&self) -> bool {
        self.draft != self.saved
    }

    /// Пока снимок не подтверждён, повторная запись ждёт его результата.
    pub fn is_saving(&self) -> bool {
        self.pending.is_busy()
    }

    /// Вместе с папкой уходят только изменённые поля метаданных.
    pub fn start_save(&mut self) -> Option<(Ticket, MetaSave)> {
        if !self.is_dirty() {
            return None;
        }
        let update = BookmarkMetaUpdate {
            comment: (self.draft.comment != self.saved.comment).then(|| self.draft.comment.trim().to_owned()),
            rewatches_history: (self.draft.history != self.saved.history).then(|| self.draft.history.clone()),
        };
        let ticket = self.pending.start(update.clone())?;
        Some((
            ticket,
            MetaSave {
                site: self.site,
                slug: self.slug.clone(),
                update,
            },
        ))
    }

    /// Ответ может содержать только id и папку, поэтому подтверждаем поля из снимка.
    /// Правки после отправки остаются в форме. У комментария сайт обрезает крайние пробелы.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<Bookmark, E>) -> Result<(), E> {
        let Some(sent) = self.pending.finish(ticket) else {
            return Ok(());
        };
        let bookmark = result?;
        if bookmark.id != self.bookmark_id {
            return Ok(());
        }
        if let Some(comment) = sent.comment {
            if self.draft.comment.trim() == comment {
                self.draft.comment.clone_from(&comment);
            }
            self.saved.comment = comment;
        }
        if let Some(history) = sent.rewatches_history {
            self.saved.history = history;
        }
        Ok(())
    }

    /// Вернуть оба поля к последним подтверждённым значениям.
    pub fn revert(&mut self) {
        self.draft.clone_from(&self.saved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json};

    fn folder(id: u64, site: Site) -> BookmarkFolder {
        from_value(json!({"id": id, "site_ids": [site.id()], "name": "Папка"})).unwrap()
    }

    #[test]
    fn folders_validate_and_snapshot_drafts() {
        let site = Site::MangaLib;
        let folders = [folder(51, site), folder(1, site), folder(52, Site::AnimeLib)];
        let [own, system, other] = &folders;
        let mut form = Folders::new(site, &folders);
        assert_eq!(form.order, [51, 1]);
        assert!(form.create(" \t").is_none());
        form.draft.name = Some(" ".into());
        assert!(form.update(own).is_none());
        form.draft.name = Some("Новое".into());
        assert!(form.update(system).is_none());
        assert!(form.update(other).is_none());
        assert!(form.delete(own, Some(own)).is_none());
        assert!(form.delete(own, Some(other)).is_none());
        assert!(form.delete(system, None).is_none());
        for order in [vec![51, 52], vec![51, 51], vec![51]] {
            form.order = order;
            assert!(form.reorder(&folders).is_none());
        }
        form.order = vec![1, 51];
        let (t, step) = form.reorder(&folders).unwrap();
        form.order.reverse();
        assert!(matches!(step.action, FolderAction::Reorder(ids) if ids == [1, 51]));
        assert_eq!(form.finish(t, Err("сеть")), Err("сеть"));

        let (t, step) = form.update(own).unwrap();
        form.draft.name = None;
        assert!(matches!(step.action, FolderAction::Update(51, update) if update.name.as_deref() == Some("Новое")));
        assert_eq!(own.name, "Папка");
        assert_eq!(form.finish::<()>(t, Ok(())), Ok(true));

        let (t, step) = form.delete(own, Some(system)).unwrap();
        assert!(matches!(step.action, FolderAction::Delete(51, Some(1))));
        assert_eq!(form.finish::<()>(t, Ok(())), Ok(true));
        let (_, step) = form.notifications(vec![(1, true)]).unwrap();
        assert!(matches!(step.action, FolderAction::Notifications(values) if values == [(1, true)]));
    }

    #[test]
    fn folders_refresh_only_after_own_confirmation() {
        let mut form = Folders::new(Site::AnimeLib, &[]);
        let (t, step) = form.create(" новая ").unwrap();
        assert!(matches!(step.action, FolderAction::Create(s) if s == "новая"));
        assert!(form.create("новая").is_none());
        assert!(form.notifications(vec![(21, false)]).is_none());
        let mut copy = form.clone();
        let (own, _) = copy.create("другая").unwrap();
        assert_eq!(copy.finish(t, Err("чужой ответ")), Ok(false));
        assert!(copy.is_busy());
        assert_eq!(form.finish::<()>(own, Ok(())), Ok(false));
        assert_eq!(form.finish::<()>(t, Ok(())), Ok(true));
        assert_eq!(copy.finish(own, Err("сеть")), Err("сеть"));
        assert!(!copy.is_busy());
    }

    fn page<T>(items: Vec<T>, has_next: bool) -> Page<T> {
        let mut page = Page::empty();
        page.items = items;
        page.has_next = has_next;
        page
    }

    fn bookmark(id: u64, media: u64, status: u64) -> Bookmark {
        from_value(json!({"id": id, "media_id": media, "status": status})).unwrap()
    }

    #[test]
    fn folder_pages_scope_query_and_tickets() {
        let mut list = FolderPage::new(Site::AnimeLib, 30, 21);
        let stale = list.next_request().unwrap().0;
        list.selection.insert(8);
        list.set_filter(Some(BookmarkSort::Rating), Some(SortOrder::Desc), " поиск ");
        assert!(list.selection.is_empty());
        let (t, req) = list.next_request().unwrap();
        assert_eq!(req.site, Site::AnimeLib);
        assert_eq!((req.query.user_id, req.query.folder, req.query.page), (30, Some(21), 1));
        assert_eq!(
            (req.query.sort, req.query.order),
            (Some(BookmarkSort::Rating), Some(SortOrder::Desc))
        );
        assert_eq!(req.query.text, "поиск");
        assert!(list.next_request().is_none());
        let mut copy = list.clone();
        let other = copy.next_request().unwrap().0;
        list.apply(other, Err("сеть")).unwrap();
        list.apply::<()>(stale, Ok(page(vec![bookmark(1, 2, 21)], false)))
            .unwrap();
        assert!(list.is_loading() && list.items().next().is_none());
        assert_eq!(list.apply(t, Err("сеть")), Err("сеть"));
        assert_eq!(list.next_request().unwrap().1.query.page, 1);
    }

    #[test]
    fn bulk_uses_sent_selection_and_refreshes_counts() {
        let mut list = FolderPage::new(Site::MangaLib, 1, 2);
        for action in [BulkAction::Remove, BulkAction::Add(2), BulkAction::Move(1)] {
            assert!(list.begin(action).is_none());
        }
        list.selection.insert(20);
        assert!(list.begin(BulkAction::Move(2)).is_none());
        let (t, step) = list.begin(BulkAction::Add(2)).unwrap();
        assert_eq!(step.ids, [20]);
        list.selection.insert(21);
        assert!(list.begin(BulkAction::Remove).is_none());
        let mut copy = list.clone();
        let (other, _) = copy.begin(BulkAction::Remove).unwrap();
        assert_eq!(copy.finish::<()>(t, Ok(())), Ok(false));
        assert_eq!(list.finish(other, Err("сеть")), Ok(false));
        assert!(list.is_busy());
        assert_eq!(list.finish::<()>(t, Ok(())), Ok(true));
        assert_eq!(list.selection, [21].into());
        assert_eq!(copy.finish(other, Err("сеть")), Err("сеть"));
        assert_eq!(copy.selection, [20, 21].into());
    }

    #[test]
    fn bulk_confirmation_filters_only_earlier_pages() {
        for action in [BulkAction::Remove, BulkAction::Move(3)] {
            let mut list = FolderPage::new(Site::MangaLib, 7, 2);
            let t = list.next_request().unwrap().0;
            let from_media =
                from_value(json!({"id": 10, "status": 2, "media": {"id": 20, "slug_url":"20--test"}})).unwrap();
            list.apply::<()>(t, Ok(page(vec![from_media], true))).unwrap();
            list.selection.extend([20, 21]);
            let (t, _) = list.begin(action).unwrap();
            let (late, req) = list.next_request().unwrap();
            assert_eq!(req.query.page, 2);
            assert_eq!(list.items().count(), 1);
            assert_eq!(list.finish::<()>(t, Ok(())), Ok(true));
            assert_eq!(list.items().count(), 0);
            assert!(list.next_request().is_none());
            list.apply::<()>(
                late,
                Ok(page(
                    vec![
                        from_value(json!({"id": 10, "status": 2})).unwrap(),
                        bookmark(11, 21, 2),
                        bookmark(12, 22, 2),
                    ],
                    true,
                )),
            )
            .unwrap();
            assert_eq!(list.items().map(|b| b.id).collect::<Vec<_>>(), [12]);

            let mut restored = bookmark(10, 20, 2);
            restored.rating = Some(5.0);
            let (fresh, req) = list.next_request().unwrap();
            assert_eq!(req.query.page, 3);
            list.apply::<()>(fresh, Ok(page(vec![restored, bookmark(13, 21, 2)], false)))
                .unwrap();
            assert_eq!(list.items().count(), 3);
            assert_eq!(list.items().find(|b| b.id == 10).unwrap().rating, Some(5.0));
            assert!(!list.has_next());
        }
    }

    fn entry(text: &str) -> NoteEntry {
        NoteEntry {
            position: "1".into(),
            text: text.into(),
        }
    }

    fn group(id: Option<u64>) -> NoteGroup {
        NoteGroup {
            id,
            number: NoteNumber {
                first: "3".into(),
                secondary: "1".into(),
            },
            item: None,
            notes: vec![entry("текст")],
        }
    }

    #[test]
    fn notes_page_by_bookmark_and_drop_stale_results() {
        let mut notes = Notes::new(100, BookmarkType::Anime);
        let old = notes.next_request().unwrap().0;
        notes.reload();
        let (t, req) = notes.next_request().unwrap();
        assert_eq!((req.bookmark_id, req.kind, req.page), (100, BookmarkType::Anime, 1));
        let mut copy = notes.clone();
        let foreign = copy.next_request().unwrap().0;
        for other in [old, foreign] {
            notes.apply(other, Err("сеть")).unwrap();
            assert!(notes.next_request().is_none());
        }
        notes
            .apply::<()>(t, Ok(page(vec![group(None), group(Some(8))], true)))
            .unwrap();
        let (t, req) = notes.next_request().unwrap();
        assert_eq!(req.page, 2);
        notes
            .apply::<()>(t, Ok(page(vec![group(Some(8)), group(Some(9))], false)))
            .unwrap();
        assert_eq!(notes.list().items().len(), 2);
        assert!(!notes.list().has_next());
    }

    fn editor() -> NoteEditor {
        NoteEditor::new(100, BookmarkType::Manga, 27, group(None).number)
    }

    #[test]
    fn note_editor_snapshots_valid_entries_for_existing_bookmark() {
        let mut form = editor();
        assert!(form.start_save().is_none());
        let (t, req) = form.start_load().unwrap();
        assert_eq!(req.bookmark_id, 100);
        form.loaded::<()>(t, Ok(None)).unwrap();
        assert!(form.is_loaded() && !form.is_dirty());
        assert!(form.start_delete().is_none());
        for invalid in [
            vec![],
            vec![entry(" ")],
            vec![NoteEntry {
                position: "".into(),
                text: "т".into(),
            }],
            vec![entry("т"); 16],
        ] {
            form.draft = invalid;
            assert!(form.start_save().is_none());
        }
        form.draft = vec![entry("прежняя"); 15];
        let (t, NoteStep::Save(note)) = form.start_save().unwrap() else {
            panic!()
        };
        assert_eq!(
            (note.bookmark_id, note.item_id, note.kind),
            (100, 27, BookmarkType::Manga)
        );
        assert_eq!((note.number_first.as_str(), note.number_secondary.as_str()), ("3", "1"));
        assert_eq!(note.entries, form.draft);
        form.draft[0] = entry("новая");
        assert!(form.start_save().is_none() && form.start_load().is_none());
        let mut copy = form.clone();
        let (other, _) = copy.start_save().unwrap();
        assert_eq!(form.finish(other, Err("чужая")), Ok(false));
        assert_eq!(copy.finish::<()>(t, Ok(())), Ok(false));
        assert_eq!(form.finish::<()>(t, Ok(())), Ok(true));
        assert_eq!(form.draft[0], entry("новая"));
        assert!(form.is_dirty());
        form.revert();
        assert_eq!(form.draft, note.entries);
        assert!(!form.is_dirty() && form.start_delete().is_none());
        assert_eq!(copy.finish(other, Err("сеть")), Err("сеть"));
        assert!(copy.start_save().is_some());
    }

    #[test]
    fn note_load_and_delete_release_only_own_operation() {
        let mut form = editor();
        let (old, _) = form.start_load().unwrap();
        let mut copy = form.clone();
        let (foreign, _) = copy.start_load().unwrap();
        form.loaded::<()>(foreign, Ok(None)).unwrap();
        assert!(form.start_load().is_none());
        let mut odd = group(Some(8));
        odd.number.first = "9".into();
        form.loaded::<()>(old, Ok(Some(odd))).unwrap();
        assert!(!form.is_loaded());
        let (t, _) = form.start_load().unwrap();
        form.loaded::<()>(t, Ok(Some(group(Some(8))))).unwrap();
        form.draft = vec![entry("правка")];
        let (t, _) = form.start_load().unwrap();
        assert!(form.start_delete().is_none() && form.start_save().is_none());
        form.loaded::<()>(t, Ok(Some(group(Some(8))))).unwrap();
        assert!(form.is_dirty());
        let (t, step) = form.start_delete().unwrap();
        assert!(matches!(
            step,
            NoteStep::Delete {
                note_id: 8,
                bookmark_id: 100,
                kind: BookmarkType::Manga
            }
        ));
        assert!(form.start_delete().is_none() && form.start_save().is_none());
        assert_eq!(form.finish(t, Err("сеть")), Err("сеть"));
        assert_eq!(form.draft, [entry("правка")]);
        let (t, _) = form.start_delete().unwrap();
        form.draft = vec![entry("следующая")];
        assert_eq!(form.finish::<()>(t, Ok(())), Ok(true));
        assert!(form.is_dirty() && form.start_delete().is_none());
        form.revert();
        assert!(form.draft.is_empty());
    }

    #[test]
    fn meta_save_preserves_later_edits_and_ignores_foreign_answers() {
        let mut form = MetaEditor::new(Site::SlashLib, "8--test", &bookmark(1, 8, 51));
        assert!(form.start_save().is_none());
        form.draft.comment = " текст ".into();
        let (t, step) = form.start_save().unwrap();
        assert_eq!((step.site, step.slug.as_str()), (Site::SlashLib, "8--test"));
        assert_eq!(step.update.comment.as_deref(), Some("текст"));
        assert!(step.update.rewatches_history.is_none());
        assert!(form.start_save().is_none());
        let period = Rewatch::new("2025-01-01", None);
        form.draft.history.push(period.clone());
        let mut copy = form.clone();
        let (foreign, _) = copy.start_save().unwrap();
        form.finish(foreign, Err("сеть")).unwrap();
        copy.finish::<()>(t, Ok(bookmark(1, 8, 99))).unwrap();
        assert!(form.is_saving() && copy.is_saving());
        let mut answer = bookmark(1, 8, 52);
        answer.meta.comment = Some("текст".into());
        form.finish::<()>(t, Ok(answer)).unwrap();
        assert!(form.is_dirty());
        assert_eq!(form.draft.comment, "текст");
        let (t, step) = form.start_save().unwrap();
        assert!(step.update.comment.is_none());
        assert_eq!(step.update.rewatches_history, Some(vec![period]));
        form.finish::<()>(t, Ok(bookmark(2, 9, 3))).unwrap();
        assert!(form.is_dirty() && !form.is_saving());
        let (t, _) = form.start_save().unwrap();
        assert_eq!(form.finish(t, Err("сеть")), Err("сеть"));
        form.revert();
        assert!(form.draft.history.is_empty() && !form.is_dirty());
        assert_eq!(form.draft.comment, "текст");
    }

    #[test]
    fn meta_save_uses_folder_after_bulk_move() {
        let mut current = bookmark(1, 8, 51);
        let mut form = MetaEditor::new(Site::MangaLib, "8--test", &current);
        let mut list = FolderPage::new(Site::MangaLib, 7, current.status);
        let page_ticket = list.next_request().unwrap().0;
        list.apply::<()>(page_ticket, Ok(page(vec![current.clone()], false)))
            .unwrap();
        list.selection.insert(8);
        let (ticket, step) = list.begin(BulkAction::Move(52)).unwrap();
        let BulkAction::Move(folder) = step.action else {
            panic!()
        };
        current.status = folder;
        list.finish::<()>(ticket, Ok(())).unwrap();

        form.draft.comment = "правка".into();
        let (_, save) = form.start_save().unwrap();
        let (folder, update) = save.update_for(Some(&current)).unwrap();
        assert_eq!(folder, 52);
        assert_eq!(update.comment.as_deref(), Some("правка"));
        assert!(matches!(save.update_for(None), Err(Error::NotFound)));
    }

    #[test]
    fn sparse_meta_answers_preserve_comment_and_history() {
        let mut original = bookmark(1, 8, 51);
        let first = Rewatch::new("2025-01-01", None);
        original.meta.rewatches_history.push(first.clone());
        let mut form = MetaEditor::new(Site::MangaLib, "8--test", &original);
        form.draft.comment = " текст ".into();
        let (t, _) = form.start_save().unwrap();
        form.draft.comment.push(' ');
        form.finish::<()>(t, Ok(bookmark(1, 8, 51))).unwrap();
        assert_eq!(form.draft.comment, "текст");
        assert_eq!(form.draft.history, std::slice::from_ref(&first));
        assert!(!form.is_dirty());

        let second = Rewatch::new("2026-01-01", None);
        form.draft.history.push(second.clone());
        let (t, step) = form.start_save().unwrap();
        assert_eq!(step.update.rewatches_history, Some(vec![first.clone(), second.clone()]));
        assert!(step.update.comment.is_none());
        form.draft.comment = "новее".into();
        form.finish::<()>(t, Ok(bookmark(1, 8, 51))).unwrap();
        assert_eq!(form.draft.comment, "новее");
        form.revert();
        assert_eq!(form.draft.comment, "текст");
        assert_eq!(form.draft.history, [first, second]);
    }

    #[test]
    fn folder_reload_drops_rows_without_media_before_deduplication() {
        let mut list = FolderPage::new(Site::MangaLib, 7, 51);
        let t = list.next_request().unwrap().0;
        list.apply::<()>(t, Ok(page(vec![bookmark(1, 8, 51)], true))).unwrap();
        list.selection.insert(8);
        let (remove, _) = list.begin(BulkAction::Remove).unwrap();
        list.reload();
        let late = list.next_request().unwrap().0;
        list.finish::<()>(remove, Ok(())).unwrap();
        let sparse = from_value(json!({"id": 1, "status": 51})).unwrap();
        list.apply::<()>(late, Ok(page(vec![sparse], true))).unwrap();
        assert_eq!(list.items().count(), 0);
        let fresh = list.next_request().unwrap().0;
        list.apply::<()>(fresh, Ok(page(vec![bookmark(1, 8, 51)], false)))
            .unwrap();
        assert_eq!(list.items().map(media_id).collect::<Vec<_>>(), [Some(8)]);
    }

    #[test]
    fn first_note_load_preserves_input_and_enables_save() {
        let mut form = editor();
        let (t, _) = form.start_load().unwrap();
        form.draft.push(entry("ввод"));
        assert_eq!(form.loaded(t, Err("сеть")), Err("сеть"));
        assert!(form.start_save().is_none());
        let (t, _) = form.start_load().unwrap();
        form.loaded::<()>(t, Ok(Some(group(Some(8))))).unwrap();
        assert_eq!(form.draft, [entry("ввод")]);
        assert!(form.start_save().is_some());
        form.revert();
        assert_eq!(form.draft, [entry("текст")]);
    }

    #[test]
    fn delete_replay_accepts_only_not_found_or_success() {
        assert!(deleted(Ok(())).is_ok());
        assert!(deleted(Err(Error::NotFound)).is_ok());
        assert!(matches!(deleted(Err(Error::Other("сеть".into()))), Err(Error::Other(s)) if s == "сеть"));
    }
}
