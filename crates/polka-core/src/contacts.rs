//! Общение без интерфейса: друзья и заявки, кнопка дружбы в чужом профиле,
//! игнор-лист, диалог с сообщениями.
//!
//! Списки устроены на `Listing`: оболочка берёт запрос, выполняет его и отдаёт ответ
//! с меткой обратно. Действия над записями (принять заявку, удалить из друзей,
//! убрать из игнора) видны другим людям, поэтому они не показываются заранее:
//! запись помечается занятой, пока запрос в пути, и меняется по ответу сервера.
//!
//! Ответ на загрузку и на действие оболочка отдаёт с меткой, которую получила вместе
//! с запросом. Ответ с чужой меткой (прежний экран, прежний запрос) ничего не
//! меняет, а ответ со своей всегда завершает действие: другого ответа на этот
//! запрос не будет, и без этого экран остался бы занятым навсегда.

use std::collections::{HashMap, HashSet, hash_map::Entry};

use libsocial::social::{
    FriendList, Friendship, FriendshipAction, IgnoreEntry, IgnoreSource, MESSAGE_MAX_CHARS, MessageThread,
    ThreadMessage,
};
use libsocial::{Client, Page};

use crate::paging::{Listing, Ticket};

/// Ключ записи дружбы: id записи, у пустой – id пользователя.
fn friendship_key(f: &Friendship) -> u64 {
    f.id.or(f.user.as_ref().map(|u| u.id)).unwrap_or(0)
}

/// Записи, над которыми идёт действие. Второе действие над той же записью не
/// начинается, пока первое не вернулось.
#[derive(Debug)]
struct Busy<A>(HashMap<u64, (Ticket, A)>);

impl<A> Clone for Busy<A> {
    fn clone(&self) -> Self {
        // Ответы на действия оригинала в копию не придут.
        Self::new()
    }
}

impl<A> Busy<A> {
    fn new() -> Self {
        Self(HashMap::new())
    }

    fn begin(&mut self, id: u64, action: A) -> Option<Ticket> {
        if let Entry::Vacant(entry) = self.0.entry(id) {
            let ticket = Ticket::new();
            entry.insert((ticket, action));
            Some(ticket)
        } else {
            None
        }
    }

    fn end(&mut self, ticket: Ticket, id: u64) -> Option<A> {
        self.end_if(ticket, id, |_| true)
    }

    /// Завершает действие над записью, если метка его и оно подходит под условие.
    /// Ответ на чужое действие оставляет запись занятой своим.
    fn end_if(&mut self, ticket: Ticket, id: u64, matches_action: impl FnOnce(&A) -> bool) -> Option<A> {
        if let Entry::Occupied(entry) = self.0.entry(id)
            && entry.get().0 == ticket
            && matches_action(&entry.get().1)
        {
            return Some(entry.remove().1);
        }
        None
    }

    fn contains(&self, id: u64) -> bool {
        self.0.contains_key(&id)
    }
}

// ---------- друзья ----------

/// Запрос страницы друзей или заявок. Выполняет его оболочка через `run`.
#[derive(Debug, Clone)]
pub struct FriendsRequest {
    ticket: Ticket,
    pub user_id: u64,
    pub list: FriendList,
    pub text: String,
    pub page: u32,
}

impl FriendsRequest {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub async fn run(&self, client: &Client) -> libsocial::Result<Page<Friendship>> {
        client.friends(self.user_id, self.list, &self.text, self.page).await
    }
}

/// Друзья пользователя или свои входящие и отправленные заявки.
#[derive(Debug, Clone)]
pub struct FriendsList {
    user_id: u64,
    list: FriendList,
    text: String,
    items: Listing<Friendship>,
    /// Действия в пути и вкладка, в которой каждое началось.
    busy: Busy<FriendList>,
    /// Записи, ушедшие из этой вкладки по ответу сервера. Страница, запрошенная до
    /// ответа, их не вернёт, даже после смены поиска.
    removed: HashSet<u64>,
}

impl FriendsList {
    pub fn new(user_id: u64, list: FriendList) -> FriendsList {
        FriendsList {
            user_id,
            list,
            text: String::new(),
            items: Listing::new(),
            busy: Busy::new(),
            removed: HashSet::new(),
        }
    }

    pub fn list(&self) -> FriendList {
        self.list
    }

    /// Другая вкладка. Ушедшие из прежней записи здесь бывают законно: принятая заявка
    /// становится другом с тем же id записи.
    pub fn set_list(&mut self, list: FriendList) {
        if self.list != list {
            self.list = list;
            self.removed.clear();
            self.reload();
        }
    }

    /// Поиск по имени. Сервер ищет от двух символов, короче – весь список.
    pub fn set_text(&mut self, text: &str) {
        let text = text.trim();
        if self.text != text {
            self.text = text.to_string();
            self.reload();
        }
    }

    /// Заново с первой страницы, например после «принять все». Записи, действие
    /// над которыми ещё в пути, остаются занятыми: они могут вернуться с новой
    /// страницей.
    pub fn reload(&mut self) {
        self.items.reset();
    }

    pub fn items(&self) -> &[Friendship] {
        self.items.items()
    }

    pub fn has_next(&self) -> bool {
        self.items.has_next()
    }

    pub fn is_loading(&self) -> bool {
        self.items.is_loading()
    }

    pub fn next_request(&mut self) -> Option<FriendsRequest> {
        let (ticket, page) = self.items.start()?;
        Some(FriendsRequest {
            ticket,
            user_id: self.user_id,
            list: self.list,
            text: self.text.clone(),
            page,
        })
    }

    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<Friendship>, E>) -> Result<&[Friendship], E> {
        let filtered = result.map(|mut page| {
            page.items
                .retain(|f| !f.id.is_some_and(|id| self.removed.contains(&id)));
            page
        });
        self.items.apply(ticket, filtered, friendship_key)
    }

    /// Над записью идёт действие: кнопки надо погасить.
    pub fn is_busy(&self, entry_id: u64) -> bool {
        self.busy.contains(entry_id)
    }

    /// Начинает действие над записью (`accept_friend`, `decline_friend`,
    /// `remove_friend` по `Friendship::id`): метка для `done` или `failed`. `None`,
    /// если записи нет или над ней уже что-то идёт.
    pub fn begin(&mut self, entry_id: u64) -> Option<Ticket> {
        self.items.find(|f| f.id == Some(entry_id))?;
        self.busy.begin(entry_id, self.list)
    }

    /// Действие прошло: заявка принята или отклонена, друг удалён. Запись уходит
    /// только из той вкладки, в которой началось действие, если она ещё открыта.
    pub fn done(&mut self, ticket: Ticket, entry_id: u64) {
        if self.busy.end(ticket, entry_id) == Some(self.list) {
            self.removed.insert(entry_id);
            self.items.remove(|f| f.id == Some(entry_id));
        }
    }

    /// Действие не прошло: запись остаётся, кнопки снова доступны.
    pub fn failed(&mut self, ticket: Ticket, entry_id: u64) {
        self.busy.end(ticket, entry_id);
    }
}

/// Что сделать по нажатию кнопки дружбы. Выполняет оболочка через `run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FriendStep {
    Request { user_id: u64 },
    Accept { entry_id: u64 },
    Revoke { entry_id: u64 },
    Remove { entry_id: u64 },
}

impl FriendStep {
    /// Новое состояние дружбы. `None` – запрос прошёл, но записи в ответе нет: тогда
    /// `FriendButton::finish` попросит перечитать состояние.
    pub async fn run(self, client: &Client) -> libsocial::Result<Option<Friendship>> {
        match self {
            FriendStep::Request { user_id } => client.friend_request(user_id).await,
            FriendStep::Accept { entry_id } => client.accept_friend(entry_id).await,
            FriendStep::Revoke { entry_id } => client.decline_friend(entry_id).await,
            FriendStep::Remove { entry_id } => {
                client.remove_friend(entry_id).await?;
                // Дружбы больше нет: пустая запись со сброшенными флагами.
                Ok(Some(Friendship::default()))
            }
        }
    }
}

/// Кнопка дружбы в чужом профиле.
#[derive(Debug)]
pub struct FriendButton {
    user_id: u64,
    /// `None` – состояние не загружено или его надо перечитать (`friendship_with`).
    state: Option<Friendship>,
    /// Метка загрузки состояния, пока она в пути.
    loading: Option<Ticket>,
    /// Метка нажатия, пока оно в пути.
    pending: Option<Ticket>,
}

impl Clone for FriendButton {
    // Копия ответа на запрос оригинала не дождётся, поэтому запросов в пути у неё нет.
    fn clone(&self) -> Self {
        Self {
            user_id: self.user_id,
            state: self.state.clone(),
            loading: None,
            pending: None,
        }
    }
}

impl FriendButton {
    pub fn new(user_id: u64) -> FriendButton {
        FriendButton {
            user_id,
            state: None,
            loading: None,
            pending: None,
        }
    }

    /// Пора загрузить состояние (`Client::friendship_with`): его нет, и ни загрузка,
    /// ни нажатие не в пути. Ответ отдают в `loaded` или `load_failed` с выданной
    /// меткой. После ошибки загрузка начнётся снова, поэтому её зовут по действию
    /// пользователя (открыл профиль, нажал «Повторить»), а не на каждой отрисовке.
    pub fn start_load(&mut self) -> Option<Ticket> {
        if self.state.is_some() || self.is_pending() {
            return None;
        }
        self.loading = Some(Ticket::new());
        self.loading
    }

    pub fn loaded(&mut self, ticket: Ticket, friendship: Friendship) {
        if self.loading == Some(ticket) {
            self.loading = None;
            self.state = Some(friendship);
        }
    }

    pub fn load_failed(&mut self, ticket: Ticket) {
        if self.loading == Some(ticket) {
            self.loading = None;
        }
    }

    pub fn state(&self) -> Option<&Friendship> {
        self.state.as_ref()
    }

    /// Загрузка или нажатие в пути: кнопку показать ждущей.
    pub fn is_pending(&self) -> bool {
        self.loading.is_some() || self.pending.is_some()
    }

    /// Что предлагает кнопка. `None`, пока состояние не известно или запрос в пути.
    pub fn action(&self) -> Option<FriendshipAction> {
        if self.pending.is_some() {
            return None;
        }
        Some(self.state.as_ref()?.status.available_action())
    }

    /// Нажатие: метка и запрос для оболочки, если кнопка доступна. Ответ отдают в
    /// `finish` с этой меткой.
    pub fn press(&mut self) -> Option<(Ticket, FriendStep)> {
        let action = self.action()?;
        let entry = self.state.as_ref().and_then(|f| f.id);
        let step = match action {
            FriendshipAction::Request => FriendStep::Request { user_id: self.user_id },
            FriendshipAction::Accept => FriendStep::Accept { entry_id: entry? },
            FriendshipAction::Revoke => FriendStep::Revoke { entry_id: entry? },
            FriendshipAction::Remove => FriendStep::Remove { entry_id: entry? },
        };
        let ticket = Ticket::new();
        self.pending = Some(ticket);
        Some((ticket, step))
    }

    /// Ответ на нажатие. Без записи в ответе состояние надо перечитать
    /// (`start_load`), при ошибке остаётся прежним. Ответ с чужой меткой ничего не
    /// меняет.
    pub fn finish<E>(&mut self, ticket: Ticket, result: Result<Option<Friendship>, E>) -> Result<(), E> {
        if self.pending != Some(ticket) {
            return Ok(());
        }
        self.pending = None;
        self.state = result?;
        Ok(())
    }
}

// ---------- игнор ----------

/// Запрос страницы игнор-листа. Выполняет его оболочка через `run`.
#[derive(Debug, Clone)]
pub struct IgnoreRequest {
    ticket: Ticket,
    pub source: IgnoreSource,
    pub text: String,
    pub page: u32,
}

impl IgnoreRequest {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub async fn run(&self, client: &Client) -> libsocial::Result<Page<IgnoreEntry>> {
        client.ignore_list(self.source, &self.text, self.page).await
    }
}

/// Игнор-лист: свой или от имени команды или автора.
#[derive(Debug, Clone)]
pub struct IgnoreList {
    source: IgnoreSource,
    text: String,
    items: Listing<IgnoreEntry>,
    busy: Busy<()>,
    /// Записи, убранные из игнора по ответу сервера. Страница, запрошенная до
    /// ответа, их не вернёт, даже после смены поиска.
    removed: HashSet<u64>,
}

impl IgnoreList {
    pub fn new(source: IgnoreSource) -> IgnoreList {
        IgnoreList {
            source,
            text: String::new(),
            items: Listing::new(),
            busy: Busy::new(),
            removed: HashSet::new(),
        }
    }

    pub fn source(&self) -> IgnoreSource {
        self.source
    }

    /// Поиск по нику или id пользователя.
    pub fn set_text(&mut self, text: &str) {
        let text = text.trim();
        if self.text != text {
            self.text = text.to_string();
            self.reload();
        }
    }

    /// Заново с первой страницы, например после добавления (`ignore_add`): сервер не
    /// отдаёт новую запись в ответе. Занятые записи остаются занятыми.
    pub fn reload(&mut self) {
        self.items.reset();
    }

    pub fn items(&self) -> &[IgnoreEntry] {
        self.items.items()
    }

    pub fn has_next(&self) -> bool {
        self.items.has_next()
    }

    pub fn is_loading(&self) -> bool {
        self.items.is_loading()
    }

    pub fn next_request(&mut self) -> Option<IgnoreRequest> {
        let (ticket, page) = self.items.start()?;
        Some(IgnoreRequest {
            ticket,
            source: self.source,
            text: self.text.clone(),
            page,
        })
    }

    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<IgnoreEntry>, E>) -> Result<&[IgnoreEntry], E> {
        let filtered = result.map(|mut page| {
            page.items.retain(|e| !self.removed.contains(&e.id));
            page
        });
        self.items.apply(ticket, filtered, |e| e.id)
    }

    pub fn is_busy(&self, entry_id: u64) -> bool {
        self.busy.contains(entry_id)
    }

    /// Начинает действие над записью (`ignore_remove` или `ignore_update`): метка для
    /// `removed`, `comment_saved` или `failed`. `None`, если записи нет или над ней
    /// уже что-то идёт.
    pub fn begin(&mut self, entry_id: u64) -> Option<Ticket> {
        self.items.find(|e| e.id == entry_id)?;
        self.busy.begin(entry_id, ())
    }

    /// Запись убрана из игнора.
    pub fn removed(&mut self, ticket: Ticket, entry_id: u64) {
        if self.busy.end(ticket, entry_id).is_some() {
            self.removed.insert(entry_id);
            self.items.remove(|e| e.id == entry_id);
        }
    }

    /// Комментарий записи изменён.
    pub fn comment_saved(&mut self, ticket: Ticket, entry_id: u64, comment: &str) {
        if self.busy.end(ticket, entry_id).is_some()
            && let Some(e) = self.items.find_mut(|e| e.id == entry_id)
        {
            e.comment = Some(comment.to_string()).filter(|c| !c.is_empty());
        }
    }

    /// Действие не прошло: запись остаётся как была.
    pub fn failed(&mut self, ticket: Ticket, entry_id: u64) {
        self.busy.end(ticket, entry_id);
    }
}

// ---------- диалог ----------

/// Запрос страницы сообщений. Выполняет его оболочка через `run`.
#[derive(Debug, Clone)]
pub struct MessagesRequest {
    ticket: Ticket,
    pub thread_id: u64,
    pub page: u32,
}

impl MessagesRequest {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub async fn run(&self, client: &Client) -> libsocial::Result<Page<ThreadMessage>> {
        client.thread_messages(self.thread_id, self.page).await
    }
}

/// Шаг отправки. Выполняет его оболочка: создаёт диалог
/// (`Client::create_message_thread`, ответ в `Conversation::thread_created`) или
/// отправляет сообщение (`Client::send_thread_message`, ответ в `sent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendStep {
    CreateThread { user_id: u64 },
    Message { thread_id: u64, text: String },
}

/// Сообщение в диалоге для показа.
#[derive(Debug, Clone)]
pub struct MessageRow<'a> {
    pub message: &'a ThreadMessage,
    /// Моё сообщение: его можно править и удалять.
    pub mine: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MessageAction {
    Edit,
    Delete,
}

/// Диалог с одним человеком. Сервер отдаёт сообщения новыми сверху, список хранит
/// их так же, а `rows` показывает от старых к новым.
#[derive(Debug)]
pub struct Conversation {
    me: u64,
    partner: u64,
    /// `None` – диалога ещё нет: он создаётся при первой отправке, как на сайте.
    thread: Option<MessageThread>,
    messages: Listing<ThreadMessage>,
    /// Черновик в поле ввода.
    pub draft: String,
    /// Черновик в том виде, в каком ушёл на отправку, без обрезки пробелов: по нему
    /// видно, правили ли поле за время отправки, даже если добавили только пробел.
    sending: Option<String>,
    /// Метка выданного шага отправки. Пока он не вернулся, следующий не выдаётся.
    send_ticket: Option<Ticket>,
    /// Правка или удаление своих сообщений в пути.
    busy: Busy<MessageAction>,
}

impl Clone for Conversation {
    // Копия ответов на запросы оригинала не дождётся, поэтому отправки и действий в
    // пути у неё нет.
    fn clone(&self) -> Self {
        Self {
            me: self.me,
            partner: self.partner,
            thread: self.thread.clone(),
            messages: self.messages.clone(),
            draft: self.draft.clone(),
            sending: None,
            send_ticket: None,
            busy: Busy::new(),
        }
    }
}

impl Conversation {
    /// `thread` – ответ `Client::find_message_thread` (или диалог из списка),
    /// `partner` – собеседник.
    pub fn new(me: u64, partner: u64, thread: Option<MessageThread>) -> Conversation {
        Conversation {
            me,
            partner,
            thread,
            messages: Listing::new(),
            draft: String::new(),
            sending: None,
            send_ticket: None,
            busy: Busy::new(),
        }
    }

    pub fn thread(&self) -> Option<&MessageThread> {
        self.thread.as_ref()
    }

    pub fn partner(&self) -> u64 {
        self.partner
    }

    /// В архивный диалог писать нельзя.
    pub fn can_write(&self) -> bool {
        !self.thread.as_ref().is_some_and(|t| t.is_archived)
    }

    pub fn messages(&self) -> &[ThreadMessage] {
        self.messages.items()
    }

    /// Сообщения от старых к новым.
    pub fn rows(&self) -> Vec<MessageRow<'_>> {
        self.messages
            .items()
            .iter()
            .rev()
            .map(|m| MessageRow {
                message: m,
                mine: m.user.as_ref().is_some_and(|u| u.id == self.me),
            })
            .collect()
    }

    /// Есть сообщения старее загруженных. До первой страницы это неизвестно: `false`.
    pub fn has_older(&self) -> bool {
        self.thread.is_some() && self.messages.started() && self.messages.has_next()
    }

    pub fn is_loading(&self) -> bool {
        self.messages.is_loading()
    }

    /// Следующая страница, то есть более старые сообщения. Первая страница ещё и
    /// обнуляет непрочитанное на сервере: после неё зовите `Inbox::note_thread_read`.
    pub fn next_request(&mut self) -> Option<MessagesRequest> {
        let thread_id = self.thread.as_ref()?.id;
        let (ticket, page) = self.messages.start()?;
        Some(MessagesRequest {
            ticket,
            thread_id,
            page,
        })
    }

    /// Страница более старых сообщений. Они встают на место по id: после свежей
    /// первой страницы страницы на сервере сдвинулись.
    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<ThreadMessage>, E>) -> Result<(), E> {
        self.messages.apply_ordered(ticket, result, |m| m.id)
    }

    /// Запрос свежей первой страницы, например когда опрос `Inbox` сообщил о новых
    /// сообщениях в этом диалоге. Ответ отдают в `apply_fresh`: новые сообщения
    /// встают на место по id, уже виденные (и удалённые или исправленные здесь) не
    /// трогаются. Если новых пришло больше страницы, между ними и загруженными могла
    /// остаться дыра: тогда диалог листается заново со свежей страницы. Первая
    /// страница обнуляет непрочитанное на сервере, поэтому и после неё оболочка
    /// зовёт `Inbox::note_thread_read`.
    pub fn fresh_request(&self) -> Option<MessagesRequest> {
        Some(MessagesRequest {
            ticket: self.messages.fresh_ticket(),
            thread_id: self.thread.as_ref()?.id,
            page: 1,
        })
    }

    pub fn apply_fresh<E>(&mut self, ticket: Ticket, result: Result<Page<ThreadMessage>, E>) -> Result<(), E> {
        self.messages.merge_fresh(ticket, result, |m| m.id)
    }

    /// Идёт отправка.
    pub fn is_sending(&self) -> bool {
        self.sending.is_some()
    }

    /// Текст черновика годится для отправки: не пустой и не длиннее, чем принимает
    /// сайт.
    pub fn draft_is_valid(&self) -> bool {
        let text = self.draft.trim();
        !text.is_empty() && text.chars().count() <= MESSAGE_MAX_CHARS
    }

    /// Отправить черновик. Если диалога ещё нет, первым шагом он создаётся, вторым
    /// уходит сообщение: после `thread_created` зовите `next_send` снова. Шаг
    /// выдаётся с меткой, ответ отдают с ней же. `None`, если отправлять нечего,
    /// нельзя или отправка уже идёт.
    pub fn send(&mut self) -> Option<(Ticket, SendStep)> {
        if self.sending.is_some() || !self.can_write() || !self.draft_is_valid() {
            return None;
        }
        self.sending = Some(self.draft.clone());
        self.next_send()
    }

    /// Следующий шаг начатой отправки. Пока выданный шаг не вернулся, второй раз он
    /// не выдаётся: иначе диалог создался бы дважды или сообщение ушло бы дважды.
    pub fn next_send(&mut self) -> Option<(Ticket, SendStep)> {
        if self.send_ticket.is_some() {
            return None;
        }
        let draft = self.sending.as_ref()?;
        let ticket = Ticket::new();
        self.send_ticket = Some(ticket);
        Some((
            ticket,
            match &self.thread {
                None => SendStep::CreateThread { user_id: self.partner },
                Some(t) => SendStep::Message {
                    thread_id: t.id,
                    text: draft.trim().to_string(),
                },
            },
        ))
    }

    /// Диалог создан. Если он создан ради отправки, следующий шаг – `next_send`.
    /// Если сервер вернул архивный диалог, писать в него нельзя: отправка
    /// прекращается, черновик остаётся. Так же кончается отправка, если сервер
    /// вернул диалог с другим собеседником.
    pub fn thread_created(&mut self, ticket: Ticket, thread: MessageThread) {
        if self.send_ticket != Some(ticket) {
            return;
        }
        self.send_ticket = None;
        if self.thread.is_some() || thread.participant.as_ref().is_some_and(|u| u.id != self.partner) {
            // Другого ответа на этот запрос не будет, поэтому отправка кончается, а
            // черновик остаётся для повтора.
            self.sending = None;
            return;
        }
        self.thread = Some(thread);
        self.messages.reset();
        if !self.can_write() {
            self.sending = None;
        }
    }

    /// Сообщение ушло: оно встаёт в диалог по своему id, черновик очищается, если
    /// его не успели поменять за время отправки. Если сервер вернул сообщение из
    /// другого диалога, отправка всё равно прошла, но в список оно не попадает.
    pub fn sent(&mut self, ticket: Ticket, message: ThreadMessage) {
        if self.send_ticket != Some(ticket) {
            return;
        }
        self.send_ticket = None;
        if let Some(text) = self.sending.take()
            && self.draft == text
        {
            self.draft.clear();
        }
        if self
            .thread
            .as_ref()
            .is_some_and(|t| message.thread_id == 0 || message.thread_id == t.id)
        {
            self.messages.insert_new(message, |m| m.id);
        }
    }

    /// Отправка не удалась: черновик остаётся. Если диалог уже создан, повтор
    /// второй раз его не создаст.
    pub fn send_failed(&mut self, ticket: Ticket) {
        if self.send_ticket == Some(ticket) {
            self.send_ticket = None;
            self.sending = None;
        }
    }

    /// Над своим сообщением идёт правка или удаление: кнопки надо погасить.
    pub fn is_busy(&self, id: u64) -> bool {
        self.busy.contains(id)
    }

    fn begin_action(&mut self, id: u64, action: MessageAction) -> Option<Ticket> {
        let message = self.messages.find(|m| m.id == id)?;
        if message.user.as_ref()?.id != self.me {
            return None;
        }
        self.busy.begin(id, action)
    }

    /// Начинает правку своего сообщения: метка для `edited` или `action_failed`.
    /// `None`, если сообщения нет, оно чужое или над ним уже идёт действие: две
    /// правки в пути вернулись бы в любом порядке, и на экране мог остаться старый
    /// текст.
    pub fn begin_edit(&mut self, id: u64) -> Option<Ticket> {
        self.begin_action(id, MessageAction::Edit)
    }

    /// Начинает удаление своего сообщения: метка для `removed` или `action_failed`.
    pub fn begin_delete(&mut self, id: u64) -> Option<Ticket> {
        self.begin_action(id, MessageAction::Delete)
    }

    /// Своё сообщение после правки (`Client::edit_thread_message`). `id` – то
    /// сообщение, которое правили: с него снимается занятость, даже если сервер
    /// вернул запись с другим id, а строку заменяет только запись с тем же id.
    pub fn edited(&mut self, ticket: Ticket, id: u64, message: ThreadMessage) {
        if self.busy.end_if(ticket, id, |a| *a == MessageAction::Edit).is_some() && message.id == id {
            if let Some(m) = self.messages.find_mut(|m| m.id == id) {
                *m = message;
            } else {
                // После разрыва в страницах старая версия ещё придёт с сервера.
                self.messages.insert_new(message, |m| m.id);
            }
        }
    }

    /// Своё сообщение удалено (`Client::delete_thread_messages`). Если удаляли
    /// несколько сразу, оболочка зовёт это для каждого с его меткой.
    pub fn removed(&mut self, ticket: Ticket, id: u64) {
        if self.busy.end_if(ticket, id, |a| *a == MessageAction::Delete).is_some() {
            self.messages.remove_id(id, |m| m.id);
        }
    }

    /// Правка или удаление не прошли: сообщение остаётся как было.
    pub fn action_failed(&mut self, ticket: Ticket, id: u64) {
        self.busy.end(ticket, id);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn page<T: serde::de::DeserializeOwned>(items: Vec<Value>, has_next: bool) -> Page<T> {
        let mut page = Page::empty();
        page.items = items.into_iter().map(|v| serde_json::from_value(v).unwrap()).collect();
        page.has_next = has_next;
        page
    }

    fn entry(id: u64, user: u64) -> Value {
        json!({"id": id, "user": {"id": user, "username": format!("u{user}")},
               "status": {"is_awaiting_confirmation": true}})
    }

    #[test]
    fn friend_requests_leave_list_only_after_server() {
        let mut list = FriendsList::new(1, FriendList::Incoming);
        let req = list.next_request().unwrap();
        assert_eq!((req.user_id, req.list, req.page), (1, FriendList::Incoming, 1));
        list.apply::<()>(req.ticket(), Ok(page(vec![entry(10, 2), entry(11, 3)], false)))
            .unwrap();
        let ticket = list.begin(10).unwrap();
        assert!(list.begin(10).is_none());
        assert!(list.is_busy(10));
        assert!(list.begin(99).is_none());
        list.failed(ticket, 10);
        assert_eq!(list.items().len(), 2);
        let ticket = list.begin(10).unwrap();
        // Поиск сменили, пока запрос в пути: запись вернулась и остаётся занятой.
        list.set_text("u2");
        let req = list.next_request().unwrap();
        assert_eq!(req.text, "u2");
        list.apply::<()>(req.ticket(), Ok(page(vec![entry(10, 2)], false)))
            .unwrap();
        assert!(list.is_busy(10) && list.begin(10).is_none());
        list.done(ticket, 10);
        assert!(list.items().is_empty());
        assert!(!list.is_busy(10));
        list.set_list(FriendList::Outgoing);
        assert!(list.items().is_empty());
    }

    #[test]
    fn friend_button_walks_through_states() {
        let mut b = FriendButton::new(2);
        let load = b.start_load().unwrap();
        assert!(b.start_load().is_none() && b.is_pending());
        b.load_failed(load);
        assert!(b.press().is_none());
        let load = b.start_load().unwrap();
        b.loaded(load, Friendship::default());
        assert!(b.start_load().is_none());
        assert_eq!(b.action(), Some(FriendshipAction::Request));
        let (press, step) = b.press().unwrap();
        assert_eq!(step, FriendStep::Request { user_id: 2 });
        // Пока запрос в пути, кнопка недоступна.
        assert!(b.action().is_none() && b.press().is_none());
        let sent: Friendship = serde_json::from_value(json!({"id": 50, "status": {"is_requested": true}})).unwrap();
        b.finish::<()>(press, Ok(Some(sent))).unwrap();
        let (press, step) = b.press().unwrap();
        assert_eq!(step, FriendStep::Revoke { entry_id: 50 });
        // Ответ без записи: состояние перечитать.
        b.finish::<()>(press, Ok(None)).unwrap();
        let load = b.start_load().unwrap();
        // Лишний ответ без нажатия ничего не меняет.
        b.finish::<()>(press, Ok(Some(Friendship::default()))).unwrap();
        assert!(b.state().is_none());
        let friends: Friendship = serde_json::from_value(json!({"id": 50, "status": {"is_friend": true}})).unwrap();
        b.loaded(load, friends);
        let (press, step) = b.press().unwrap();
        assert_eq!(step, FriendStep::Remove { entry_id: 50 });
        assert!(b.finish::<&str>(press, Err("сеть")).is_err());
        assert_eq!(b.action(), Some(FriendshipAction::Remove));
    }

    #[test]
    fn ignore_list_edits() {
        let mut list = IgnoreList::new(IgnoreSource::User(1));
        let req = list.next_request().unwrap();
        list.apply::<()>(
            req.ticket(),
            Ok(page(
                vec![json!({"id": 5, "user": {"id": 9}}), json!({"id": 6, "comment": "спам"})],
                false,
            )),
        )
        .unwrap();
        let ticket = list.begin(6).unwrap();
        list.comment_saved(ticket, 6, "");
        assert!(list.items()[1].comment.is_none());
        let ticket = list.begin(5).unwrap();
        list.removed(ticket, 5);
        assert_eq!(list.items().len(), 1);
    }

    fn message(id: u64, user: u64) -> Value {
        json!({"id": id, "user": {"id": user}, "body": format!("m{id}"), "thread_id": 7})
    }

    #[test]
    fn new_conversation_creates_thread_on_first_send() {
        let mut c = Conversation::new(1, 2, None);
        assert!(c.next_request().is_none());
        assert!(c.send().is_none());
        c.draft = "  привет ".into();
        let (create, step) = c.send().unwrap();
        assert_eq!(step, SendStep::CreateThread { user_id: 2 });
        assert!(c.send().is_none());
        c.thread_created(create, serde_json::from_value(json!({"id": 7})).unwrap());
        let (send, step) = c.next_send().unwrap();
        assert_eq!(
            step,
            SendStep::Message {
                thread_id: 7,
                text: "привет".into()
            }
        );
        // Сообщение не ушло: повтор не создаёт диалог заново.
        c.send_failed(send);
        assert_eq!(c.draft, "  привет ");
        let (send, step) = c.send().unwrap();
        assert!(matches!(step, SendStep::Message { thread_id: 7, .. }));
        // Отправка прошла, но сообщение из чужого диалога здесь не показываем.
        let mut foreign: ThreadMessage = serde_json::from_value(message(99, 1)).unwrap();
        foreign.thread_id = 8;
        c.sent(send, foreign);
        assert!(!c.is_sending() && c.messages().is_empty());
        assert!(c.draft.is_empty());

        c.draft = "  привет ".into();
        let (send, _) = c.send().unwrap();
        c.draft.push('!');
        c.sent(send, serde_json::from_value(message(100, 1)).unwrap());
        // Черновик поменяли во время отправки: он остаётся.
        assert_eq!(c.draft, "  привет !");
        assert!(c.rows()[0].mine);
        c.draft = "ещё".into();
        let (send, _) = c.send().unwrap();
        c.sent(send, serde_json::from_value(message(101, 1)).unwrap());
        assert!(c.draft.is_empty());
        let ids: Vec<u64> = c.rows().iter().map(|r| r.message.id).collect();
        assert_eq!(ids, [100, 101]);

        c.draft = " ".into();
        assert!(!c.draft_is_valid());
        c.draft = "я".repeat(MESSAGE_MAX_CHARS);
        assert!(c.draft_is_valid());
        c.draft.push('я');
        assert!(!c.draft_is_valid());
    }

    #[test]
    fn conversation_pages_and_fresh_messages() {
        let thread: MessageThread = serde_json::from_value(json!({"id": 7})).unwrap();
        let mut c = Conversation::new(1, 2, Some(thread));
        let fresh_before = c.fresh_request().unwrap();
        let req = c.next_request().unwrap();
        assert_eq!((req.thread_id, req.page), (7, 1));
        c.apply::<()>(req.ticket(), Ok(page(vec![message(3, 2), message(2, 1)], true)))
            .unwrap();
        // Свежая страница поверх загруженной: новые на месте по id, без повторов.
        c.apply_fresh::<()>(
            fresh_before.ticket(),
            Ok(page(vec![message(4, 2), message(3, 2)], false)),
        )
        .unwrap();
        let ids: Vec<u64> = c.rows().iter().map(|r| r.message.id).collect();
        assert_eq!(ids, [2, 3, 4]);
        assert_eq!(c.rows().iter().filter(|r| r.mine).count(), 1);
        let older = c.next_request().unwrap();
        assert_eq!(older.page, 2);
        c.apply::<()>(older.ticket(), Ok(page(vec![message(2, 1), message(1, 1)], false)))
            .unwrap();
        assert_eq!(c.messages().len(), 4);
        assert!(!c.has_older());
        for id in [1, 2] {
            let ticket = c.begin_delete(id).unwrap();
            c.removed(ticket, id);
        }
        assert_eq!(c.messages().len(), 2);
        // Устаревшая свежая страница не возвращает удалённое и не путает порядок.
        c.apply_fresh::<()>(
            fresh_before.ticket(),
            Ok(page(vec![message(5, 2), message(2, 1)], false)),
        )
        .unwrap();
        let ids: Vec<u64> = c.rows().iter().map(|r| r.message.id).collect();
        assert_eq!(ids, [3, 4, 5]);

        let archived: MessageThread = serde_json::from_value(json!({"id": 8, "is_archived": true})).unwrap();
        let mut a = Conversation::new(1, 3, Some(archived));
        a.draft = "x".into();
        assert!(!a.can_write() && a.send().is_none());
    }

    fn thread(partner: u64) -> MessageThread {
        serde_json::from_value(json!({"id": 7, "participant": {"id": partner}})).unwrap()
    }

    fn messages(ids: &[u64], has_next: bool) -> Page<ThreadMessage> {
        page(ids.iter().map(|id| message(*id, 1)).collect(), has_next)
    }

    #[test]
    fn older_page_fills_middle_after_fresh_merge() {
        let mut c = Conversation::new(1, 2, Some(thread(2)));
        let first = c.next_request().unwrap();
        c.apply::<()>(first.ticket(), Ok(messages(&[4, 3], true))).unwrap();
        let older = c.next_request().unwrap();
        let fresh = c.fresh_request().unwrap();
        c.apply_fresh::<()>(fresh.ticket(), Ok(messages(&[8, 7, 4], true)))
            .unwrap();
        c.apply::<()>(older.ticket(), Ok(messages(&[6, 5], true))).unwrap();
        assert_eq!(
            c.messages().iter().map(|m| m.id).collect::<Vec<_>>(),
            [8, 7, 6, 5, 4, 3]
        );
    }

    #[test]
    fn locally_sent_message_does_not_hide_a_gap() {
        let mut c = Conversation::new(1, 2, Some(thread(2)));
        let first = c.next_request().unwrap();
        c.apply::<()>(first.ticket(), Ok(messages(&[4, 3], false))).unwrap();
        c.draft = "m8".into();
        let (send, _) = c.send().unwrap();
        c.sent(send, serde_json::from_value(message(8, 1)).unwrap());
        let fresh = c.fresh_request().unwrap();
        c.apply_fresh::<()>(fresh.ticket(), Ok(messages(&[8, 7], true)))
            .unwrap();
        assert!(c.has_older());
        let older = c.next_request().unwrap();
        assert_eq!(older.page, 2);
        c.apply::<()>(older.ticket(), Ok(messages(&[6, 5], true))).unwrap();
        assert_eq!(c.messages().iter().map(|m| m.id).collect::<Vec<_>>(), [8, 7, 6, 5]);
    }

    #[test]
    fn disjoint_fresh_page_restarts_paging_and_invalidates_pending_page() {
        for loaded in [false, true] {
            let mut c = Conversation::new(1, 2, Some(thread(2)));
            if loaded {
                for ids in [[4, 3], [2, 1]] {
                    let r = c.next_request().unwrap();
                    c.apply::<()>(r.ticket(), Ok(messages(&ids, true))).unwrap();
                }
            }
            let stale = c.next_request().unwrap();
            let fresh = c.fresh_request().unwrap();
            c.apply_fresh::<()>(fresh.ticket(), Ok(messages(&[8, 7], true)))
                .unwrap();
            let older = c.next_request().unwrap();
            assert_eq!(older.page, 2);
            c.apply::<()>(stale.ticket(), Ok(messages(&[1], false))).unwrap();
            assert!(c.is_loading());
            assert_eq!(c.messages().iter().map(|m| m.id).collect::<Vec<_>>(), [8, 7]);
            c.apply::<()>(older.ticket(), Ok(messages(&[6, 5, 4], true))).unwrap();
            assert_eq!(c.messages().last().unwrap().id, 4);
        }
    }

    #[test]
    fn friend_button_ignores_another_profiles_load_and_press() {
        let mut a = FriendButton::new(2);
        let mut b = FriendButton::new(3);
        let la = a.start_load().unwrap();
        let lb = b.start_load().unwrap();
        b.loaded(la, Friendship::default());
        b.load_failed(la);
        assert!(b.state().is_none() && b.is_pending());
        a.loaded(la, Friendship::default());
        b.loaded(lb, Friendship::default());
        let (pa, _) = a.press().unwrap();
        let (pb, _) = b.press().unwrap();
        b.finish::<()>(pa, Ok(None)).unwrap();
        assert!(b.is_pending() && b.state().is_some());
        b.finish::<()>(pb, Ok(None)).unwrap();
        assert!(!b.is_pending() && b.state().is_none());
    }

    #[test]
    fn send_completions_match_conversation_step_and_partner() {
        let mut a = Conversation::new(1, 2, Some(thread(2)));
        let mut b = Conversation::new(1, 3, None);
        a.draft = "a".into();
        b.draft = "b".into();
        let (sa, _) = a.send().unwrap();
        let (cb, _) = b.send().unwrap();
        b.thread_created(Ticket::new(), thread(3));
        assert!(b.thread().is_none() && b.is_sending());
        assert_eq!(b.draft, "b");
        b.thread_created(cb, thread(2));
        assert!(b.thread().is_none() && !b.is_sending());
        assert_eq!(b.draft, "b");
        let (retry, step) = b.send().unwrap();
        assert_eq!(step, SendStep::CreateThread { user_id: 3 });
        b.thread_created(retry, thread(3));
        let (sb, _) = b.next_send().unwrap();
        let msg: ThreadMessage = serde_json::from_value(message(9, 1)).unwrap();
        b.sent(sa, msg.clone());
        b.send_failed(Ticket::new());
        assert!(b.is_sending() && b.messages().is_empty());
        assert_eq!(b.draft, "b");
        b.sent(sb, msg);
        assert!(!b.is_sending() && b.draft.is_empty());
    }

    #[test]
    fn replacement_friends_list_ignores_foreign_actions() {
        let mut a = FriendsList::new(1, FriendList::Incoming);
        let req = a.next_request().unwrap();
        a.apply::<()>(req.ticket(), Ok(page(vec![entry(50, 2)], false)))
            .unwrap();
        let old = a.begin(50).unwrap();
        let mut b = a.clone();
        let own = b.begin(50).unwrap();
        b.failed(old, 50);
        b.done(old, 50);
        assert!(b.is_busy(50));
        assert_eq!(b.items()[0].id, Some(50));
        b.done(own, 50);
        assert!(b.items().is_empty());
        assert!(a.is_busy(50));
    }

    #[test]
    fn replacement_ignore_list_ignores_foreign_actions() {
        let mut a = IgnoreList::new(IgnoreSource::User(1));
        let req = a.next_request().unwrap();
        a.apply::<()>(
            req.ticket(),
            Ok(page(vec![json!({"id": 50, "comment": "спам"})], false)),
        )
        .unwrap();
        let old = a.begin(50).unwrap();
        let mut b = a.clone();
        b.comment_saved(old, 50, "");
        assert_eq!(b.items()[0].comment.as_deref(), Some("спам"));
        let own = b.begin(50).unwrap();
        b.comment_saved(old, 50, "");
        b.failed(old, 50);
        b.removed(old, 50);
        assert!(b.is_busy(50));
        assert_eq!(b.items()[0].comment.as_deref(), Some("спам"));
        b.comment_saved(own, 50, "");
        assert!(b.items()[0].comment.is_none());
        assert!(!b.is_busy(50));
        assert!(a.is_busy(50));
    }

    #[test]
    fn confirmed_ignore_removal_survives_search_and_reload() {
        let mut list = IgnoreList::new(IgnoreSource::User(1));
        let rows = || page(vec![json!({"id":5})], false);
        let first = list.next_request().unwrap();
        list.apply::<()>(first.ticket(), Ok(rows())).unwrap();
        let ticket = list.begin(5).unwrap();
        list.set_text("u2");
        let late = list.next_request().unwrap();
        list.removed(ticket, 5);
        assert!(list.apply::<()>(late.ticket(), Ok(rows())).unwrap().is_empty());
        list.reload();
        let next = list.next_request().unwrap();
        assert!(list.apply::<()>(next.ticket(), Ok(rows())).unwrap().is_empty());
    }

    #[test]
    fn confirmed_friend_action_survives_search_until_tab_changes() {
        let mut list = FriendsList::new(1, FriendList::Incoming);
        let rows = || page(vec![entry(50, 2)], false);
        let first = list.next_request().unwrap();
        list.apply::<()>(first.ticket(), Ok(rows())).unwrap();
        let ticket = list.begin(50).unwrap();
        list.set_text("u2");
        let late = list.next_request().unwrap();
        list.done(ticket, 50);
        assert!(list.apply::<()>(late.ticket(), Ok(rows())).unwrap().is_empty());
        list.set_list(FriendList::Friends);
        let next = list.next_request().unwrap();
        assert_eq!(list.apply::<()>(next.ticket(), Ok(rows())).unwrap().len(), 1);
    }

    #[test]
    fn late_accept_keeps_friend_on_new_tab() {
        let mut list = FriendsList::new(1, FriendList::Incoming);
        let first = list.next_request().unwrap();
        list.apply::<()>(first.ticket(), Ok(page(vec![entry(50, 2)], false)))
            .unwrap();
        let ticket = list.begin(50).unwrap();
        list.set_list(FriendList::Friends);
        let next = list.next_request().unwrap();
        list.apply::<()>(next.ticket(), Ok(page(vec![entry(50, 2)], false)))
            .unwrap();
        list.done(ticket, 50);
        assert_eq!(list.items()[0].id, Some(50));
        assert!(!list.is_busy(50));
    }

    #[test]
    fn each_send_step_is_issued_once() {
        let mut c = Conversation::new(1, 2, None);
        c.draft = "x".into();
        let (create, _) = c.send().unwrap();
        assert!(c.next_send().is_none());
        c.thread_created(create, thread(2));
        let (send, _) = c.next_send().unwrap();
        assert!(c.next_send().is_none());
        c.send_failed(send);
        assert!(c.send().is_some());
    }

    #[test]
    fn sent_preserves_whitespace_only_draft_edit() {
        let mut c = Conversation::new(1, 2, Some(thread(2)));
        c.draft = "x".into();
        let (send, _) = c.send().unwrap();
        c.draft.push(' ');
        c.sent(send, serde_json::from_value(message(9, 1)).unwrap());
        assert_eq!(c.draft, "x ");
    }

    #[test]
    fn own_message_actions_are_exclusive_and_require_matching_completion() {
        let mut c = Conversation::new(1, 2, Some(thread(2)));
        let first = c.next_request().unwrap();
        c.apply::<()>(first.ticket(), Ok(page(vec![message(2, 1), message(1, 2)], false)))
            .unwrap();
        assert!(c.begin_edit(1).is_none() && c.begin_delete(1).is_none());
        let edit = c.begin_edit(2).unwrap();
        assert!(c.begin_edit(2).is_none() && c.begin_delete(2).is_none());
        c.removed(edit, 2);
        assert!(c.is_busy(2));
        c.action_failed(edit, 2);
        let mut changed = c.messages()[0].clone();
        changed.body = "правка".into();
        c.edited(edit, 2, changed.clone());
        assert_eq!(c.messages()[0].body, "m2");
        let retry = c.begin_edit(2).unwrap();
        c.edited(retry, 2, changed);
        assert_eq!(c.messages()[0].body, "правка");
        let delete = c.begin_delete(2).unwrap();
        c.action_failed(retry, 2);
        assert!(c.begin_edit(2).is_none());
        c.action_failed(delete, 2);
        let retry = c.begin_delete(2).unwrap();
        c.removed(delete, 2);
        assert!(c.is_busy(2));
        c.removed(retry, 2);
        assert_eq!(c.messages().len(), 1);
        c.removed(retry, 1);
        assert_eq!(c.messages()[0].id, 1);
    }

    #[test]
    fn edit_with_another_message_id_releases_only_requested_row() {
        let mut c = Conversation::new(1, 2, Some(thread(2)));
        let first = c.next_request().unwrap();
        c.apply::<()>(first.ticket(), Ok(messages(&[2, 1], false))).unwrap();
        let edit = c.begin_edit(2).unwrap();
        let _other = c.begin_edit(1).unwrap();
        let mut wrong = c.messages()[1].clone();
        wrong.body = "правка".into();
        c.edited(edit, 2, wrong);
        assert!(!c.is_busy(2) && c.is_busy(1));
        let rows: Vec<_> = c.messages().iter().map(|m| (m.id, m.body.as_str())).collect();
        assert_eq!(rows, [(2, "m2"), (1, "m1")]);
    }

    #[test]
    fn confirmed_edit_survives_gap_while_request_is_in_flight() {
        let mut c = Conversation::new(1, 2, Some(thread(2)));
        let first = c.next_request().unwrap();
        c.apply::<()>(first.ticket(), Ok(messages(&[4, 3], true))).unwrap();
        let edit = c.begin_edit(4).unwrap();
        let mut changed = c.messages()[0].clone();
        changed.body = "правка".into();
        let fresh = c.fresh_request().unwrap();
        c.apply_fresh::<()>(fresh.ticket(), Ok(messages(&[8, 7], true)))
            .unwrap();
        c.edited(edit, 4, changed);
        assert_eq!(c.messages().last().unwrap().body, "правка");
        let older = c.next_request().unwrap();
        c.apply::<()>(older.ticket(), Ok(messages(&[6, 5, 4, 3], false)))
            .unwrap();
        let rows: Vec<_> = c.messages().iter().map(|m| (m.id, m.body.as_str())).collect();
        assert_eq!(
            rows,
            [(8, "m8"), (7, "m7"), (6, "m6"), (5, "m5"), (4, "правка"), (3, "m3")]
        );
    }

    #[test]
    fn confirmed_delete_survives_gap_while_request_is_in_flight() {
        let mut c = Conversation::new(1, 2, Some(thread(2)));
        let first = c.next_request().unwrap();
        c.apply::<()>(first.ticket(), Ok(messages(&[4, 3], true))).unwrap();
        let delete = c.begin_delete(4).unwrap();
        let fresh = c.fresh_request().unwrap();
        c.apply_fresh::<()>(fresh.ticket(), Ok(messages(&[8, 7], true)))
            .unwrap();
        let older = c.next_request().unwrap();
        c.removed(delete, 4);
        c.apply::<()>(older.ticket(), Ok(messages(&[6, 5, 4, 3], false)))
            .unwrap();
        assert_eq!(c.messages().iter().map(|m| m.id).collect::<Vec<_>>(), [8, 7, 6, 5, 3]);
    }
}
