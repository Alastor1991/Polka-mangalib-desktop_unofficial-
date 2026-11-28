//! Запись в дерево комментариев. Оболочка выполняет запросы и возвращает ответы по метке.
//! Запись отзывает начатое чтение дерева. После ответа оболочка снова запрашивает
//! нужную страницу и закреплённые, при `needs_reload` листание начнётся сначала.

use crate::comments::Thread;
use crate::paging::{Busy, Pending, Section, Ticket, deleted};
use libsocial::comments::{
    Comment, CommentNotify, CommentPage, CommentSort, CommentWatch, NewComment, ReportType, Sticker, StickerPack,
    Target, Uploaded, Vote, Votes,
};
use libsocial::rich::{Block, Doc, Inline, Picture};
use libsocial::{Client, Error};

/// Сортировка и номер страницы относятся к дереву, открытому в момент запроса.
#[derive(Debug)]
pub struct CommentsRequest {
    /// Адрес дерева фиксируется до выполнения запроса.
    pub(crate) target: Target,
    /// Порядок относится к запрошенной странице.
    pub(crate) sort: CommentSort,
    /// Номер страницы выдаёт дерево.
    pub(crate) page: u32,
}

impl CommentsRequest {
    /// Корни и ответы приходят вместе для выбранной темы.
    pub async fn run(self, client: &Client) -> libsocial::Result<CommentPage> {
        client.comments(self.target, self.sort, self.page).await
    }
}

/// Имена вложений нужны редактору сайта при сохранении текста.
#[derive(Debug, Clone, Default)]
pub struct CommentForm {
    /// Форматирование остаётся в черновике до подтверждения записи.
    pub text: Doc,
    /// Порядок загрузок определяет порядок вложений в комментарии.
    pub images: Vec<Uploaded>,
}

impl CommentForm {
    /// HTML может содержать стикер или картинку без имени загрузки. Оболочка предлагает
    /// заменить такое вложение явно: из адреса картинки сайт не восстановит узел редактора.
    pub fn has_unavailable_media(&self) -> bool {
        fn missing_inline(items: &[Inline], missing: &impl Fn(&Picture) -> bool) -> bool {
            items.iter().any(|item| match item {
                Inline::Image(pic) => missing(pic),
                Inline::Spoiler { content, .. } => missing_inline(content, missing),
                _ => false,
            })
        }

        fn missing_block(block: &Block, missing: &impl Fn(&Picture) -> bool) -> bool {
            match block {
                Block::Paragraph(items) | Block::Heading { content: items, .. } => missing_inline(items, missing),
                Block::Images(pictures) => pictures.iter().any(missing),
                Block::Sticker(_) | Block::TitleCard { .. } => true,
                Block::Quote(blocks) | Block::Spoiler { blocks, .. } => {
                    blocks.iter().any(|b| missing_block(b, missing))
                }
                Block::List { items, .. } => items.iter().flatten().any(|b| missing_block(b, missing)),
                Block::Rule => false,
            }
        }

        let missing = |pic: &Picture| {
            !self.images.iter().any(|image| {
                !image.name.is_empty()
                    && [&image.url, &image.preview_url, &image.original_url]
                        .into_iter()
                        .flatten()
                        .any(|url| url == &pic.url || Some(url) == pic.original.as_ref())
            })
        };
        self.text.blocks.iter().any(|b| missing_block(b, &missing))
    }

    fn has_content(&self) -> bool {
        !self.text.plain_text().is_empty() || self.images.iter().any(|image| !image.name.is_empty())
    }
}

/// Черновик хранит родителя ответа даже после перечитывания первой страницы.
#[derive(Debug, Clone, Default)]
pub struct CommentComposer {
    /// Ответ без родителя становится новым корнем.
    pub reply_to: Option<Comment>,
    /// Сайт принимает один стикер, отдельно от текста и изображений.
    pub sticker: Option<Sticker>,
    /// Черновик остаётся доступен для ввода во время отправки.
    pub form: CommentForm,
}

/// Загруженные файлы можно приложить только после ответа сервера.
#[derive(Debug)]
pub struct CommentImages(Vec<(String, Vec<u8>)>);

impl CommentImages {
    /// Сервер проверяет право на загрузку и возвращает имена для редактора.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<Uploaded>> {
        client.upload_comment_images(self.0).await
    }
}

/// Снимок отправленного комментария отделён от продолжающегося ввода.
#[derive(Debug)]
pub struct CommentPost(NewComment);

impl CommentPost {
    /// Только сохранённая запись даёт дереву настоящий id нового комментария.
    pub async fn run(self, client: &Client) -> libsocial::Result<Comment> {
        client.post_comment(&self.0).await
    }
}

/// Закреплённые могут прийти как до, так и после корней первой страницы.
#[derive(Debug)]
pub struct StickyComments(Target);

impl StickyComments {
    /// Сервер выбирает закреплённые для всего объекта.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<Comment>> {
        client.sticky_comments(self.0).await
    }
}

/// Причины жалоб запрашиваются при открытии формы: их список меняет сайт.
#[derive(Debug)]
pub struct ReportReasonsRequest;

impl ReportReasonsRequest {
    /// Для комментариев сайт использует отдельное пространство имён причин.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<ReportType>> {
        client.report_types().await
    }
}

/// Наборы нужны только при открытии выбора стикера пользователем с премиумом.
#[derive(Debug)]
pub struct StickerPacksRequest;

impl StickerPacksRequest {
    /// Адреса изображений и id для отправки приходят в одном наборе.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<StickerPack>> {
        client.sticker_packs().await
    }
}

/// Даже при смене экрана переключатель относится к исходному объекту.
#[derive(Debug)]
pub struct SubscriptionRequest {
    watch: CommentWatch,
    toggle: bool,
}

impl SubscriptionRequest {
    /// После пустого ответа на запись оболочка берёт у раздела запрос чтения.
    pub async fn run(self, client: &Client) -> libsocial::Result<Option<CommentNotify>> {
        if self.toggle {
            client.toggle_comment_subscription(self.watch).await
        } else {
            client.comment_subscription(self.watch).await
        }
    }
}

#[derive(Debug)]
enum Write {
    Vote(Vote),
    Edit(Doc, Vec<Uploaded>),
    Delete,
    Report(String, String),
}

/// Оболочка расходует шаг один раз и возвращает метку без отдельного id.
#[derive(Debug)]
pub struct CommentStep {
    id: u64,
    write: Write,
}

impl CommentStep {
    /// При правке сервер присылает запись. Для остальных действий достаточно подтверждения.
    pub async fn run(self, client: &Client) -> libsocial::Result<Option<Comment>> {
        match self.write {
            Write::Vote(vote) => client.vote_comment(self.id, vote).await?,
            Write::Edit(text, images) => return client.edit_comment(self.id, &text, &images).await.map(Some),
            Write::Delete => deleted(client.delete_comment(self.id).await)?,
            Write::Report(reason, note) => client.report_comment(self.id, &reason, &note).await?,
        }
        Ok(None)
    }
}

#[derive(Debug)]
enum Action {
    Vote(Votes),
    Edit(Vec<Uploaded>),
    Delete,
    Report,
}

/// Комментарии в теме форума и на страницах, которые оболочка строит на этом разделе.
#[derive(Debug)]
pub struct CommentSection {
    thread: Thread,
    page: Pending<()>,
    sticky: Section<()>,
    refresh: bool,
    actions: Busy<Action>,
    /// Форма ответа живёт вместе с деревом и сохраняет ввод при перечитывании.
    composer: CommentComposer,
    sending: Pending<NewComment>,
    lost: bool,
    composer_upload: Pending<()>,
    editor_upload: Pending<()>,
    /// Оболочка передаёт ответ в Section::finish и показывает причину по её подписи.
    pub report_reasons: Section<Vec<ReportType>>,
    /// Одно чтение обслуживает все открытия выбора стикеров в этом разделе.
    pub sticker_packs: Section<Vec<StickerPack>>,
    editor: Option<(u64, CommentForm)>,
    watch: Option<CommentWatch>,
    subscription: Section<CommentNotify>,
    toggling: Pending<()>,
}

impl Clone for CommentSection {
    fn clone(&self) -> Self {
        let mut thread = self.thread.clone();
        for (id, action) in self.actions.entries() {
            if let Action::Vote(before) = action {
                thread.restore_votes(id, before.clone());
            }
        }
        let mut copy = Self {
            thread,
            page: self.page.clone(),
            sticky: self.sticky.clone(),
            refresh: self.refresh,
            actions: self.actions.clone(),
            composer: self.composer.clone(),
            sending: self.sending.clone(),
            lost: self.lost || self.is_sending(),
            composer_upload: self.composer_upload.clone(),
            editor_upload: self.editor_upload.clone(),
            report_reasons: self.report_reasons.clone(),
            sticker_packs: self.sticker_packs.clone(),
            editor: self.editor.clone(),
            watch: self.watch,
            subscription: if self.toggling.is_busy() {
                Section::new()
            } else {
                self.subscription.clone()
            },
            toggling: self.toggling.clone(),
        };
        if self.writing() {
            copy.require_reload();
        }
        copy
    }
}

impl CommentSection {
    /// Для подписки на главу или серию нужен id родительского тайтла.
    pub fn new(target: Target, title_id: Option<u64>) -> Self {
        let watch = match target {
            Target::Manga(id) => Some(CommentWatch::manga(id)),
            Target::Anime(id) => Some(CommentWatch::anime(id)),
            Target::Chapter { chapter_id, .. } => title_id.map(|id| CommentWatch::chapter(id, chapter_id)),
            Target::Episode(episode) => title_id.map(|id| CommentWatch::episode(id, episode)),
            _ => None,
        };
        Self {
            thread: Thread::new(target, CommentSort::default()),
            page: Pending(None),
            sticky: Section::new(),
            refresh: false,
            actions: Busy::new(),
            composer: CommentComposer::default(),
            sending: Pending(None),
            lost: false,
            composer_upload: Pending(None),
            editor_upload: Pending(None),
            report_reasons: Section::new(),
            sticker_packs: Section::new(),
            editor: None,
            watch,
            subscription: Section::new(),
            toggling: Pending(None),
        }
    }

    /// Одно дерево задаёт порядок показа страниц, закреплений и свежих ответов.
    pub fn thread(&self) -> &Thread {
        &self.thread
    }

    /// Сворачивание ветки не требует менять данные комментария.
    pub fn toggle_branch(&mut self, id: u64) {
        self.thread.toggle(id);
    }

    /// Первая страница может не содержать уже отправленный комментарий.
    /// Даже после перечитывания повтор требует подтверждения через `retry_anyway`.
    pub fn is_lost(&self) -> bool {
        self.lost
    }

    /// Пользователь подтвердил повтор, хотя предыдущая отправка могла пройти.
    pub fn retry_anyway(&mut self) {
        self.lost = false;
    }

    /// Кнопка отправки ждёт ответа даже при дальнейшем вводе.
    pub fn is_sending(&self) -> bool {
        self.sending.is_busy()
    }

    /// Сохранение ждёт только файлы своей формы.
    pub fn is_uploading(&self, edit_id: Option<u64>) -> bool {
        match edit_id {
            Some(id) => self.editor.as_ref().is_some_and(|(open, _)| *open == id) && self.editor_upload.is_busy(),
            None => self.composer_upload.is_busy(),
        }
    }

    /// Все кнопки одной записи ждут её шага. У соседней записи своя метка.
    pub fn is_busy(&self, id: u64) -> bool {
        self.actions.contains(id)
    }

    fn writing(&self) -> bool {
        self.is_sending() || self.actions.entries().next().is_some()
    }

    fn cancel_reads(&mut self) {
        self.page = Pending(None);
        if self.sticky.is_loading() {
            self.sticky.reset();
        }
    }

    fn require_reload(&mut self) {
        self.refresh = true;
        self.page = Pending(None);
        self.sticky.reset();
    }

    /// После неоднозначного ответа оболочка запрашивает первую страницу и закреплённые.
    pub fn needs_reload(&self) -> bool {
        self.refresh
    }

    /// Старые ответы больше не подходят. Чтение дерева и подписки начнётся после записей.
    pub fn reload(&mut self) {
        self.subscription.reset();
        self.thread = Thread::new(self.thread.target, self.thread.sort);
        self.require_reload();
    }

    /// Прежний порядок больше не определяет номер следующей страницы.
    pub fn set_sort(&mut self, sort: CommentSort) {
        if self.thread.sort != sort {
            self.thread = Thread::new(self.thread.target, sort);
            self.require_reload();
        }
    }

    /// Оболочка может показать ожидание следующей страницы, сохраняя уже видимые ветки.
    pub fn is_loading_comments(&self) -> bool {
        self.page.is_busy()
    }

    /// После ошибки записи чтение начинается с первой страницы, даже в конце списка.
    pub fn next_comments_request(&mut self) -> Option<(Ticket, CommentsRequest)> {
        if self.writing() || self.toggling.is_busy() {
            return None;
        }
        let page = if self.needs_reload() { 1 } else { self.thread.next_page? };
        Some((
            self.page.start(())?,
            CommentsRequest {
                target: self.thread.target,
                sort: self.thread.sort,
                page,
            },
        ))
    }

    /// Старое дерево остаётся на экране до успешного перечитывания.
    pub fn apply_comments<E>(&mut self, ticket: Ticket, result: Result<CommentPage, E>) -> Result<(), E> {
        if self.page.finish(ticket).is_some() {
            let page = result?;
            if self.needs_reload() {
                let mut fresh = Thread::new(self.thread.target, self.thread.sort);
                if self.sticky.get().is_some() {
                    fresh.set_sticky(std::mem::take(&mut self.thread.sticky));
                }
                self.thread = fresh;
                self.refresh = false;
            }
            self.thread.add_page(page);
        }
        Ok(())
    }

    /// Закреплённые хранятся в дереве, а раздел сообщает о ходе чтения и его ошибках.
    pub fn sticky(&self) -> &Section<()> {
        &self.sticky
    }

    /// Запоздалое чтение не должно вернуть на экран уже удалённый комментарий.
    pub fn start_sticky(&mut self) -> Option<(Ticket, StickyComments)> {
        if self.writing() || self.toggling.is_busy() {
            return None;
        }
        Some((self.sticky.start()?, StickyComments(self.thread.target)))
    }

    /// Только принятая метка меняет закреплённые в дереве.
    pub fn sticky_loaded(&mut self, ticket: Ticket, result: libsocial::Result<Vec<Comment>>) {
        if self.sticky.is_loading() {
            self.sticky.finish(ticket, result.as_ref().map(|_| ()));
            if self.sticky.get().is_some()
                && let Ok(rows) = result
            {
                self.thread.set_sticky(rows);
            }
        }
    }

    /// Текущий черновик для показа в оболочке.
    pub fn composer(&self) -> &CommentComposer {
        &self.composer
    }

    /// Загруженные для прежнего черновика файлы не должны попасть в новый.
    pub fn replace_composer(&mut self, composer: CommentComposer) {
        self.composer_upload = Pending(None);
        self.composer = composer;
    }

    /// Выбор родителя сохраняет текст и вложения текущего черновика.
    pub fn set_reply_to(&mut self, parent: Option<Comment>) {
        self.composer.reply_to = parent;
    }

    /// Выбор стикера сохраняет остальные поля текущего черновика.
    pub fn set_sticker(&mut self, sticker: Option<Sticker>) {
        self.composer.sticker = sticker;
    }

    /// Пустые пробельные абзацы сами по себе не образуют комментария.
    pub fn post(&mut self) -> Option<(Ticket, CommentPost)> {
        if self.needs_reload()
            || self.is_sending()
            || self.lost
            || self.composer.form.has_unavailable_media()
            || self.is_uploading(None)
            || (!self.composer.form.has_content() && self.composer.sticker.is_none())
        {
            return None;
        }
        if let Some(parent) = &self.composer.reply_to
            && (parent.id == 0 || !belongs_to(parent, self.thread.target))
        {
            return None;
        }
        let draft = NewComment {
            target: self.thread.target,
            text: self.composer.form.text.clone(),
            images: self.composer.form.images.clone(),
            sticker: self.composer.sticker.clone(),
            reply_to: self.composer.reply_to.clone(),
        };
        let ticket = self.sending.start(draft.clone())?;
        self.cancel_reads();
        Some((ticket, CommentPost(draft)))
    }

    /// Успех очищает отправленную форму. Ошибка с текстом сервера возвращается оболочке.
    pub fn posted(&mut self, ticket: Ticket, result: libsocial::Result<Comment>) -> libsocial::Result<()> {
        let Some(sent) = self.sending.finish(ticket) else {
            return Ok(());
        };
        let comment = match result {
            Ok(comment) => comment,
            Err(error) => {
                self.lost = match &error {
                    Error::Network(source) => !source.is_connect(),
                    Error::Http { status, .. } => status.is_server_error(),
                    Error::ServiceDown { .. } => true,
                    Error::Decode { context, .. } => context == "comments",
                    _ => false,
                };
                self.require_reload();
                return Err(error);
            }
        };
        let parent = sent.reply_to.as_ref().map(|c| c.id);
        let target = sent.reply_to.as_ref().and_then(Comment::target).unwrap_or(sent.target);
        if comment.id == 0 || comment.parent_comment != parent || !belongs_to(&comment, target) {
            self.lost = true;
            self.require_reload();
            return Ok(());
        }
        self.thread.insert_posted(comment);
        if self.composer.form.text == sent.text
            && self.composer.form.images == sent.images
            && self.composer.reply_to.as_ref().map(|c| c.id) == parent
            && self.composer.sticker == sent.sticker
        {
            self.replace_composer(CommentComposer::default());
        }
        Ok(())
    }

    /// Для ответа и правки картинки добавляются к разным черновикам.
    pub fn start_upload(
        &mut self,
        edit_id: Option<u64>,
        files: Vec<(String, Vec<u8>)>,
    ) -> Option<(Ticket, CommentImages)> {
        if files.is_empty() {
            return None;
        }
        let ticket = match edit_id {
            Some(id) if !self.is_busy(id) && self.editor().is_some_and(|(open, _)| open == id) => {
                self.editor_upload.start(())?
            }
            None if !self.is_sending() && !self.lost => self.composer_upload.start(())?,
            _ => return None,
        };
        Some((ticket, CommentImages(files)))
    }

    /// Метка находит исходную форму, даже если оболочка уже закрыла редактор.
    pub fn uploaded(&mut self, ticket: Ticket, result: libsocial::Result<Vec<Uploaded>>) -> libsocial::Result<()> {
        let form = if self.composer_upload.finish(ticket).is_some() {
            &mut self.composer.form
        } else if self.editor_upload.finish(ticket).is_some()
            && let Some((_, form)) = &mut self.editor
        {
            form
        } else {
            return Ok(());
        };
        form.images.extend(result?.into_iter().filter(|i| !i.name.is_empty()));
        Ok(())
    }

    /// Оболочка рисует открытый редактор рядом с той записью, которой принадлежит черновик.
    pub fn editor(&self) -> Option<(u64, &CommentForm)> {
        self.editor.as_ref().map(|(id, form)| (*id, form))
    }

    /// Закрытие убирает черновик правки. Подтверждение уже выданного шага всё ещё обновит дерево.
    pub fn close_editor(&mut self) {
        self.editor_upload = Pending(None);
        self.editor = None;
    }

    /// Без id редактируется новый комментарий, с id доступен только открытый редактор.
    pub fn form_mut(&mut self, edit_id: Option<u64>) -> Option<&mut CommentForm> {
        match edit_id {
            Some(id) => self
                .editor
                .as_mut()
                .filter(|(edit, _)| *edit == id)
                .map(|(_, form)| form),
            None => Some(&mut self.composer.form),
        }
    }

    fn begin(&mut self, id: u64, action: Action, write: Write) -> Option<(Ticket, CommentStep)> {
        if self.needs_reload() {
            return None;
        }
        let ticket = self.actions.begin(id, action)?;
        self.cancel_reads();
        Some((ticket, CommentStep { id, write }))
    }

    /// Снимок голосов нужен для отката только у того же дерева.
    pub fn vote(&mut self, id: u64, vote: Vote) -> Option<(Ticket, CommentStep)> {
        let before = self.thread.get(id)?.votes.clone();
        let step = self.begin(id, Action::Vote(before), Write::Vote(vote))?;
        self.thread.apply_vote(id, vote);
        Some(step)
    }

    /// Время оболочки задаётся в Unix-секундах. Пока форма открыта, срок правки может истечь.
    pub fn can_edit(&self, id: u64, viewer: u64, now_secs: u64) -> bool {
        self.can_delete(id, viewer)
            && self
                .thread
                .get(id)
                .and_then(|c| c.created_at.as_deref())
                .and_then(created_secs)
                .is_some_and(|created| now_secs.saturating_sub(created) < 2 * 86400)
    }

    /// Неизвестный автор и гость не получают кнопку удаления.
    pub fn can_delete(&self, id: u64, viewer: u64) -> bool {
        viewer != 0
            && self
                .thread
                .get(id)
                .and_then(|c| c.user.as_ref())
                .is_some_and(|author| author.id == viewer)
    }

    /// Повторное открытие того же редактора сохраняет набранный текст.
    pub fn edit(&mut self, id: u64, viewer: u64, now_secs: u64) -> Option<&mut CommentForm> {
        if self.needs_reload() || self.is_busy(id) || !self.can_edit(id, viewer, now_secs) {
            return None;
        }
        if let Some((open, draft)) = self.editor() {
            if open == id {
                return self.form_mut(Some(id));
            }
            if self.editor_upload.is_busy() {
                return None;
            }
            let original = self.thread.get(open)?;
            if draft.text != original.text() || draft.images != original.attachments.as_deref().unwrap_or_default() {
                return None;
            }
        }
        let c = self.thread.get(id)?;
        self.editor = Some((
            id,
            CommentForm {
                text: c.text(),
                images: c.attachments.clone().unwrap_or_default(),
            },
        ));
        self.form_mut(Some(id))
    }

    /// Сохранение берёт снимок, поэтому последующий ввод остаётся в редакторе.
    pub fn save_edit(&mut self, id: u64, viewer: u64, now_secs: u64) -> Option<(Ticket, CommentStep)> {
        if self.is_uploading(Some(id)) || !self.can_edit(id, viewer, now_secs) {
            return None;
        }
        let form = self.form_mut(Some(id))?;
        if !form.has_content() || form.has_unavailable_media() {
            return None;
        }
        let write = Write::Edit(form.text.clone(), form.images.clone());
        let action = Action::Edit(form.images.clone());
        self.begin(id, action, write)
    }

    /// Дерево уберёт запись только после подтверждения сервера.
    pub fn delete(&mut self, id: u64, viewer: u64) -> Option<(Ticket, CommentStep)> {
        if !self.can_delete(id, viewer) {
            return None;
        }
        self.begin(id, Action::Delete, Write::Delete)
    }

    /// Повторное открытие списка причин использует уже прочитанный справочник.
    pub fn start_report_reasons(&mut self) -> Option<(Ticket, ReportReasonsRequest)> {
        Some((self.report_reasons.start()?, ReportReasonsRequest))
    }

    /// Право на премиум известно оболочке из аккаунта. Остальным справочник не нужен.
    pub fn start_sticker_packs(&mut self, premium: bool) -> Option<(Ticket, StickerPacksRequest)> {
        if !premium {
            return None;
        }
        Some((self.sticker_packs.start()?, StickerPacksRequest))
    }

    /// Причина берётся из Client::report_types, в запрос уходит её имя и пояснение.
    pub fn report(&mut self, id: u64, reason: &ReportType, note: String) -> Option<(Ticket, CommentStep)> {
        self.thread.get(id)?;
        if reason.name.is_empty() || (reason.comment_required() && note.trim().is_empty()) {
            return None;
        }
        self.begin(id, Action::Report, Write::Report(reason.name.clone(), note))
    }

    /// Даже неожиданный ответ освобождает запись. Оболочка повторяет чтение после ошибки.
    pub fn finish(&mut self, ticket: Ticket, result: libsocial::Result<Option<Comment>>) -> libsocial::Result<()> {
        let Some((id, action)) = self.actions.end_ticket(ticket) else {
            return Ok(());
        };
        match (action, result) {
            (action, Err(error)) => {
                if let Action::Vote(before) = action {
                    self.thread.restore_votes(id, before);
                }
                self.require_reload();
                Err(error)
            }
            (Action::Edit(images), Ok(Some(mut comment)))
                if comment.id == id
                    && !comment.comment.trim().is_empty()
                    && belongs_to(&comment, self.thread.target) =>
            {
                comment.attachments.get_or_insert(images);
                self.thread.replace(comment);
                Ok(())
            }
            (Action::Delete, Ok(None)) => {
                self.thread.remove(id);
                if self.editor.as_ref().is_some_and(|(edit, _)| *edit == id) {
                    self.close_editor();
                }
                Ok(())
            }
            (Action::Report | Action::Vote(_), Ok(None)) => Ok(()),
            _ => {
                self.require_reload();
                Ok(())
            }
        }
    }

    /// Отсутствие раздела означает, что у объекта нет известного адреса подписки.
    pub fn subscription(&self) -> Option<&Section<CommentNotify>> {
        self.watch.map(|_| &self.subscription)
    }

    /// До ответа кнопка показывает прежнее состояние и не принимает повторного нажатия.
    pub fn is_toggling(&self) -> bool {
        self.toggling.is_busy()
    }

    /// Чтение доступно при открытии и после неоднозначного переключения.
    pub fn start_subscription(&mut self) -> Option<(Ticket, SubscriptionRequest)> {
        let watch = self.watch?;
        if self.toggling.is_busy() || self.writing() {
            return None;
        }
        Some((self.subscription.start()?, SubscriptionRequest { watch, toggle: false }))
    }

    /// Следующее переключение ждёт подтверждённого состояния, чтобы не отменить предыдущее.
    pub fn toggle_subscription(&mut self) -> Option<(Ticket, SubscriptionRequest)> {
        let watch = self.watch?;
        self.subscription.get()?;
        Some((self.toggling.start(())?, SubscriptionRequest { watch, toggle: true }))
    }

    /// Ошибку переключения показываем сразу. Новый GET уточнит фактическое состояние.
    pub fn subscription_loaded(
        &mut self,
        ticket: Ticket,
        result: libsocial::Result<Option<CommentNotify>>,
    ) -> libsocial::Result<()> {
        let state = result.map(|state| {
            state.filter(|n| n.content_id.is_none() || n.content_id == self.watch.and_then(|w| w.content_id))
        });
        if self.toggling.finish(ticket).is_some() {
            self.subscription.reset();
            if let Some(value) = state? {
                self.subscription.set(value);
            }
        } else {
            self.subscription.finish(
                ticket,
                state.and_then(|s| {
                    s.ok_or_else(|| Error::Other("Не пришло состояние подписки. Обновите раздел.".into()))
                }),
            );
        }
        Ok(())
    }
}

// У главы в ответе сервера указан номер страницы, даже когда открыта глава целиком.
fn belongs_to(comment: &Comment, target: Target) -> bool {
    (comment.relation_type.is_empty() || comment.relation_type == target.post_type())
        && (comment.relation_id == 0 || comment.relation_id == target.post_id())
        && (target.page().is_none() || comment.post_page.is_none() || target.page() == comment.post_page)
}

// Сервер присылает UTC с долями секунды. Срок правки сравниваем с часами оболочки
// в Unix-секундах, поэтому часовой пояс устройства на границу двух суток не влияет.
fn created_secs(s: &str) -> Option<u64> {
    let (date, time) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let year: u64 = year.parse().ok()?;
    let month: usize = month.parse().ok()?;
    let day: u64 = day.parse().ok()?;
    let time = time.strip_suffix('Z').unwrap_or(time);
    let time = match time.split_once('.') {
        Some((clock, fraction)) if !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit()) => clock,
        Some(_) => return None,
        None => time,
    };
    let (hour, rest) = time.split_once(':')?;
    let (minute, second) = rest.split_once(':')?;
    let (hour, minute, second): (u64, u64, u64) = (hour.parse().ok()?, minute.parse().ok()?, second.parse().ok()?);
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let months = [31, 28 + u64::from(leap), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=months[month - 1]).contains(&day) {
        return None;
    }
    let leap_years = |year: u64| year / 4 - year / 100 + year / 400;
    let days =
        (year - 1970) * 365 + leap_years(year - 1) - leap_years(1969) + months[..month - 1].iter().sum::<u64>() + day
            - 1;
    Some(days * 86400 + hour * 3600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsocial::ClientConfig;
    use serde_json::json;
    use std::time::Duration;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn config(api: String) -> ClientConfig {
        ClientConfig {
            api_mirrors: vec![api],
            api_interval: Duration::ZERO,
            ..Default::default()
        }
    }

    const NOW: u64 = 1_725_944_452;

    fn comment(id: u64) -> Comment {
        serde_json::from_value(json!({"id":id,"user":{"id":7},"comment":"<p>текст</p>",
            "relation_type":"manga","relation_id":4,"created_at":"2024-09-10T05:00:52.000000Z",
            "votes":{"up":3,"down":1}}))
        .unwrap()
    }

    fn image(name: &str) -> Uploaded {
        serde_json::from_value(json!({"name":name})).unwrap()
    }

    fn load_roots(s: &mut CommentSection, page: u32, roots: &[u64], has_next: bool) {
        let (ticket, request) = s.next_comments_request().unwrap();
        assert_eq!(request.page, page);
        s.apply_comments::<()>(
            ticket,
            Ok(CommentPage {
                roots: roots.iter().copied().map(comment).collect(),
                replies: Vec::new(),
                has_next,
            }),
        )
        .unwrap();
    }

    fn section() -> CommentSection {
        let mut section = CommentSection::new(Target::Manga(4), None);
        load_roots(&mut section, 1, &[1, 2], true);
        section
    }

    fn reason() -> ReportType {
        serde_json::from_value(json!({"id": 52,"name":"abuse","metadata":{"comment_required":true}})).unwrap()
    }

    #[test]
    fn post_once_clears_draft() {
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain("ответ");
        s.set_reply_to(s.thread().get(1).cloned());
        let (ticket, request) = s.post().unwrap();
        assert_eq!(request.0.reply_to.unwrap().id, 1);
        assert!(s.post().is_none());
        assert!(s.next_comments_request().is_none());
        let mut saved = comment(3);
        saved.parent_comment = Some(1);
        s.posted(ticket, Ok(saved)).unwrap();
        assert_eq!(s.thread().reply_count(1), 1);
        assert!(s.composer().form.text.is_empty() && s.composer().reply_to.is_none());
        assert!(!s.is_sending());
    }

    #[test]
    fn posted_reply_visible_under_sticky_parent() {
        let mut s = section();
        let (pin, _) = s.start_sticky().unwrap();
        s.sticky_loaded(pin, Ok(vec![comment(1)]));
        s.form_mut(None).unwrap().text = Doc::from_plain("ответ");
        s.set_reply_to(s.thread().get(1).cloned());
        let (post, _) = s.post().unwrap();
        let mut saved = comment(3);
        saved.parent_comment = Some(1);
        s.posted(post, Ok(saved)).unwrap();
        let rows = s.thread().rows(1);
        assert_eq!((rows[1].comment.id, rows[1].depth), (3, 1));
    }

    #[test]
    fn edits_during_post_stay() {
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain("первый");
        let (ticket, _) = s.post().unwrap();
        s.replace_composer(CommentComposer::default());
        s.form_mut(None).unwrap().text = Doc::from_plain("второй");
        assert!(s.post().is_none());
        s.form_mut(None).unwrap().images.push(image("вложение"));
        s.set_reply_to(s.thread().get(2).cloned());
        s.posted(ticket, Ok(comment(3))).unwrap();
        assert_eq!(s.composer().form.text.plain_text(), "второй");
        assert_eq!(s.composer().form.images, [image("вложение")]);
        assert_eq!(s.composer().reply_to.as_ref().unwrap().id, 2);
    }

    #[test]
    fn empty_draft_needs_text_image_or_sticker() {
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain(" \n ");
        assert!(s.post().is_none());
        s.set_sticker(Some(
            serde_json::from_value(json!({"id":8,"sticker_pack_id":1,"name":"s"})).unwrap(),
        ));
        let (ticket, req) = s.post().unwrap();
        assert_eq!(req.0.sticker.unwrap().id, 8);
        s.posted(ticket, Ok(comment(3))).unwrap();
        assert!(s.composer().sticker.is_none());
        s.form_mut(None).unwrap().images.push(image("картинка"));
        assert!(s.post().is_some());
    }

    #[test]
    fn rejected_post_keeps_draft_and_reads_before_retry() {
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        let (ticket, _) = s.post().unwrap();
        let error = Error::Rejected {
            status: 422u16.try_into().unwrap(),
            message: "Причина с сайта".into(),
        };
        assert_eq!(s.posted(ticket, Err(error)).unwrap_err().to_string(), "Причина с сайта");
        assert!(!s.is_lost());
        assert!(s.needs_reload() && s.post().is_none());
        let (retry, req) = s.next_comments_request().unwrap();
        assert_eq!(req.page, 1);
        assert!(s.apply_comments(retry, Err("сеть")).is_err());
        assert!(s.post().is_none());
        let (retry, _) = s.next_comments_request().unwrap();
        s.apply_comments::<()>(retry, Ok(CommentPage::default())).unwrap();
        assert_eq!(s.post().unwrap().1.0.text.plain_text(), "текст");
    }

    #[test]
    fn reply_to_page_three_can_post_after_page_one_reread() {
        let mut s = section();
        load_roots(&mut s, 2, &[3, 4], true);
        load_roots(&mut s, 3, &[5, 6], false);
        s.set_reply_to(s.thread().get(5).cloned());
        s.form_mut(None).unwrap().text = Doc::from_plain("ответ");
        let (ticket, _) = s.post().unwrap();
        let error = Error::Rejected {
            status: 422u16.try_into().unwrap(),
            message: "Исправьте текст".into(),
        };
        assert!(s.posted(ticket, Err(error)).is_err());
        load_roots(&mut s, 1, &[1, 2], true);
        assert!(s.thread().get(5).is_none());
        s.form_mut(None).unwrap().text = Doc::from_plain("исправлено");
        let (ticket, post) = s.post().unwrap();
        assert_eq!(post.0.reply_to.unwrap().id, 5);
        let mut saved = comment(7);
        saved.parent_comment = Some(5);
        s.posted(ticket, Ok(saved)).unwrap();
        assert!(s.thread().rows(1).iter().all(|r| r.comment.id != 7));
        load_roots(&mut s, 2, &[3, 4], true);
        load_roots(&mut s, 3, &[5, 6], false);
        assert!(s.thread().rows(1).iter().any(|r| r.comment.id == 7 && r.depth == 1));
    }

    #[test]
    fn client_refusals_leave_post_unlocked_after_reread() {
        for error in [
            Error::Forbidden,
            Error::Unauthorized,
            Error::Http {
                status: 409u16.try_into().unwrap(),
                body: String::new(),
            },
        ] {
            let mut s = section();
            s.form_mut(None).unwrap().text = Doc::from_plain("текст");
            let (ticket, _) = s.post().unwrap();
            assert!(s.posted(ticket, Err(error)).is_err());
            assert!(!s.is_lost() && s.post().is_none());
            let (read, req) = s.next_comments_request().unwrap();
            assert_eq!(req.page, 1);
            s.apply_comments::<()>(read, Ok(CommentPage::default())).unwrap();
            assert!(s.post().is_some());
        }
    }

    #[test]
    fn undecodable_post_locks_even_after_reload() {
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        let (ticket, _) = s.post().unwrap();
        let error = Error::Decode {
            context: "comments".into(),
            source: serde_json::from_slice::<Comment>(b"").unwrap_err(),
        };
        assert!(s.posted(ticket, Err(error)).is_err());
        assert!(s.is_lost() && !s.is_sending());
        let (read, _) = s.next_comments_request().unwrap();
        s.apply_comments::<()>(read, Ok(CommentPage::default())).unwrap();
        assert!(s.post().is_none());
        assert_eq!(s.composer().form.text.plain_text(), "текст");
        s.retry_anyway();
        assert!(s.post().is_some());
    }

    #[test]
    fn post_server_errors_allow_only_explicit_retry() {
        for error in [
            Error::Http {
                status: 500u16.try_into().unwrap(),
                body: String::new(),
            },
            Error::ServiceDown {
                status: 502u16.try_into().unwrap(),
            },
        ] {
            let mut s = section();
            s.form_mut(None).unwrap().text = Doc::from_plain("текст");
            let (ticket, _) = s.post().unwrap();
            assert!(s.posted(ticket, Err(error)).is_err());
            assert!(s.is_lost() && s.post().is_none());
            let (read, _) = s.next_comments_request().unwrap();
            s.retry_anyway();
            assert!(!s.is_lost() && s.needs_reload() && s.post().is_none());
            s.apply_comments::<()>(read, Ok(CommentPage::default())).unwrap();
            assert_eq!(s.post().unwrap().1.0.text.plain_text(), "текст");
        }
    }

    #[test]
    fn explicit_post_retry_preserves_unrelated_reload() {
        let mut s = section();
        let (vote, _) = s.vote(1, Vote::Up).unwrap();
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        let (post, _) = s.post().unwrap();
        assert!(s.finish(vote, Err(Error::Forbidden)).is_err());
        s.posted(post, Ok(comment(0))).unwrap();
        s.retry_anyway();
        assert!(!s.is_lost() && s.needs_reload() && s.post().is_none());
    }

    #[tokio::test]
    async fn post_timeout_requires_explicit_retry() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/comments"))
            .respond_with(ResponseTemplate::new(201).set_delay(Duration::from_secs(5)))
            .expect(1)
            .mount(&server)
            .await;
        let client =
            Client::new_with_timeout(config(format!("{}/api", server.uri())), Duration::from_millis(250)).unwrap();
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        let (ticket, post) = s.post().unwrap();
        let result = post.run(&client).await;
        assert!(matches!(&result, Err(Error::Network(e)) if e.is_timeout() && !e.is_connect()));
        assert!(s.posted(ticket, result).is_err());
        assert!(s.is_lost() && s.post().is_none());
        s.retry_anyway();
        assert!(s.needs_reload() && s.post().is_none());
        let (read, _) = s.next_comments_request().unwrap();
        s.apply_comments::<()>(read, Ok(CommentPage::default())).unwrap();
        assert!(s.post().is_some());
    }

    #[tokio::test]
    async fn post_connect_failure_allows_retry_after_reread() {
        let client = Client::new(config("http://127.0.0.1:0/api".into())).unwrap();
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        let (ticket, post) = s.post().unwrap();
        let result = post.run(&client).await;
        assert!(matches!(&result, Err(Error::Network(e)) if e.is_connect()));
        assert!(s.posted(ticket, result).is_err());
        assert!(!s.is_lost() && s.needs_reload());
        let (read, _) = s.next_comments_request().unwrap();
        s.apply_comments::<()>(read, Ok(CommentPage::default())).unwrap();
        assert!(s.post().is_some());
    }

    #[test]
    fn zero_post_id_locks_form() {
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        let (ticket, _) = s.post().unwrap();
        s.posted(ticket, Ok(comment(0))).unwrap();
        assert!(s.needs_reload() && s.is_lost());
        assert!(s.thread().get(0).is_none());
    }

    #[test]
    fn foreign_tickets_change_nothing() {
        let mut s = section();
        let mut other = section();
        let (own, _) = s.delete(1, 7).unwrap();
        let (foreign, _) = other.delete(1, 7).unwrap();
        s.finish(foreign, Err(Error::Forbidden)).unwrap();
        assert!(s.is_busy(1) && !s.needs_reload());
        s.finish(own, Ok(None)).unwrap();
        assert!(s.thread().get(1).is_none());
    }

    #[test]
    fn matching_odd_reply_releases_only_its_record() {
        let mut s = section();
        s.edit(1, 7, NOW).unwrap();
        let (ticket, _) = s.save_edit(1, 7, NOW).unwrap();
        let (_other, _) = s.delete(2, 7).unwrap();
        let mut wrong = comment(2);
        wrong.comment = "не та запись".into();
        s.finish(ticket, Ok(Some(wrong))).unwrap();
        assert!(!s.is_busy(1) && s.is_busy(2) && s.needs_reload());
        assert_eq!(s.thread().get(2).unwrap().text().plain_text(), "текст");
        assert!(s.next_comments_request().is_none());
    }

    #[test]
    fn one_action_per_comment() {
        let mut s = section();
        s.vote(1, Vote::Up).unwrap();
        assert!(s.delete(1, 7).is_none() && s.vote(1, Vote::Down).is_none());
        assert!(s.delete(2, 7).is_some());
    }

    #[test]
    fn clone_drops_in_flight_operations() {
        let mut s = section();
        let (get, _) = s.start_subscription().unwrap();
        s.subscription_loaded(get, Ok(Some(CommentNotify::default()))).unwrap();
        let (toggle, _) = s.toggle_subscription().unwrap();
        let (vote, _) = s.vote(1, Vote::Up).unwrap();
        s.edit(2, 7, NOW).unwrap();
        let (upload, _) = s.start_upload(Some(2), vec![("a.png".into(), vec![1])]).unwrap();
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        let (post, _) = s.post().unwrap();
        let mut copy = s.clone();
        copy.finish(vote, Err(Error::Forbidden)).unwrap();
        copy.posted(post, Ok(comment(3))).unwrap();
        copy.uploaded(upload, Ok(vec![image("чужая")])).unwrap();
        copy.subscription_loaded(toggle, Err(Error::Forbidden)).unwrap();
        assert!(!copy.is_busy(1) && !copy.is_sending());
        assert_eq!(copy.thread().get(1).unwrap().votes.up, 3);
        assert!(copy.thread().get(3).is_none());
        assert!(!copy.is_uploading(Some(2)));
        assert!(copy.form_mut(Some(2)).unwrap().images.is_empty());
        assert!(copy.needs_reload() && copy.post().is_none() && copy.vote(1, Vote::Down).is_none());
        let (read, req) = copy.next_comments_request().unwrap();
        assert_eq!(req.page, 1);
        copy.apply_comments::<()>(
            read,
            Ok(CommentPage {
                roots: vec![comment(1)],
                ..Default::default()
            }),
        )
        .unwrap();
        assert!(copy.vote(1, Vote::Down).is_some());
        assert!(copy.is_lost() && copy.post().is_none());
        copy.retry_anyway();
        assert!(copy.post().is_some());
        assert!(s.is_sending() && s.is_busy(1));
    }

    #[test]
    fn clone_requires_reload_for_each_in_flight_write() {
        let mut s = section();
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        let mut posting = s.clone();
        let mut reporting = s.clone();
        posting.post().unwrap();
        reporting.report(1, &reason(), "причина".into()).unwrap();
        s.vote(1, Vote::Up).unwrap();
        for original in [posting, reporting, s] {
            let mut copy = original.clone();
            assert!(copy.post().is_none() && copy.vote(1, Vote::Up).is_none());
            assert_eq!(copy.next_comments_request().unwrap().1.page, 1);
        }
    }

    #[test]
    fn successful_vote_keeps_counts_and_allows_second_vote() {
        let mut s = section();
        let (ticket, _) = s.vote(1, Vote::Up).unwrap();
        s.finish(ticket, Ok(None)).unwrap();
        assert!(!s.needs_reload());
        let votes = &s.thread().get(1).unwrap().votes;
        assert_eq!((votes.up, votes.user), (4, Some(Vote::Up)));
        assert!(s.vote(1, Vote::Down).is_some());
    }

    #[test]
    fn failed_vote_rolls_back() {
        let mut s = section();
        let (ticket, _) = s.vote(1, Vote::Up).unwrap();
        assert_eq!(s.thread().get(1).unwrap().votes.up, 4);
        assert!(s.finish(ticket, Err(Error::Forbidden)).is_err());
        let v = &s.thread().get(1).unwrap().votes;
        assert_eq!((v.up, v.down, v.user), (3, 1, None));
        assert!(s.needs_reload() && s.vote(1, Vote::Down).is_none());
    }

    #[test]
    fn sort_change_waits_for_vote_before_loading_fresh_counts() {
        let mut s = section();
        let (vote, _) = s.vote(1, Vote::Down).unwrap();
        s.set_sort(CommentSort::Popular);
        assert!(s.next_comments_request().is_none() && s.start_sticky().is_none());
        assert!(s.finish(vote, Err(Error::Forbidden)).is_err());
        let (read, req) = s.next_comments_request().unwrap();
        assert_eq!((req.sort, req.page), (CommentSort::Popular, 1));
        let mut fresh = comment(1);
        fresh.votes.up = 15;
        s.apply_comments::<()>(
            read,
            Ok(CommentPage {
                roots: vec![fresh],
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(s.thread().get(1).unwrap().votes.up, 15);
        assert!(!s.needs_reload());
    }

    #[tokio::test]
    async fn delete_maps_not_found_and_ignores_older_pages() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/comments/1"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        let client = Client::new(config(format!("{}/api", server.uri()))).unwrap();
        let mut s = section();
        let (old, _) = s.next_comments_request().unwrap();
        let (sticky, _) = s.start_sticky().unwrap();
        let (delete, step) = s.delete(1, 7).unwrap();
        assert!(s.delete(1, 7).is_none() && s.thread().get(1).is_some());
        s.finish(delete, step.run(&client).await).unwrap();
        s.apply_comments::<()>(
            old,
            Ok(CommentPage {
                roots: vec![comment(1)],
                ..Default::default()
            }),
        )
        .unwrap();
        s.sticky_loaded(sticky, Ok(vec![comment(1)]));
        assert!(s.thread().get(1).is_none());
        let (fresh, req) = s.next_comments_request().unwrap();
        assert_eq!(req.page, 1);
        s.apply_comments::<()>(
            fresh,
            Ok(CommentPage {
                roots: vec![comment(1)],
                ..Default::default()
            }),
        )
        .unwrap();
        assert!(s.thread().get(1).is_some());
    }

    #[test]
    fn root_delete_rereads_shifted_page_boundary() {
        let mut s = section();
        load_roots(&mut s, 2, &[3, 4], true);
        let (delete, _) = s.delete(2, 7).unwrap();
        s.finish(delete, Ok(None)).unwrap();
        load_roots(&mut s, 2, &[4, 5], true);
        load_roots(&mut s, 3, &[6], false);
        let ids: Vec<_> = s.thread().rows(1).iter().map(|r| r.comment.id).collect();
        assert_eq!(ids, [1, 3, 4, 5, 6]);
        assert!(s.next_comments_request().is_none());
    }

    #[test]
    fn id_only_edit_keeps_comment_until_reread() {
        let mut s = section();
        s.edit(1, 7, NOW).unwrap().text = Doc::from_plain("правка");
        let (save, _) = s.save_edit(1, 7, NOW).unwrap();
        let id_only = serde_json::from_value(json!({"id": 1})).unwrap();
        s.finish(save, Ok(Some(id_only))).unwrap();
        assert_eq!(s.thread().get(1).unwrap().text().plain_text(), "текст");
        assert!(s.needs_reload() && s.save_edit(1, 7, NOW).is_none());
        load_roots(&mut s, 1, &[1, 2], true);
        assert!(!s.needs_reload());
    }

    #[test]
    fn edit_replaces_saved_comment_and_keeps_later_input() {
        let mut s = section();
        let (pin, _) = s.start_sticky().unwrap();
        let mut pinned = comment(1);
        pinned.attachments = Some(vec![image("старая")]);
        s.sticky_loaded(pin, Ok(vec![pinned]));
        let form = s.edit(1, 7, NOW).unwrap();
        assert_eq!(form.text.plain_text(), "текст");
        assert_eq!(form.images, [image("старая")]);
        form.text = Doc::from_plain("правка");
        let (save, _) = s.save_edit(1, 7, NOW).unwrap();
        assert!(s.save_edit(1, 7, NOW).is_none());
        s.form_mut(Some(1)).unwrap().text = Doc::from_plain("следующая");
        let mut saved: Comment = serde_json::from_value(json!({"id": 1, "comment": "<p>правка</p>"})).unwrap();
        saved.updated_at = Some("2024-09-10T06:00:00Z".into());
        s.finish(save, Ok(Some(saved))).unwrap();
        assert_eq!(s.thread().rows(2)[0].text.plain_text(), "правка");
        let votes = &s.thread().get(1).unwrap().votes;
        assert_eq!((votes.up, votes.down), (3, 1));
        assert_eq!(
            s.thread().get(1).unwrap().updated_at.as_deref(),
            Some("2024-09-10T06:00:00Z")
        );
        assert_eq!(
            s.thread().get(1).unwrap().attachments.as_deref().unwrap(),
            [image("старая")]
        );
        assert_eq!(s.form_mut(Some(1)).unwrap().text.plain_text(), "следующая");
    }

    #[test]
    fn edit_requires_explicit_replacement_of_unavailable_media() {
        let mut s = section();
        let mut original = comment(3);
        original.comment = r#"<p>подпись</p><img src="https://example.org/preview.jpg">"#.into();
        s.thread.insert_posted(original);
        let form = s.edit(3, 7, NOW).unwrap();
        assert!(form.has_unavailable_media());
        assert!(s.save_edit(3, 7, NOW).is_none());
        let form = s.form_mut(Some(3)).unwrap();
        let mut upload = image("файл");
        upload.preview_url = Some("https://example.org/preview.jpg".into());
        form.images.push(upload);
        assert!(!form.has_unavailable_media());
        assert!(s.save_edit(3, 7, NOW).is_some());
    }

    #[test]
    fn stale_upload_does_not_attach_to_another_editor() {
        let mut s = section();
        s.edit(1, 7, NOW).unwrap();
        let (old, _) = s.start_upload(Some(1), vec![("a.png".into(), vec![1])]).unwrap();
        assert!(s.edit(2, 7, NOW).is_none());
        assert!(s.is_uploading(Some(1)) && s.edit(1, 7, NOW).is_some());
        s.close_editor();
        s.edit(2, 7, NOW).unwrap();
        let (fresh, _) = s.start_upload(Some(2), vec![("b.png".into(), vec![2])]).unwrap();
        s.uploaded(old, Ok(vec![image("чужая")])).unwrap();
        assert!(s.is_uploading(Some(2)));
        s.uploaded(fresh, Ok(vec![image("своя")])).unwrap();
        assert_eq!(s.editor().unwrap().1.images, [image("своя")]);
    }

    #[test]
    fn dirty_editor_requires_close_before_switching() {
        let mut s = section();
        s.edit(1, 7, NOW).unwrap().images.push(image("новая"));
        assert!(s.edit(2, 7, NOW).is_none());
        let draft = s.edit(1, 7, NOW).unwrap();
        assert_eq!(draft.images, [image("новая")]);
        draft.images.clear();
        draft.text = Doc::from_plain("черновик");
        assert!(s.edit(2, 7, NOW).is_none());
        assert_eq!(s.editor().unwrap().1.text.plain_text(), "черновик");
        s.close_editor();
        assert!(s.edit(2, 7, NOW).is_some());
    }

    #[test]
    fn slow_device_clock_allows_edit_and_save() {
        let mut s = section();
        assert!(s.edit(1, 7, NOW - 60).is_some());
        assert!(s.save_edit(1, 7, NOW - 60).is_some());
    }

    #[test]
    fn edit_window_and_owner_checked_again_on_save() {
        let mut s = section();
        assert!(!s.can_edit(1, 0, NOW) && !s.can_delete(1, 8));
        assert!(s.delete(1, 8).is_none() && s.edit(1, 8, NOW).is_none());
        assert!(s.edit(1, 7, NOW + 2 * 86400 - 1).is_some());
        assert!(s.save_edit(1, 8, NOW).is_none() && s.save_edit(1, 7, NOW + 2 * 86400).is_none());
        assert!(s.delete(1, 7).is_some());
        let mut unknown = comment(9);
        unknown.created_at = None;
        s.thread.insert_posted(unknown);
        assert!(!s.can_edit(9, 7, NOW));
    }

    #[test]
    fn choice_lists_load_on_demand() {
        let mut s = section();
        assert!(s.start_sticker_packs(false).is_none());
        let (packs, _) = s.start_sticker_packs(true).unwrap();
        let (reasons, _) = s.start_report_reasons().unwrap();
        s.sticker_packs.finish::<Error>(packs, Ok(vec![]));
        s.report_reasons.finish::<Error>(reasons, Ok(vec![reason()]));
        assert!(s.start_sticker_packs(true).is_none() && s.start_report_reasons().is_none());
        assert_eq!(s.report_reasons.get().unwrap()[0].name, "abuse");
    }

    #[test]
    fn report_once_with_site_reason_and_note() {
        let mut s = section();
        assert!(s.report(1, &reason(), String::new()).is_none());
        let (ticket, step) = s.report(1, &reason(), "пояснение".into()).unwrap();
        assert!(matches!(step.write, Write::Report(ref r,ref n) if r == "abuse" && n == "пояснение"));
        assert!(s.report(1, &reason(), "ещё раз".into()).is_none());
        s.finish(ticket, Ok(None)).unwrap();
        assert!(!s.is_busy(1));
    }

    #[test]
    fn subscription_error_requires_reread() {
        let mut s = section();
        assert!(s.toggle_subscription().is_none());
        let (get, req) = s.start_subscription().unwrap();
        assert!(!req.toggle && req.watch == CommentWatch::manga(4));
        s.subscription_loaded(get, Ok(Some(CommentNotify::default()))).unwrap();
        let (toggle, req) = s.toggle_subscription().unwrap();
        assert!(req.toggle && s.toggle_subscription().is_none() && s.start_subscription().is_none());
        assert!(s.subscription_loaded(toggle, Err(Error::Forbidden)).is_err());
        assert!(s.toggle_subscription().is_none());
        let (get, _) = s.start_subscription().unwrap();
        let fresh = CommentNotify {
            notify: true,
            content_id: None,
        };
        s.subscription_loaded(get, Ok(Some(fresh))).unwrap();
        assert_eq!(s.subscription().unwrap().get(), Some(&fresh));
        let (toggle, _) = s.toggle_subscription().unwrap();
        s.subscription_loaded(toggle, Ok(Some(CommentNotify::default())))
            .unwrap();
        assert!(!s.subscription().unwrap().get().unwrap().notify);
    }

    #[test]
    fn empty_toggle_requires_get_for_same_watch() {
        let mut s = CommentSection::new(Target::Episode(12), Some(4));
        let (get, req) = s.start_subscription().unwrap();
        assert_eq!(req.watch, CommentWatch::episode(4, 12));
        s.subscription_loaded(get, Ok(Some(CommentNotify::default()))).unwrap();
        let (toggle, _) = s.toggle_subscription().unwrap();
        s.subscription_loaded(toggle, Ok(None)).unwrap();
        assert!(s.toggle_subscription().is_none());
        let (read, _) = s.start_subscription().unwrap();
        s.subscription_loaded(read, Ok(None)).unwrap();
        let unknown = s.subscription().unwrap();
        assert!(unknown.get().is_none() && unknown.error().is_some());
        assert!(s.toggle_subscription().is_none());
        let (read, req) = s.start_subscription().unwrap();
        assert!(!req.toggle && req.watch == CommentWatch::episode(4, 12));
        let applied = CommentNotify {
            notify: true,
            content_id: Some(12),
        };
        s.subscription_loaded(read, Ok(Some(applied))).unwrap();
        assert_eq!(s.subscription().unwrap().get(), Some(&applied));
        assert!(s.toggle_subscription().is_some());
        for target in [Target::Post(1), Target::Review(1), Target::Collection(1)] {
            assert!(CommentSection::new(target, Some(4)).start_subscription().is_none());
        }
    }

    #[test]
    fn replacing_composer_discards_only_its_old_upload() {
        let mut s = section();
        let files = || vec![("a.png".into(), vec![1])];
        let (old, _) = s.start_upload(None, files()).unwrap();
        s.replace_composer(CommentComposer::default());
        let (new, _) = s.start_upload(None, files()).unwrap();
        s.form_mut(None).unwrap().text = Doc::from_plain("новый текст");
        s.uploaded(old, Ok(vec![image("старая")])).unwrap();
        assert!(s.composer().form.images.is_empty() && s.is_uploading(None));
        s.uploaded(new, Ok(vec![image("новая")])).unwrap();
        assert_eq!(s.composer().form.images, [image("новая")]);
    }

    #[test]
    fn upload_one_at_a_time() {
        let mut s = section();
        let files = || vec![("a.jpg".into(), vec![1, 2])];
        let (ticket, _) = s.start_upload(None, files()).unwrap();
        assert!(s.start_upload(None, files()).is_none());
        s.form_mut(None).unwrap().text = Doc::from_plain("текст");
        assert!(s.post().is_none());
        s.uploaded(Ticket::new(), Err(Error::Forbidden)).unwrap();
        assert!(s.is_uploading(None));
        s.uploaded(ticket, Ok(vec![image("1"), image("2")])).unwrap();
        assert_eq!(s.composer().form.images, [image("1"), image("2")]);
        let (next, _) = s.start_upload(None, files()).unwrap();
        assert!(s.uploaded(next, Err(Error::Forbidden)).is_err());
        assert!(s.post().is_some() && s.start_upload(None, files()).is_none());
    }

    #[test]
    fn stale_sticky_after_sort_leaves_current_read_loading() {
        let mut s = section();
        let (old, _) = s.start_sticky().unwrap();
        s.set_sort(CommentSort::Oldest);
        let (fresh, _) = s.start_sticky().unwrap();
        s.sticky_loaded(old, Ok(vec![comment(1)]));
        assert!(s.sticky().is_loading() && s.thread().is_empty());
        s.sticky_loaded(fresh, Ok(vec![comment(2)]));
        let (page, _) = s.next_comments_request().unwrap();
        s.apply_comments::<()>(
            page,
            Ok(CommentPage {
                roots: vec![comment(2)],
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(s.thread().rows(2).len(), 1);
        assert_eq!(s.thread().sticky[0].id, 2);
    }
}
