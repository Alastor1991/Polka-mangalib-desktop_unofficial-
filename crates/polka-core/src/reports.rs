//! Обращения к модераторам. Успех закрывает форму, а после ошибки черновик
//! можно отправить ещё раз по решению пользователя.

use libsocial::catalog_constants::TicketType;
use libsocial::reports::{ReportTarget, ReportType, TitleTicket};
use libsocial::{Client, Error};

use crate::paging::{Pending, Section, Ticket};

/// У каждого объекта свой набор допустимых причин.
#[derive(Debug)]
pub struct ReasonsRequest(ReportTarget);

impl ReasonsRequest {
    /// Отбор причин по пространству имён остаётся в клиенте.
    pub async fn run(self, client: &Client) -> libsocial::Result<Vec<ReportType>> {
        client.report_reasons_for(self.0).await
    }
}

/// Жалоба сохраняет текст и причину, которые пользователь подтвердил при отправке.
#[derive(Debug)]
pub struct ReportSend {
    target: ReportTarget,
    reason: String,
    note: String,
}

impl ReportSend {
    /// Запрос расходуется при отправке, поскольку жалобу нельзя отозвать.
    pub async fn run(self, client: &Client) -> libsocial::Result<()> {
        client.report(self.target, &self.reason, &self.note).await
    }
}

/// Черновик привязан к объекту, чтобы причины и сама жалоба относились к одной записи.
#[derive(Debug, Clone)]
pub struct ReportForm {
    target: ReportTarget,
    reasons: Section<Vec<ReportType>>,
    /// Имя из справочника устойчиво к совпадающим подписям причин.
    pub reason: Option<String>,
    /// После отказа пояснение можно исправить на месте.
    pub note: String,
    sending: Pending<()>,
    done: bool,
}

impl ReportForm {
    /// Для новой жалобы пользователь выбирает причину явно.
    pub fn new(target: ReportTarget) -> Self {
        Self {
            target,
            reasons: Section::new(),
            reason: None,
            note: String::new(),
            sending: Pending(None),
            done: false,
        }
    }

    /// Подписи и обязательность пояснения приходят с сайта.
    pub fn reasons(&self) -> &Section<Vec<ReportType>> {
        &self.reasons
    }

    /// Повтор открытия формы с тем же справочником не требует запроса.
    pub fn start_reasons(&mut self) -> Option<(Ticket, ReasonsRequest)> {
        Some((self.reasons.start()?, ReasonsRequest(self.target)))
    }

    /// Старый справочник не должен разрешить чужие причины в этой форме.
    pub fn reasons_loaded(&mut self, ticket: Ticket, result: libsocial::Result<Vec<ReportType>>) {
        self.reasons.finish(ticket, result);
    }

    /// Даёт оболочке причину отказа ещё до нажатия кнопки отправки.
    pub fn check(&self) -> libsocial::Result<&ReportType> {
        let reason = self
            .reasons
            .get()
            .and_then(|reasons| {
                reasons
                    .iter()
                    .find(|r| !r.name.trim().is_empty() && Some(r.name.as_str()) == self.reason.as_deref())
            })
            .ok_or_else(|| Error::Other("Выберите причину жалобы.".into()))?;
        if reason.comment_required() && self.note.trim().is_empty() {
            return Err(Error::Other("Добавьте пояснение к жалобе.".into()));
        }
        Ok(reason)
    }

    /// Пока исход неизвестен, кнопку отправки нужно отключить.
    pub fn is_sending(&self) -> bool {
        self.sending.is_busy()
    }

    /// Подтверждение сервера заменяет форму сообщением об успехе.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Повторное нажатие не создаёт второй жалобы.
    pub fn start_send(&mut self) -> libsocial::Result<Option<(Ticket, ReportSend)>> {
        if self.done || self.is_sending() {
            return Ok(None);
        }
        let reason = self.check()?.name.clone();
        Ok(self.sending.start(()).map(|ticket| {
            (
                ticket,
                ReportSend {
                    target: self.target,
                    reason,
                    note: self.note.clone(),
                },
            )
        }))
    }

    /// После отказа повтор возможен вручную, читать отправленную жалобу негде.
    pub fn finish(&mut self, ticket: Ticket, result: libsocial::Result<()>) -> libsocial::Result<()> {
        if self.sending.finish(ticket).is_some() {
            result?;
            self.done = true;
        }
        Ok(())
    }
}

/// Вид и поля обращения фиксируются вместе, у каждого вида свои требования.
#[derive(Debug)]
pub struct TitleTicketSend(TicketType, TitleTicket);

impl TitleTicketSend {
    /// Клиент повторяет ту же проверку перед записью.
    pub async fn run(self, client: &Client) -> libsocial::Result<()> {
        client.report_title_error(&self.0, &self.1).await
    }
}

/// Сообщение об ошибке в тайтле использует виды из справочника каталога.
#[derive(Debug, Clone)]
pub struct TitleTicketForm {
    /// Оболочка берёт вид с описанием полей из `CatalogConstants::ticket_types`.
    pub ticket_type: Option<TicketType>,
    /// Незавершённое обращение можно исправить после отказа сервера.
    pub draft: TitleTicket,
    sending: Pending<()>,
    done: bool,
}

impl TitleTicketForm {
    /// Тайтл известен при открытии формы, вид ошибки выбирает пользователь.
    pub fn new(draft: TitleTicket) -> Self {
        Self {
            draft,
            ticket_type: None,
            sending: Pending(None),
            done: false,
        }
    }

    /// Проверка совпадает с клиентской, в том числе для минимальной длины текста.
    pub fn check(&self) -> libsocial::Result<&TicketType> {
        let kind = self
            .ticket_type
            .as_ref()
            .ok_or_else(|| Error::Other("Выберите вид ошибки.".into()))?;
        if let Some(problem) = self.draft.missing(kind) {
            return Err(Error::Other(problem));
        }
        Ok(kind)
    }

    /// Пока сервер отвечает, повторное нажатие создало бы дубль.
    pub fn is_sending(&self) -> bool {
        self.sending.is_busy()
    }

    /// Принятое обращение остаётся у модераторов.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Отправить можно только поля, удовлетворяющие требованиям выбранного вида.
    pub fn start_send(&mut self) -> libsocial::Result<Option<(Ticket, TitleTicketSend)>> {
        if self.done || self.is_sending() {
            return Ok(None);
        }
        let kind = self.check()?.clone();
        Ok(self
            .sending
            .start(())
            .map(|ticket| (ticket, TitleTicketSend(kind, self.draft.clone()))))
    }

    /// Подтверждение закрывает только свою форму, ошибка оставляет поля для повтора.
    pub fn finish(&mut self, ticket: Ticket, result: libsocial::Result<()>) -> libsocial::Result<()> {
        if self.sending.finish(ticket).is_some() {
            result?;
            self.done = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsocial::cards::TitleKind;
    use serde_json::json;

    fn report() -> ReportForm {
        let mut form = ReportForm::new(ReportTarget::Review(17));
        let (ticket, _) = form.start_reasons().unwrap();
        form.reasons_loaded(
            ticket,
            Ok(vec![
                serde_json::from_value(json!({
                    "id": 4, "name": "spam", "label": "Спам", "metadata": {"comment_required": true}
                }))
                .unwrap(),
                serde_json::from_value(json!({"id": 5, "name": "other"})).unwrap(),
            ]),
        );
        form.reason = Some("spam".into());
        form.note = "пояснение".into();
        form
    }

    #[test]
    fn report_validates_reason_and_required_note() {
        let mut form = report();
        form.reason = None;
        assert!(form.start_send().is_err());
        form.reason = Some("Спам".into());
        assert!(form.start_send().is_err());
        form.reason = Some("spam".into());
        form.note = "  ".into();
        assert!(form.start_send().is_err());
        assert!(!form.is_sending());
        form.reason = Some("other".into());
        assert!(form.start_send().unwrap().is_some());
    }

    #[test]
    fn report_handed_out_once() {
        let mut form = report();
        let (_, sent) = form.start_send().unwrap().unwrap();
        form.note.clear();
        assert_eq!(sent.target, ReportTarget::Review(17));
        assert_eq!((sent.reason.as_str(), sent.note.as_str()), ("spam", "пояснение"));
        assert!(form.start_send().unwrap().is_none());
    }

    #[test]
    fn report_success_refuses_resend() {
        let mut form = report();
        let (ticket, _) = form.start_send().unwrap().unwrap();
        form.finish(ticket, Ok(())).unwrap();
        assert!(form.is_done() && !form.is_sending());
        assert!(form.start_send().unwrap().is_none());
    }

    #[test]
    fn report_error_keeps_draft() {
        let mut form = report();
        let (ticket, _) = form.start_send().unwrap().unwrap();
        form.note.push('!');
        assert!(form.finish(ticket, Err(Error::NotFound)).is_err());
        assert!(!form.is_done() && !form.is_sending());
        let (_, retry) = form.start_send().unwrap().unwrap();
        assert_eq!((retry.reason.as_str(), retry.note.as_str()), ("spam", "пояснение!"));
    }

    #[test]
    fn stale_send_cannot_finish_retry() {
        let mut form = report();
        let (old, _) = form.start_send().unwrap().unwrap();
        form.finish(old, Err(Error::NotFound)).unwrap_err();
        let (current, _) = form.start_send().unwrap().unwrap();
        form.finish(old, Ok(())).unwrap();
        assert!(form.is_sending() && !form.is_done());
        form.finish(current, Ok(())).unwrap();
        assert!(form.is_done());
    }

    #[test]
    fn clone_drops_pending_report() {
        let mut form = report();
        let (ticket, _) = form.start_send().unwrap().unwrap();
        let mut copy = form.clone();
        assert!(!copy.is_sending());
        copy.finish(ticket, Ok(())).unwrap();
        assert!(!copy.is_done());
        assert!(copy.start_send().unwrap().is_some());
        assert!(form.is_sending());
    }

    #[test]
    fn title_ticket_uses_shared_required_fields() {
        let mut form = TitleTicketForm::new(TitleTicket::new(7, TitleKind::Manga));
        assert!(form.start_send().is_err());
        let kind = serde_json::from_value(json!({"id":"law_violation","fields":[{
            "name":"description", "label":"Описание", "required":true, "input":"text", "min":3
        }]}))
        .unwrap();
        form.draft.description = " аб ".into();
        let expected = form.draft.missing(&kind).unwrap();
        form.ticket_type = Some(kind);
        assert_eq!(form.start_send().unwrap_err().to_string(), expected);
        form.draft.description = "абв".into();
        let (ticket, send) = form.start_send().unwrap().unwrap();
        assert_eq!(send.1, form.draft);
        assert!(form.start_send().unwrap().is_none());
        form.finish(ticket, Err(Error::NotFound)).unwrap_err();
        let (retry, _) = form.start_send().unwrap().unwrap();
        form.finish(retry, Ok(())).unwrap();
        assert!(form.is_done() && form.start_send().unwrap().is_none());
    }
}
