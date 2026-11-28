//! Мини-чат хранит историю между переподключениями. Оболочка ведёт сокет и
//! выполняет запросы, поэтому состояние можно проверять без входа на сайт.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use libsocial::chat::{CHAT_MESSAGE_MAX_CHARS, CHAT_PAGE_SIZE, ChatEvent, ChatMessage, ChatPage};
use libsocial::{Client, Error};
use serde_json::Value;

use crate::paging::{Listing, Pending, Ticket};

/// Оболочке нужен исходный срок повтора, чтобы показать, когда чат вернётся в сеть.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    /// Первой подписки ещё не было.
    Connecting,
    /// Публичный канал доступен даже без списка участников.
    Connected,
    /// Причину и возможность автоматического повтора задаёт сокет.
    Disconnected {
        /// Пояснение для пользователя приходит вместе с событием.
        reason: String,
        /// При окончательном отказе автоматического повтора нет.
        retry_in: Option<Duration>,
    },
}

/// Курсор фиксируется при выдаче: события могут изменить список до ответа сервера.
#[derive(Debug)]
pub struct HistoryRequest(ChatPage);

impl HistoryRequest {
    /// Ответ возвращают в комнату с меткой, полученной вместе с запросом.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<ChatMessage>> {
        client.chat_messages(self.0).await
    }
}

/// Подтверждённый пользователем текст уходит ровно один раз.
#[derive(Debug)]
pub struct SendRequest {
    text: String,
    newest: Option<u64>,
}

impl SendRequest {
    /// Запрос расходуется, поскольку повторный POST создаст ещё одно сообщение.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<ChatMessage>> {
        client.send_chat_message(&self.text, self.newest).await
    }
}

#[derive(Debug, Clone, Copy)]
struct Gap {
    // Сообщения выше этой границы ещё нужно связать со старой историей.
    after: u64,
    next: ChatPage,
}

#[derive(Debug, Clone)]
struct Attempt {
    draft: String,
    // Без исходной границы даже одинаковый текст в истории мог быть отправлен раньше.
    after: Option<u64>,
}

impl Attempt {
    fn matches(&self, row: &ChatMessage) -> bool {
        self.after.is_some_and(|after| row.id > after) && ChatRoom::matches_draft(row, self.draft.trim())
    }
}

#[derive(Debug, Clone)]
struct ConfirmedSend {
    after: u64,
    text: String,
    // Страница, уже запрошенная к моменту успеха, могла ещё не видеть отправку.
    earlier_read: Option<Ticket>,
}

/// Экран одного аккаунта. Копия сохраняет черновик и границы истории и может
/// сама запросить страницу, ответа на которую оригинал ещё ждёт.
#[derive(Debug)]
pub struct ChatRoom {
    me: Option<u64>,
    messages: Listing<ChatMessage>,
    deleted: BTreeSet<u64>,
    history: Pending<(ChatPage, u64)>,
    // Верхняя граница проверенной истории. Одна запись из ответа на POST
    // ничего не говорит о полноте истории до неё.
    newest: Option<u64>,
    older: Option<u64>,
    gap: Option<Gap>,
    connection: Connection,
    members: HashMap<u64, Value>,
    /// Сохраняется при ошибке, чтобы пользователь мог сам решить, повторять ли отправку.
    pub draft: String,
    sending: Pending<Attempt>,
    lost: Option<Attempt>,
    needs_refresh: bool,
    // Пока эха нет, единственное свидетельство об отправке есть у самой формы.
    unobserved_send: Option<ConfirmedSend>,
}

impl Clone for ChatRoom {
    fn clone(&self) -> Self {
        // Копия не получит ответ на выданный POST, но он всё ещё может дойти до сервера.
        Self {
            me: self.me,
            messages: self.messages.clone(),
            deleted: self.deleted.clone(),
            history: self.history.clone(),
            newest: self.newest,
            older: self.older,
            gap: self.gap,
            connection: self.connection.clone(),
            members: self.members.clone(),
            draft: self.draft.clone(),
            sending: Pending(None),
            lost: self.sending.0.as_ref().map(|(_, a)| a).or(self.lost.as_ref()).cloned(),
            needs_refresh: self.needs_refresh || self.is_sending(),
            unobserved_send: self.unobserved_send.clone(),
        }
    }
}

impl ChatRoom {
    /// Без id доступен публичный сокет. При смене аккаунта открывают новую комнату.
    pub fn new(me: Option<u64>) -> Self {
        Self {
            me,
            messages: Listing::new(),
            deleted: BTreeSet::new(),
            history: Pending(None),
            newest: None,
            older: None,
            gap: None,
            connection: Connection::Connecting,
            members: HashMap::new(),
            draft: String::new(),
            sending: Pending(None),
            lost: None,
            needs_refresh: false,
            unobserved_send: None,
        }
    }

    /// Порядок совпадает с историей сервера, так что новые записи видны сверху.
    pub fn messages(&self) -> &[ChatMessage] {
        self.messages.items()
    }

    /// По этому состоянию оболочка показывает потерю связи независимо от истории.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Ключ совпадает с id автора сообщения. Данные участника остаются в виде сервера.
    pub fn members(&self) -> &HashMap<u64, Value> {
        &self.members
    }

    /// Над этой границей оболочка показывает разрыв до успешного дочитывания.
    /// Граница годится и после удаления сообщения с таким id.
    pub fn gap_after(&self) -> Option<u64> {
        self.gap.map(|gap| gap.after)
    }

    /// Кнопка старых сообщений нужна, пока сервер отдаёт полные страницы.
    pub fn has_older(&self) -> bool {
        self.me.is_some() && self.older.is_some()
    }

    /// Чтение истории и заполнение разрыва занимают одну очередь.
    pub fn is_loading(&self) -> bool {
        self.history.is_busy()
    }

    fn request(&mut self, page: ChatPage) -> Option<(Ticket, HistoryRequest)> {
        self.me?;
        if self.is_sending() {
            return None;
        }
        let head = self.messages().first().map_or(0, |m| m.id);
        Some((self.history.start((page, head))?, HistoryRequest(page)))
    }

    /// Первое открытие или ручное обновление. Незакрытый разрыв продолжают через
    /// `gap_request`, чтобы обновление не начинало его обход заново.
    pub fn latest_request(&mut self) -> Option<(Ticket, HistoryRequest)> {
        if self.gap.is_some() {
            return None;
        }
        self.request(ChatPage::Latest)
    }

    /// Нижний курсор берётся со страницы, даже если последнее сообщение уже удалено.
    pub fn older_request(&mut self) -> Option<(Ticket, HistoryRequest)> {
        if self.gap.is_some() || self.needs_refresh {
            return None;
        }
        self.request(ChatPage::Older(self.older?))
    }

    /// При открытом разрыве оболочка берёт продолжение после успешной страницы,
    /// а после ошибки предлагает повторить. Метка каждого шага своя, в том числе при повторе того же курсора.
    pub fn gap_request(&mut self) -> Option<(Ticket, HistoryRequest)> {
        self.request(self.gap?.next)
    }

    /// Запоздалый ответ не сдвигает курсоры. Полная страница `Newer` может быть
    /// с любого края пропуска, поэтому дальше идём от известной вершины вниз.
    pub fn apply(&mut self, ticket: Ticket, result: libsocial::Result<Vec<ChatMessage>>) -> libsocial::Result<()> {
        let Some((page, requested_head)) = self.history.finish(ticket) else {
            return Ok(());
        };
        let rows = result?;
        let full = rows.len() >= CHAT_PAGE_SIZE;
        let empty = rows.is_empty();
        let after = self.catchup_after(self.messages().last().map(|m| m.id));
        let covers_head = page == ChatPage::Latest || matches!(page, ChatPage::Newer(_)) && !full;
        let mut ids = BTreeSet::new();
        for row in rows {
            if row.id == 0
                || match page {
                    ChatPage::Latest => false,
                    ChatPage::Newer(id) => row.id <= id,
                    ChatPage::Older(id) => row.id >= id,
                }
            {
                continue;
            }
            ids.insert(row.id);
            self.insert(row, Some((ticket, covers_head)));
        }

        let low = ids.first().copied();
        let high = ids.last().copied();
        if !empty && low.is_none() {
            return Err(Error::Other(
                "Не удалось прочитать страницу чата. Попробуйте ещё раз.".into(),
            ));
        }
        if empty && self.gap.is_some() && !matches!(page, ChatPage::Newer(_)) {
            // Пустой снимок не подтверждает, что два уже известных участка соединились.
            return Err(Error::Other(
                "Не удалось заполнить пропуск в истории чата. Попробуйте ещё раз.".into(),
            ));
        }

        self.remove_missing(page, &ids, full, requested_head);

        match page {
            ChatPage::Newer(after) if full => {
                self.gap = Some(Gap {
                    after,
                    next: ChatPage::Latest,
                });
            }
            ChatPage::Newer(_) => {
                self.newest = self.newest.max(high);
                self.gap = None;
            }
            // Отставший снимок не отменяет уже известного продолжения.
            ChatPage::Latest if empty => self.newest = self.newest.or(Some(0)),
            ChatPage::Latest => {
                let first_page = self.newest.is_none();
                self.newest = Some(self.newest.max(high).unwrap_or(0));
                // Ответ на первое чтение мог уже лежать в пути, когда заработал сокет.
                // Если вся страница старее его первой реплики, их ещё нужно соединить.
                if let (Some(head), Some(edge)) = (high, self.older)
                    && head < edge
                    && self.gap.is_none()
                {
                    self.gap = Some(Gap {
                        after: head,
                        next: ChatPage::Older(edge),
                    });
                    self.older = low.filter(|_| full);
                } else if !full {
                    self.older = None;
                    self.gap = None;
                } else if let Some(low) = low {
                    if first_page || self.older.is_some_and(|old| low < old) {
                        self.older = Some(low);
                    }
                    self.gap = after.filter(|id| low > *id).map(|after| Gap {
                        after,
                        next: ChatPage::Older(low),
                    });
                }
            }
            ChatPage::Older(_) => {
                if !full {
                    self.older = None;
                    self.gap = None;
                } else if let Some(low) = low {
                    if let Some(gap) = &mut self.gap {
                        if low > gap.after {
                            gap.next = ChatPage::Older(low);
                        } else {
                            self.gap = None;
                            self.older = self.older.map(|old| old.min(low));
                        }
                    } else {
                        self.older = Some(low);
                    }
                }
            }
        }
        if self.gap.is_none() {
            // Newer не видит удаления на самой границе разрыва и ниже неё.
            self.needs_refresh = matches!(page, ChatPage::Newer(_));
        }
        Ok(())
    }

    fn remove_missing(&mut self, page: ChatPage, ids: &BTreeSet<u64>, full: bool, requested_head: u64) {
        if ids.is_empty() && !matches!(page, ChatPage::Newer(_)) {
            return;
        }
        // Края неполной страницы тоже проверены. Верх открытого диапазона
        // ограничен вершиной при запросе: новая реплика могла обогнать ответ.
        let low = ids.first().copied().unwrap_or(0);
        let high = ids.last().copied().unwrap_or(0);
        let top = requested_head.max(high);
        let (from, to) = match page {
            ChatPage::Latest => (if full { low } else { 0 }, top),
            ChatPage::Older(before) => (if full { low } else { 0 }, before.saturating_sub(1)),
            ChatPage::Newer(after) if !full => (after.saturating_add(1), top),
            ChatPage::Newer(_) => (low, high),
        };
        let missing = |m: &ChatMessage| (from..=to).contains(&m.id) && !ids.contains(&m.id);
        if self.messages().iter().any(missing) {
            // Listing помнит id убранных записей. Пересобираем его, чтобы следующий
            // снимок мог вернуть пропущенную запись. Удаления модератора хранятся отдельно.
            let kept: Vec<_> = self.messages().iter().filter(|m| !missing(m)).cloned().collect();
            self.messages.reset();
            self.messages.put_front(kept, |m| m.id);
        }
    }

    fn matches_draft(m: &ChatMessage, text: &str) -> bool {
        // В чате сервер экранирует текст и заменяет переносы на br. Документ
        // для показа превращает табуляцию в пробел, а для повтора важен исходный текст.
        m.text
            .replace("<br>", "\n")
            .replace("<br/>", "\n")
            .replace("<br />", "\n")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&#039;", "'")
            .replace("&#39;", "'")
            .replace("&amp;", "&")
            == text.replace("\r\n", "\n")
    }

    fn confirm_draft(&mut self, draft: &str) {
        if self.draft == draft {
            self.draft.clear();
        }
    }

    fn insert(&mut self, row: ChatMessage, history: Option<(Ticket, bool)>) {
        if row.id == 0 {
            return;
        }
        if Some(row.user.user.id) == self.me {
            if let Some(attempt) = self.lost.take_if(|a| a.matches(&row)) {
                self.confirm_draft(&attempt.draft);
                self.unobserved_send = None;
            }
            if let Some(sent) = &self.unobserved_send
                && row.id > sent.after
                && history.is_none_or(|(ticket, _)| Some(ticket) != sent.earlier_read)
                && (history.is_some_and(|(_, covers_head)| covers_head) || Self::matches_draft(&row, &sent.text))
            {
                self.unobserved_send = None;
            }
        }
        if !self.deleted.contains(&row.id) {
            self.messages.insert_new(row, |m| m.id);
        }
    }

    /// При восстановлении подписки оболочка сразу получает первый запрос пропущенного.
    /// Новый разрыв делает ответ от прежнего соединения устаревшим.
    pub fn event(&mut self, event: ChatEvent) -> Option<(Ticket, HistoryRequest)> {
        match event {
            ChatEvent::Connected => {
                if self.connection == Connection::Connected {
                    return None;
                }
                let refresh = matches!(self.connection, Connection::Disconnected { .. })
                    || self.newest.is_some()
                    || self.is_loading()
                    || self.is_sending();
                self.connection = Connection::Connected;
                if refresh {
                    self.history = Pending(None);
                    self.me?;
                    if self.is_sending() {
                        self.needs_refresh = true;
                    }
                    if let Some(after) = self.catchup_after(None) {
                        self.gap = Some(Gap {
                            after,
                            next: ChatPage::Newer(after),
                        });
                        return self.gap_request();
                    }
                    return self.request(ChatPage::Latest);
                }
            }
            ChatEvent::Disconnected { reason, retry_in } => {
                self.connection = Connection::Disconnected {
                    reason,
                    retry_in: Some(retry_in),
                };
                self.members.clear();
            }
            ChatEvent::SocketFailed(reason) => self.socket_failed(reason),
            ChatEvent::Message(row) => {
                if row.id != 0
                    && self.connection == Connection::Connected
                    && self.gap.is_none()
                    // Своя реплика может быть эхом POST за непрочитанной страницей.
                    && (self.newest.is_none() || Some(row.user.user.id) != self.me)
                    && (self.newest.is_some() || self.messages().is_empty())
                {
                    // Если первым успел сокет, про историю ниже первой реплики пока ничего не известно.
                    if self.newest.is_none() {
                        self.older = Some(row.id);
                    }
                    self.newest = self.newest.max(Some(row.id));
                }
                self.insert(*row, None);
            }
            ChatEvent::Deleted(id) => {
                self.deleted.insert(id);
                self.messages.remove(|m| m.id == id);
            }
            ChatEvent::Members(members) => {
                self.members = members.into_iter().map(|m| (m.id, m.info)).collect();
            }
            ChatEvent::MemberJoined(m) => {
                self.members.insert(m.id, m.info);
            }
            ChatEvent::MemberLeft(id) => {
                self.members.remove(&id);
            }
            ChatEvent::PresenceUnavailable(_) => self.members.clear(),
        }
        None
    }

    /// Окончательный отказ сокета завершает и снимок присутствия.
    pub fn socket_failed(&mut self, reason: String) {
        self.members.clear();
        self.connection = Connection::Disconnected { reason, retry_in: None };
    }

    /// Результат POST неизвестен, а ответа с его меткой комната уже не ждёт.
    pub fn is_lost(&self) -> bool {
        self.lost.is_some()
    }

    fn catchup_after(&self, cached_tail: Option<u64>) -> Option<u64> {
        let after = self.gap_after().or(self.newest).or(cached_tail)?;
        // Сокет мог уйти вперёд во время POST. При перечитывании нужен и участок от попытки.
        let attempted = self
            .lost
            .as_ref()
            .filter(|_| self.needs_refresh())
            .and_then(|a| a.after);
        Some(attempted.map_or(after, |id| id.min(after)))
    }

    /// После согласия пользователя можно повторить запись, когда закончится перечитывание.
    pub fn retry_anyway(&mut self) {
        self.lost.take_if(|attempt| attempt.draft.trim() == self.draft.trim());
    }

    /// Позволяет погасить кнопку, пока исход предыдущего POST неизвестен.
    pub fn is_sending(&self) -> bool {
        self.sending.is_busy()
    }

    /// Оболочка перечитывает историю через `gap_request` или `latest_request`
    /// после ошибки POST, обнаруженного пропуска или восстановления связи.
    pub fn needs_refresh(&self) -> bool {
        self.needs_refresh
    }

    /// Отказ до запроса сохраняет текст для правки. Чужие реплики не разрешают
    /// повтор своего последнего сообщения.
    pub fn start_send(&mut self) -> libsocial::Result<Option<(Ticket, SendRequest)>> {
        let me = self.me.ok_or(Error::Unauthorized)?;
        if self.is_sending() || self.is_lost() || self.needs_refresh {
            return Ok(None);
        }
        let text = self.draft.trim();
        if text.is_empty() {
            return Err(Error::Other("Сообщение пустое.".into()));
        }
        if text.chars().count() > CHAT_MESSAGE_MAX_CHARS {
            return Err(Error::Other(format!(
                "Сообщение длиннее {CHAT_MESSAGE_MAX_CHARS} символов."
            )));
        }
        let repeated = match &self.unobserved_send {
            Some(sent) => sent.text == text,
            None => self
                .messages
                .find(|m| m.user.user.id == me)
                .is_some_and(|m| Self::matches_draft(m, text)),
        };
        if repeated {
            return Err(Error::Other("Такое сообщение вы уже отправили.".into()));
        }
        let newest = self.messages().first().map(|m| m.id);
        let request = SendRequest {
            text: text.to_owned(),
            newest,
        };
        let attempt = Attempt {
            draft: self.draft.clone(),
            after: newest.max(self.newest),
        };
        Ok(self.sending.start(attempt).map(|ticket| (ticket, request)))
    }

    /// Пустой ответ подтверждает запись. Повтор или отдельный запрос за своим
    /// сообщением не нужен: оно может прийти через сокет.
    pub fn sent(&mut self, ticket: Ticket, result: libsocial::Result<Vec<ChatMessage>>) -> libsocial::Result<()> {
        let Some(attempt) = self.sending.finish(ticket) else {
            return Ok(());
        };
        let rows = match result {
            Ok(rows) => rows,
            Err(error) => {
                let ambiguous = match &error {
                    Error::Network(source) => !source.is_connect(),
                    Error::Http { status, .. } => status.is_server_error(),
                    Error::ServiceDown { .. } | Error::Decode { .. } => true,
                    _ => false,
                };
                if ambiguous {
                    if self
                        .messages
                        .find(|m| Some(m.user.user.id) == self.me && attempt.matches(m))
                        .is_some()
                    {
                        self.confirm_draft(&attempt.draft);
                        self.unobserved_send = None;
                    } else {
                        self.lost = Some(attempt);
                    }
                }
                self.needs_refresh = true;
                self.history = Pending(None);
                if let Some(gap) = &mut self.gap {
                    gap.next = ChatPage::Latest;
                }
                return Err(error);
            }
        };
        let Attempt { draft, after } = attempt;
        self.confirm_draft(&draft);
        let before = after.unwrap_or(0);
        self.unobserved_send = self
            .messages
            .find(|m| Some(m.user.user.id) == self.me && m.id > before && Self::matches_draft(m, draft.trim()))
            .is_none()
            .then(|| ConfirmedSend {
                after: before,
                text: draft.trim().to_owned(),
                earlier_read: self.history.0.as_ref().map(|(ticket, _)| *ticket),
            });
        if rows.len() >= CHAT_PAGE_SIZE
            && let Some(head) = self.newest.or(after)
            && rows.iter().all(|m| m.id > head)
        {
            self.history = Pending(None);
            self.gap = Some(Gap {
                after: self.gap_after().unwrap_or(head),
                next: ChatPage::Latest,
            });
            self.needs_refresh = true;
        }
        for row in rows {
            self.insert(row, None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsocial::chat::ChatMember;
    use serde_json::json;

    fn message(id: u64, author: u64, text: &str) -> ChatMessage {
        serde_json::from_value(json!({"id": id, "user": {"id": author}, "text": text})).unwrap()
    }

    fn page(low: u64, high: u64) -> Vec<ChatMessage> {
        (low..=high).rev().map(|id| message(id, 2, "")).collect()
    }

    fn room() -> ChatRoom {
        ChatRoom::new(Some(1))
    }

    fn ids(room: &ChatRoom) -> Vec<u64> {
        room.messages().iter().map(|m| m.id).collect()
    }

    fn disconnect(room: &mut ChatRoom) {
        room.event(ChatEvent::Disconnected {
            reason: "обрыв".into(),
            retry_in: Duration::from_secs(3),
        });
    }

    #[test]
    fn foreign_tickets_leave_reads_and_sends_pending() {
        let mut a = room();
        let mut b = room();
        let (read, _) = a.latest_request().unwrap();
        b.latest_request().unwrap();
        a.draft = "раз".into();
        b.draft = "два".into();
        let (send, _) = a.start_send().unwrap().unwrap();
        b.start_send().unwrap().unwrap();
        b.apply(read, Err(Error::NotFound)).unwrap();
        b.sent(send, Ok(page(7, 8))).unwrap();
        assert!(b.is_sending() && b.is_loading());
        assert_eq!(b.draft, "два");
        assert!(b.messages().is_empty());
    }

    #[test]
    fn stale_tickets_leave_new_operations_pending() {
        let mut room = room();
        let (old, _) = room.latest_request().unwrap();
        disconnect(&mut room);
        let (read, _) = room.event(ChatEvent::Connected).unwrap();
        room.apply(old, Ok(page(4, 5))).unwrap();
        assert!(room.messages().is_empty() && room.is_loading());
        room.apply(read, Ok(vec![])).unwrap();
        room.draft = "раз".into();
        let (old, _) = room.start_send().unwrap().unwrap();
        assert!(room.sent(old, Err(Error::NotFound)).is_err());
        let (refresh, _) = room.latest_request().unwrap();
        room.apply(refresh, Ok(vec![])).unwrap();
        let (new, _) = room.start_send().unwrap().unwrap();
        room.sent(old, Ok(page(6, 7))).unwrap();
        assert!(room.messages().is_empty() && room.is_sending());
        assert_eq!(room.draft, "раз");
        room.sent(new, Ok(vec![])).unwrap();
    }

    #[test]
    fn odd_matching_answers_release_the_operation() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        assert!(room.apply(read, Ok(vec![ChatMessage::default()])).is_err());
        assert!(!room.is_loading());
        room.draft = "текст".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        room.sent(send, Ok(vec![ChatMessage::default()])).unwrap();
        assert!(!room.is_sending());
        assert!(room.draft.is_empty() && room.messages().is_empty());
    }

    #[test]
    fn older_pages_are_serial_ordered_and_unique() {
        let mut room = room();
        let (read, req) = room.latest_request().unwrap();
        assert_eq!(req.0, ChatPage::Latest);
        assert!(room.older_request().is_none());
        room.apply(read, Ok(page(11, 40))).unwrap();
        let (older, req) = room.older_request().unwrap();
        assert_eq!(req.0, ChatPage::Older(11));
        assert!(room.older_request().is_none());
        room.apply(
            older,
            Ok(vec![
                message(9, 2, ""),
                message(11, 2, ""),
                message(10, 2, ""),
                message(9, 2, ""),
            ]),
        )
        .unwrap();
        assert_eq!(
            room.messages().iter().map(|m| m.id).collect::<Vec<_>>(),
            (9..=40).rev().collect::<Vec<_>>()
        );
        assert!(!room.has_older());
    }

    #[test]
    fn echo_and_send_reply_merge_once_in_either_order() {
        for echo_first in [true, false] {
            let mut room = room();
            let (read, _) = room.latest_request().unwrap();
            room.apply(read, Ok(page(10, 10))).unwrap();
            room.draft = " текст ".into();
            let (send, req) = room.start_send().unwrap().unwrap();
            assert_eq!(req.text, "текст");
            assert_eq!(req.newest, Some(10));
            let own = message(12, 1, "текст");
            if echo_first {
                room.event(ChatEvent::Message(Box::new(own.clone())));
            }
            room.sent(send, Ok(vec![own.clone(), message(11, 2, "")])).unwrap();
            if !echo_first {
                room.event(ChatEvent::Message(Box::new(own)));
            }
            assert_eq!(room.messages().iter().map(|m| m.id).collect::<Vec<_>>(), [12, 11, 10]);
        }
    }

    #[test]
    fn deleted_messages_stay_deleted_through_late_replies() {
        let mut room = room();
        room.event(ChatEvent::Message(Box::new(message(8, 2, ""))));
        let (read, _) = room.latest_request().unwrap();
        room.event(ChatEvent::Deleted(8));
        room.event(ChatEvent::Deleted(9));
        room.apply(read, Ok(page(7, 9))).unwrap();
        room.event(ChatEvent::Message(Box::new(message(9, 2, ""))));
        assert_eq!(room.messages().len(), 1);
        assert_eq!(room.messages()[0].id, 7);
    }

    #[test]
    fn empty_latest_preserves_messages_and_older_cursor() {
        let mut room = room();
        let expected = (11..=40).rev().collect::<Vec<_>>();
        for rows in [page(11, 40), vec![], page(11, 40)] {
            let (read, _) = room.latest_request().unwrap();
            room.apply(read, Ok(rows)).unwrap();
            assert_eq!(ids(&room), expected);
            assert!(room.has_older());
        }
        assert_eq!(room.older_request().unwrap().1.0, ChatPage::Older(11));
    }

    #[test]
    fn later_page_restores_socket_row_missing_from_lagging_page() {
        let mut room = room();
        room.event(ChatEvent::Message(Box::new(message(40, 2, ""))));
        room.event(ChatEvent::Deleted(39));
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(10, 39))).unwrap();
        assert_eq!(ids(&room), (10..=38).rev().collect::<Vec<_>>());
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(11, 40))).unwrap();
        assert_eq!(ids(&room), (10..=40).rev().filter(|id| *id != 39).collect::<Vec<_>>());
    }

    #[test]
    fn older_removes_only_within_its_covered_range() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(51, 80))).unwrap();
        for id in [10, 42, 50] {
            room.event(ChatEvent::Message(Box::new(message(id, 2, ""))));
        }
        let (read, req) = room.older_request().unwrap();
        assert_eq!(req.0, ChatPage::Older(51));
        let mut full = page(19, 49);
        full.retain(|m| m.id != 42);
        room.apply(read, Ok(full)).unwrap();
        assert_eq!(
            ids(&room),
            (19..=80)
                .rev()
                .filter(|id| ![42, 50].contains(id))
                .chain([10])
                .collect::<Vec<_>>()
        );
        for rows in [vec![], page(12, 14)] {
            let mut copy = room.clone();
            let (read, req) = copy.older_request().unwrap();
            assert_eq!(req.0, ChatPage::Older(19));
            let empty = rows.is_empty();
            copy.apply(read, Ok(rows)).unwrap();
            assert_eq!(ids(&copy).contains(&10), empty);
            assert!(ids(&copy).contains(&19));
            assert!(!copy.has_older());
        }
    }

    #[test]
    fn full_newer_removes_only_between_returned_ids() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(11, 40))).unwrap();
        let (read, req) = room.event(ChatEvent::Connected).unwrap();
        assert_eq!(req.0, ChatPage::Newer(40));
        for id in [48, 64, 90] {
            room.event(ChatEvent::Message(Box::new(message(id, 2, ""))));
        }
        let mut full = page(51, 81);
        full.retain(|m| m.id != 64);
        room.apply(read, Ok(full)).unwrap();
        assert_eq!(
            ids(&room),
            [90].into_iter()
                .chain((51..=81).rev().filter(|id| *id != 64))
                .chain([48])
                .chain((11..=40).rev())
                .collect::<Vec<_>>()
        );
        assert_eq!(room.gap_after(), Some(40));
    }

    #[test]
    fn reconnect_fills_from_the_last_connected_message() {
        let mut room = room();
        assert!(room.event(ChatEvent::Connected).is_none());
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(20, 22))).unwrap();
        room.event(ChatEvent::Message(Box::new(message(24, 2, ""))));
        disconnect(&mut room);
        assert!(
            matches!(room.connection(), Connection::Disconnected { retry_in, .. } if *retry_in == Some(Duration::from_secs(3)))
        );
        let (read, req) = room.event(ChatEvent::Connected).unwrap();
        assert_eq!(req.0, ChatPage::Newer(24));
        assert_eq!(room.connection(), &Connection::Connected);
        assert!(room.apply(read, Err(Error::NotFound)).is_err());
        assert_eq!(room.gap_after(), Some(24));
        let (retry, req) = room.gap_request().unwrap();
        assert_eq!(req.0, ChatPage::Newer(24));
        room.event(ChatEvent::Message(Box::new(message(26, 2, ""))));
        room.apply(retry, Ok(page(25, 26))).unwrap();
        assert!(room.gap_after().is_none() && room.gap_request().is_none());
        assert_eq!(ids(&room), [26, 25, 24, 22, 21, 20]);
    }

    #[test]
    fn reconnect_before_first_page_uses_the_socket_cursor() {
        let mut room = room();
        room.event(ChatEvent::Connected);
        room.event(ChatEvent::Message(Box::new(message(50, 2, ""))));
        disconnect(&mut room);
        let (read, req) = room.event(ChatEvent::Connected).unwrap();
        assert_eq!(req.0, ChatPage::Newer(50));
        room.apply(read, Ok(page(51, 53))).unwrap();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(24, 53))).unwrap();
        assert_eq!(room.older_request().unwrap().1.0, ChatPage::Older(24));
    }

    #[test]
    fn late_initial_page_meets_the_socket_history() {
        let mut room = room();
        let (stale, _) = room.latest_request().unwrap();
        let (read, req) = room.event(ChatEvent::Connected).unwrap();
        assert_eq!(req.0, ChatPage::Latest);
        room.apply(stale, Ok(page(1, 10))).unwrap();
        assert!(room.messages().is_empty());
        room.event(ChatEvent::Message(Box::new(message(50, 2, ""))));
        room.apply(read, Ok(page(1, 15))).unwrap();
        assert_eq!(room.gap_after(), Some(15));
        let (read, req) = room.gap_request().unwrap();
        assert_eq!(req.0, ChatPage::Older(50));
        room.apply(read, Ok(page(20, 49))).unwrap();
        let (read, req) = room.gap_request().unwrap();
        assert_eq!(req.0, ChatPage::Older(20));
        room.apply(read, Ok(page(1, 19))).unwrap();
        assert!(room.gap_after().is_none() && !room.has_older());
        assert_eq!(room.messages().len(), 50);
    }

    #[test]
    fn own_send_cannot_hide_a_multi_page_gap() {
        // Для before сайт не обещает, с какого края пропуска отдаст полную страницу.
        for first in [41, 76] {
            let mut room = room();
            room.event(ChatEvent::Connected);
            let (read, _) = room.latest_request().unwrap();
            room.apply(read, Ok(page(11, 40))).unwrap();
            room.draft = "своё".into();
            let (send, _) = room.start_send().unwrap().unwrap();
            room.sent(send, Ok(vec![message(105, 1, "своё")])).unwrap();
            room.event(ChatEvent::Message(Box::new(message(105, 1, "своё"))));
            disconnect(&mut room);
            let (read, req) = room.event(ChatEvent::Connected).unwrap();
            assert_eq!(req.0, ChatPage::Newer(40));
            room.event(ChatEvent::Message(Box::new(message(105, 1, "своё"))));
            room.apply(read, Ok(page(first, first + 29))).unwrap();
            assert_eq!(room.gap_after(), Some(40));
            for (expected, low) in [
                (ChatPage::Latest, 76),
                (ChatPage::Older(76), 46),
                (ChatPage::Older(46), 16),
            ] {
                let (read, req) = room.gap_request().unwrap();
                assert_eq!(req.0, expected);
                room.apply(read, Ok(page(low, low + 29))).unwrap();
            }
            assert!(room.gap_after().is_none());
            assert_eq!(
                room.messages().iter().map(|m| m.id).collect::<Vec<_>>(),
                (11..=105).rev().collect::<Vec<_>>()
            );
            assert_eq!(room.older_request().unwrap().1.0, ChatPage::Older(11));
        }
    }

    #[test]
    fn first_subscription_catches_up_from_loaded_history() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(11, 40))).unwrap();
        let (catchup, req) = room.event(ChatEvent::Connected).unwrap();
        assert_eq!(req.0, ChatPage::Newer(40));
        room.event(ChatEvent::Message(Box::new(message(42, 2, ""))));
        assert_eq!(room.gap_after(), Some(40));
        room.apply(catchup, Ok(page(41, 42))).unwrap();
        assert_eq!(ids(&room), (11..=42).rev().collect::<Vec<_>>());
        assert_eq!(room.gap_after(), None);
    }

    #[test]
    fn first_post_without_history_backfills_on_reconnect() {
        let mut room = room();
        room.event(ChatEvent::Connected);
        room.draft = "своё".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        room.sent(send, Ok(vec![message(10, 1, "своё")])).unwrap();
        disconnect(&mut room);
        let (read, req) = room.event(ChatEvent::Connected).unwrap();
        assert_eq!(req.0, ChatPage::Latest);
        room.apply(read, Ok(page(61, 90))).unwrap();
        assert_eq!(room.gap_after(), Some(10));
        for low in [31, 1] {
            let (read, req) = room.gap_request().unwrap();
            assert_eq!(req.0, ChatPage::Older(low + 30));
            room.apply(read, Ok(page(low, low + 29))).unwrap();
        }
        assert_eq!(room.gap_after(), None);
        assert_eq!(ids(&room), (1..=90).rev().collect::<Vec<_>>());
        assert_eq!(room.older_request().unwrap().1.0, ChatPage::Older(1));
    }

    #[test]
    fn refreshed_history_removes_deletes_missed_offline() {
        let mut room = room();
        room.event(ChatEvent::Connected);
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(11, 40))).unwrap();
        disconnect(&mut room);
        let (read, _) = room.event(ChatEvent::Connected).unwrap();
        room.apply(read, Ok(page(41, 42))).unwrap();
        let (read, _) = room.latest_request().unwrap();
        room.event(ChatEvent::Message(Box::new(message(43, 2, ""))));
        let mut fresh = page(12, 42);
        fresh.retain(|m| m.id != 40);
        room.apply(read, Ok(fresh)).unwrap();
        assert_eq!(ids(&room), (11..=43).rev().filter(|id| *id != 40).collect::<Vec<_>>());
    }

    #[test]
    fn empty_reconnect_catchup_requests_latest_for_offline_deletes() {
        let mut room = room();
        room.event(ChatEvent::Connected);
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(11, 40))).unwrap();
        disconnect(&mut room);
        let (read, req) = room.event(ChatEvent::Connected).unwrap();
        assert_eq!(req.0, ChatPage::Newer(40));
        room.apply(read, Ok(vec![])).unwrap();
        assert!(room.needs_refresh());
        assert!(room.gap_after().is_none());
        let (read, req) = room.latest_request().unwrap();
        assert_eq!(req.0, ChatPage::Latest);
        room.apply(read, Ok(page(10, 39))).unwrap();
        assert_eq!(ids(&room), (10..=39).rev().collect::<Vec<_>>());
        assert!(!room.needs_refresh());
    }

    #[test]
    fn full_post_opens_gap_after_loaded_head() {
        let mut room = room();
        room.event(ChatEvent::Connected);
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(11, 40))).unwrap();
        disconnect(&mut room);
        room.draft = "А".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        room.sent(send, Ok(page(72, 101))).unwrap();
        assert_eq!(room.gap_after(), Some(40));
        for (expected, low) in [
            (ChatPage::Latest, 72),
            (ChatPage::Older(72), 42),
            (ChatPage::Older(42), 12),
        ] {
            let (read, req) = room.gap_request().unwrap();
            assert_eq!(req.0, expected);
            room.apply(read, Ok(page(low, low + 29))).unwrap();
        }
        assert_eq!(ids(&room), (11..=101).rev().collect::<Vec<_>>());
        assert!(room.gap_after().is_none() && !room.needs_refresh());
    }

    #[test]
    fn reconnect_during_post_signals_refresh_after_send() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(11, 40))).unwrap();
        disconnect(&mut room);
        room.draft = "А".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        assert!(room.event(ChatEvent::Connected).is_none());
        assert!(room.gap_request().is_none());
        room.sent(send, Ok(vec![])).unwrap();
        assert!(room.needs_refresh());
        assert_eq!(room.gap_request().unwrap().1.0, ChatPage::Newer(40));
    }

    #[test]
    fn fatal_socket_exit_clears_connected_presence() {
        let mut room = room();
        room.event(ChatEvent::Connected);
        room.event(ChatEvent::Members(vec![ChatMember {
            id: 7,
            info: Value::Null,
        }]));
        assert!(room.members().contains_key(&7));
        let reason = "сервер чата отказал".to_owned();
        room.event(ChatEvent::SocketFailed(reason.clone()));
        assert_eq!(room.connection(), &Connection::Disconnected { reason, retry_in: None });
        assert!(room.members().is_empty());
    }

    #[test]
    fn queued_own_message_cannot_unlock_a_confirmed_send() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(10, 10))).unwrap();
        room.draft = "А".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        room.sent(send, Ok(vec![])).unwrap();
        room.draft = "А".into();
        room.event(ChatEvent::Message(Box::new(message(11, 1, "раньше"))));
        assert!(room.start_send().is_err());
        room.event(ChatEvent::Message(Box::new(message(12, 1, "А"))));
        assert!(room.start_send().is_err());
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(vec![message(13, 1, "позже"), message(12, 1, "А")]))
            .unwrap();
        assert!(room.start_send().unwrap().is_some());
    }

    #[test]
    fn fresh_latest_preserves_the_loaded_tail_and_marks_a_gap() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(41, 70))).unwrap();
        let (read, _) = room.older_request().unwrap();
        room.apply(read, Ok(page(11, 40))).unwrap();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(81, 110))).unwrap();
        assert_eq!(room.gap_after(), Some(70));
        let (read, req) = room.gap_request().unwrap();
        assert_eq!(req.0, ChatPage::Older(81));
        room.apply(read, Ok(page(51, 80))).unwrap();
        assert!(room.gap_after().is_none());
        assert_eq!(room.older_request().unwrap().1.0, ChatPage::Older(11));
    }

    #[test]
    fn presence_snapshot_join_and_leave_use_member_ids() {
        let mut room = room();
        let member = |id, info| ChatMember { id, info };
        room.event(ChatEvent::Members(vec![
            member(1, json!(null)),
            member(2, json!({"id": 99})),
        ]));
        room.event(ChatEvent::MemberJoined(member(1, json!({"name":"новое"}))));
        assert_eq!(room.members().len(), 2);
        assert_eq!(room.members()[&1], json!({"name":"новое"}));
        room.event(ChatEvent::MemberLeft(1));
        assert_eq!(room.members().keys().copied().collect::<Vec<_>>(), [2]);
        room.event(ChatEvent::Members(vec![member(3, json!(false))]));
        assert!(!room.members().contains_key(&2));
        room.event(ChatEvent::PresenceUnavailable("недоступно".into()));
        assert!(room.members().is_empty());
        room.event(ChatEvent::MemberJoined(member(4, json!(null))));
        disconnect(&mut room);
        assert!(room.members().is_empty());
    }

    #[test]
    fn only_one_send_can_be_handed_out() {
        let mut room = room();
        room.draft = "раз".into();
        let (_, req) = room.start_send().unwrap().unwrap();
        assert_eq!(req.newest, None);
        room.draft = "два".into();
        assert!(room.start_send().unwrap().is_none());
        assert!(room.is_sending());
    }

    #[test]
    fn draft_edits_during_send_survive_success() {
        let mut room = room();
        room.draft = "раз".into();
        let (ticket, _) = room.start_send().unwrap().unwrap();
        room.draft.push(' ');
        room.sent(ticket, Ok(vec![message(1, 1, "раз")])).unwrap();
        assert_eq!(room.draft, "раз ");
    }

    #[test]
    fn send_failure_keeps_the_draft() {
        let mut room = room();
        room.draft = " раз ".into();
        let (ticket, _) = room.start_send().unwrap().unwrap();
        assert!(room.sent(ticket, Err(Error::NotFound)).is_err());
        assert_eq!(room.draft, " раз ");
        assert!(room.needs_refresh() && room.start_send().unwrap().is_none());
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(vec![])).unwrap();
        assert!(room.start_send().unwrap().is_some());
    }

    fn gateway_timeout() -> Error {
        Error::ServiceDown {
            status: 504.try_into().unwrap(),
        }
    }

    #[test]
    fn committed_post_outside_latest_requires_explicit_retry() {
        let mut room = room();
        room.draft = "А".into();
        let (send, post) = room.start_send().unwrap().unwrap();
        // Сервер записал POST до таймаута шлюза. К перечитыванию пришла ещё целая страница.
        let mut server = page(11, 40);
        server.push(message(10, 1, &post.text));
        assert!(room.sent(send, Err(gateway_timeout())).is_err());
        let (read, req) = room.latest_request().unwrap();
        assert_eq!(req.0, ChatPage::Latest);
        room.apply(read, Ok(server[..CHAT_PAGE_SIZE].to_vec())).unwrap();
        assert!(!room.needs_refresh() && room.is_lost());
        assert_eq!(room.draft, "А");
        assert!(room.start_send().unwrap().is_none());
        room.retry_anyway();
        assert!(room.start_send().unwrap().is_some());
    }

    #[test]
    fn retry_for_another_draft_keeps_lost_text_locked() {
        let mut room = room();
        room.draft = "А".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        assert!(room.sent(send, Err(gateway_timeout())).is_err());
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(vec![])).unwrap();
        room.draft = "Б".into();
        room.retry_anyway();
        room.draft = "А".into();
        assert!(room.start_send().unwrap().is_none());
        room.retry_anyway();
        assert!(room.start_send().unwrap().is_some());
    }

    #[test]
    fn lost_post_is_found_behind_a_full_page() {
        let mut room = room();
        room.event(ChatEvent::Connected);
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(8, 10))).unwrap();
        room.draft = "А".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        room.event(ChatEvent::Message(Box::new(message(42, 2, ""))));
        assert!(room.sent(send, Err(gateway_timeout())).is_err());
        room.draft = "следующее".into();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(13, 42))).unwrap();
        assert!(room.is_lost() && room.needs_refresh());
        assert_eq!(room.gap_after(), Some(10));
        let (read, req) = room.gap_request().unwrap();
        assert_eq!(req.0, ChatPage::Older(13));
        room.apply(read, Ok(vec![message(12, 2, ""), message(11, 1, "А")]))
            .unwrap();
        assert!(!room.is_lost() && !room.needs_refresh());
        assert_eq!(room.draft, "следующее");
        assert!(room.start_send().unwrap().is_some());
    }

    #[test]
    fn clear_refusals_allow_resend_after_refresh() {
        for error in [
            Error::Rejected {
                status: 422.try_into().unwrap(),
                message: "отказ".into(),
            },
            Error::Http {
                status: 400.try_into().unwrap(),
                body: String::new(),
            },
            Error::Unauthorized,
        ] {
            let mut room = room();
            room.draft = "А".into();
            let (send, _) = room.start_send().unwrap().unwrap();
            assert!(room.sent(send, Err(error)).is_err());
            assert!(!room.is_lost() && room.needs_refresh());
            let (read, _) = room.latest_request().unwrap();
            room.apply(read, Ok(vec![])).unwrap();
            assert!(room.start_send().unwrap().is_some());
        }
    }

    #[tokio::test]
    async fn connect_failure_allows_resend_after_refresh() {
        let client = Client::new(libsocial::ClientConfig {
            api_mirrors: vec!["http://127.0.0.1:0/api".into()],
            api_interval: Duration::ZERO,
            ..Default::default()
        })
        .unwrap();
        client
            .set_token(Some(libsocial::Token {
                access_token: "t".into(),
                refresh_token: None,
                token_type: "Bearer".into(),
                expires_at: libsocial::auth::now_secs() + 3600,
                client_id: "1".into(),
            }))
            .await;
        let mut room = room();
        room.draft = "А".into();
        let (send, post) = room.start_send().unwrap().unwrap();
        let result = post.run(&client).await;
        assert!(matches!(&result, Err(Error::Network(e)) if e.is_connect()));
        assert!(room.sent(send, result).is_err());
        assert!(!room.is_lost() && room.needs_refresh());
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(vec![])).unwrap();
        assert!(room.start_send().unwrap().is_some());
    }

    #[test]
    fn empty_send_answer_is_success_without_an_echo() {
        let mut room = room();
        room.draft = "текст".into();
        let (ticket, _) = room.start_send().unwrap().unwrap();
        room.sent(ticket, Ok(vec![])).unwrap();
        assert!(room.draft.is_empty() && !room.is_sending());
        assert!(room.messages().is_empty() && room.gap_request().is_none());
        room.draft = " текст ".into();
        assert!(room.start_send().is_err());
    }

    #[test]
    fn late_history_cannot_unlock_an_unobserved_send() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        room.draft = "новое".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        room.sent(send, Ok(vec![])).unwrap();
        room.apply(read, Ok(vec![message(2, 1, "старое")])).unwrap();
        room.draft = "новое".into();
        assert!(room.start_send().is_err());
        room.event(ChatEvent::Message(Box::new(message(3, 1, "новое"))));
        room.event(ChatEvent::Message(Box::new(message(4, 1, "ещё одно"))));
        assert!(room.start_send().unwrap().is_some());
    }

    #[test]
    fn later_own_message_on_fresh_page_unlocks_confirmed_send() {
        let mut room = room();
        let (read, _) = room.latest_request().unwrap();
        room.apply(read, Ok(page(10, 10))).unwrap();
        room.draft = "А".into();
        let (send, _) = room.start_send().unwrap().unwrap();
        room.sent(send, Ok(vec![])).unwrap();
        room.draft = "А".into();
        assert!(room.start_send().is_err());
        let (read, _) = room.latest_request().unwrap();
        let mut latest = page(20, 49);
        latest[0] = message(49, 1, "позже");
        room.apply(read, Ok(latest)).unwrap();
        assert!(room.start_send().unwrap().is_some());
    }

    #[test]
    fn same_text_is_refused_until_a_different_own_message() {
        let mut room = room();
        room.draft = " раз\t& два\nтри ".into();
        let (ticket, _) = room.start_send().unwrap().unwrap();
        room.sent(ticket, Ok(vec![message(10, 1, "раз\t&amp; два<br>три")]))
            .unwrap();
        room.event(ChatEvent::Message(Box::new(message(11, 2, "чужое"))));
        room.draft = "раз\t& два\nтри".into();
        assert!(room.start_send().is_err());
        room.event(ChatEvent::Message(Box::new(message(12, 1, "из другой вкладки"))));
        assert!(room.start_send().unwrap().is_some());
    }

    #[test]
    fn draft_validation_counts_trimmed_unicode_characters() {
        let mut room = room();
        for bad in ["   \n".into(), "🙂".repeat(301)] {
            room.draft = bad;
            assert!(room.start_send().is_err());
            assert!(!room.is_sending());
        }
        room.draft = format!(" {} ", "🙂".repeat(300));
        let (_, req) = room.start_send().unwrap().unwrap();
        assert_eq!(req.text.chars().count(), 300);
    }

    #[test]
    fn guest_refused_before_request() {
        let mut guest = ChatRoom::new(None);
        guest.draft = "текст".into();
        assert!(matches!(guest.start_send(), Err(Error::Unauthorized)));
        assert!(guest.latest_request().is_none() && !guest.is_sending());
        guest.event(ChatEvent::Message(Box::new(message(3, 2, ""))));
        assert_eq!(guest.messages().len(), 1);
    }

    #[test]
    fn clone_drops_in_flight_reads_and_writes() {
        let mut original = room();
        let (read, _) = original.latest_request().unwrap();
        original.apply(read, Ok(page(10, 20))).unwrap();
        disconnect(&mut original);
        let (read, _) = original.event(ChatEvent::Connected).unwrap();
        original.draft = "раз".into();
        let (send, _) = original.start_send().unwrap().unwrap();
        let mut copy = original.clone();
        assert!(!copy.is_sending() && !copy.is_loading());
        assert!(copy.is_lost() && copy.start_send().unwrap().is_none());
        let (refresh, req) = copy.gap_request().unwrap();
        assert_eq!(req.0, ChatPage::Newer(20));
        copy.apply(read, Ok(page(21, 25))).unwrap();
        copy.sent(send, Ok(vec![])).unwrap();
        assert_eq!(copy.messages()[0].id, 20);
        assert_eq!(copy.draft, "раз");
        assert!(copy.is_loading() && copy.is_lost());
        copy.apply(refresh, Ok(page(21, 25))).unwrap();
        let (latest, _) = copy.latest_request().unwrap();
        copy.apply(latest, Ok(page(10, 25))).unwrap();
        assert!(copy.start_send().unwrap().is_none());
        copy.retry_anyway();
        assert!(copy.start_send().unwrap().is_some());
        assert!(original.is_sending() && original.is_loading());
    }
}
