//! Озвучки манги. Список уже содержит данные для просмотра, а при открытии
//! по прямой ссылке ту же запись приходится запрашивать отдельно.

use std::collections::HashMap;

use libsocial::media::MangaVoice;
use libsocial::{Client, Error, Page, Site};

use crate::paging::{Busy, Listing, Pending, Section, Ticket};
use crate::player::WATCHED_SHARE;

/// Сайт принимает в адресе списка полный путь тайтла.
#[derive(Debug)]
pub struct VoicesRequest(Site, String, u32);

impl VoicesRequest {
    /// Страница зафиксирована до передачи запроса оболочке.
    pub async fn run(self, client: &Client) -> libsocial::Result<Page<MangaVoice>> {
        client.manga_voices(self.0, &self.1, self.2).await
    }
}

/// Для прямой ссылки список может ещё не содержать нужной записи.
#[derive(Debug)]
pub struct VoiceRequest(u64);

impl VoiceRequest {
    /// Клиент проверяет вход и при выходе после выдачи метки.
    pub async fn run(self, client: &Client) -> libsocial::Result<MangaVoice> {
        client.manga_voice(self.0).await
    }
}

/// Для озвучки клиент выбирает качество и сервер из справочника манги.
#[derive(Debug)]
pub struct VoiceUrlRequest(MangaVoice, u64);

impl VoiceUrlRequest {
    /// Адрес нужен перед запуском, хранить его между просмотрами незачем.
    pub async fn run(self, client: &Client) -> libsocial::Result<Option<String>> {
        client.manga_voice_url(&self.0, self.1).await
    }
}

/// Просмотр относится к конкретной озвучке, даже если уже открыта другая.
#[derive(Debug)]
pub struct ViewedRequest(u64, u64);

impl ViewedRequest {
    /// Отметка уходит отдельно от запуска плеера.
    pub async fn run(self, client: &Client) -> libsocial::Result<()> {
        client.mark_manga_voice_viewed(self.0, self.1).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewState {
    Playable,
    Sent,
    Viewed,
}

/// Один экран принадлежит тайтлу и зрителю, поскольку отметки просмотра личные.
#[derive(Debug, Clone)]
pub struct Voices {
    site: Site,
    slug_url: String,
    title_id: u64,
    logged_in: bool,
    list: Listing<MangaVoice>,
    selected: Option<u64>,
    voice: Section<MangaVoice>,
    resolving: Pending<()>,
    marks: HashMap<u64, ViewState>,
    marking: Busy<()>,
}

impl Voices {
    /// Список читают по пути тайтла, а для отметки сайт требует числовой id.
    pub fn new(site: Site, slug_url: impl Into<String>, title_id: u64, logged_in: bool) -> Self {
        Self {
            site,
            slug_url: slug_url.into(),
            title_id,
            logged_in,
            list: Listing::new(),
            selected: None,
            voice: Section::new(),
            resolving: Pending(None),
            marks: HashMap::new(),
            marking: Busy::new(),
        }
    }

    /// Список можно показать и до входа в аккаунт.
    pub fn list(&self) -> &Listing<MangaVoice> {
        &self.list
    }

    /// Следующая страница нужна только после ответа на предыдущую.
    pub fn next_request(&mut self) -> Option<(Ticket, VoicesRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((ticket, VoicesRequest(self.site, self.slug_url.clone(), page)))
    }

    /// Запоздалая страница не снимает уже подтверждённую отметку просмотра.
    pub fn apply(&mut self, ticket: Ticket, result: libsocial::Result<Page<MangaVoice>>) -> libsocial::Result<()> {
        let added = self.list.apply(
            ticket,
            result.map(|mut page| {
                page.items
                    .retain(|v| v.id != 0 && (v.manga_id == 0 || v.manga_id == self.title_id));
                for voice in &mut page.items {
                    voice.is_viewed |= self.marks.get(&voice.id) == Some(&ViewState::Viewed);
                }
                page
            }),
            |v| v.id,
        )?;
        if self.voice.get().is_none()
            && let Some(id) = self.selected
            && let Some(row) = added.iter().find(|v| v.id == id)
        {
            self.voice.set(row.clone());
        }
        Ok(())
    }

    /// Строка списка заменяет отдельный запрос. Смена выбора отзывает и прежнюю ссылку на видео.
    pub fn choose(&mut self, id: u64) {
        if self.selected != Some(id) {
            self.selected = Some(id);
            self.resolving = Pending(None);
            if let Some(row) = self.list.find(|v| v.id == id) {
                self.voice.set(row.clone());
            } else {
                self.voice.reset();
            }
        }
    }

    /// По прямой ссылке гостю предлагают вход, пока записи нет в открытом списке.
    pub fn needs_login(&self) -> bool {
        !self.logged_in && self.selected.is_some() && self.voice.get().is_none()
    }

    /// Выбранную озвучку можно показать и при ошибке получения адреса видео.
    pub fn voice(&self) -> &Section<MangaVoice> {
        &self.voice
    }

    /// За пределами загруженных страниц запись по id доступна только после входа.
    pub fn start_voice(&mut self) -> Option<(Ticket, VoiceRequest)> {
        let id = self.selected?;
        if !self.logged_in {
            return None;
        }
        Some((self.voice.start()?, VoiceRequest(id)))
    }

    /// Чужая озвучка не должна попасть в плеер или в отметку этого тайтла.
    pub fn voice_loaded(&mut self, ticket: Ticket, result: libsocial::Result<MangaVoice>) {
        if !self.voice.is_loading() {
            return;
        }
        let unauthorized = matches!(result, Err(Error::Unauthorized));
        self.voice.finish(
            ticket,
            result.and_then(|mut voice| {
                if Some(voice.id) != self.selected || voice.id == 0 || voice.manga_id != self.title_id {
                    return Err(Error::Other("Пришла другая озвучка. Откройте нужную ещё раз.".into()));
                }
                voice.is_viewed |= self.marks.get(&voice.id) == Some(&ViewState::Viewed);
                Ok(voice)
            }),
        );
        if self.voice.is_loading() {
            return;
        }
        if unauthorized {
            self.logged_in = false;
        } else if let Some(voice) = self.voice.get().filter(|v| v.is_viewed) {
            self.confirm_viewed(voice.id);
        }
    }

    /// Пока ищется адрес, повторный запуск той же озвучки можно отключить.
    pub fn is_resolving(&self) -> bool {
        self.resolving.is_busy()
    }

    /// Для каждого запуска нужен свежий адрес с выбранным ограничением качества.
    pub fn start_url(&mut self, max_quality: u64) -> Option<(Ticket, VoiceUrlRequest)> {
        let voice = self.voice.get()?;
        Some((self.resolving.start(())?, VoiceUrlRequest(voice.clone(), max_quality)))
    }

    /// Плееру передают только принятый адрес. Для устаревшей метки запуск не нужен.
    pub fn url_loaded(
        &mut self,
        ticket: Ticket,
        result: libsocial::Result<Option<String>>,
    ) -> libsocial::Result<Option<String>> {
        if self.resolving.finish(ticket).is_none() {
            return Ok(None);
        }
        match result? {
            Some(url) if url.starts_with("https://") || url.starts_with("http://") => {
                if self.logged_in
                    && let Some(voice) = self.voice.get()
                {
                    if voice.is_viewed {
                        self.marks.insert(voice.id, ViewState::Viewed);
                    } else {
                        self.marks.entry(voice.id).or_insert(ViewState::Playable);
                    }
                }
                Ok(Some(url))
            }
            _ => Err(Error::Other(
                "Адрес видео недоступен. Выберите другую озвучку или повторите попытку.".into(),
            )),
        }
    }

    /// Оболочка возвращает id запущенного видео вместе с секундами плеера:
    /// после смены выбора старое событие не отметит новую озвучку.
    pub fn playback_progress(
        &mut self,
        voice_id: u64,
        position: f64,
        duration: f64,
    ) -> Option<(Ticket, ViewedRequest)> {
        if !self.logged_in
            || !duration.is_finite()
            || duration <= 0.0
            || !position.is_finite()
            || position < duration * WATCHED_SHARE
        {
            return None;
        }
        let state = self.marks.get_mut(&voice_id)?;
        if *state != ViewState::Playable || self.list.find(|v| v.id == voice_id).is_some_and(|v| v.is_viewed) {
            return None;
        }
        let ticket = self.marking.begin(voice_id, ())?;
        *state = ViewState::Sent;
        Some((ticket, ViewedRequest(self.title_id, voice_id)))
    }

    /// Ошибка отметки не прерывает видео, а частые события плеера не повторяют запись.
    pub fn viewed(&mut self, ticket: Ticket, result: libsocial::Result<()>) {
        if let Some((id, ())) = self.marking.end_ticket(ticket)
            && result.is_ok()
        {
            self.confirm_viewed(id);
        }
    }

    fn confirm_viewed(&mut self, id: u64) {
        self.marks.insert(id, ViewState::Viewed);
        if let Some(row) = self.list.find_mut(|v| v.id == id) {
            row.is_viewed = true;
        }
        if let Some(voice) = self.voice.get_mut().filter(|v| v.id == id) {
            voice.is_viewed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn voice(id: u64) -> MangaVoice {
        serde_json::from_value(json!({"id": id, "manga_id": 42})).unwrap()
    }

    fn voices(logged_in: bool) -> Voices {
        let mut screen = Voices::new(Site::MangaLib, "42--test", 42, logged_in);
        let (ticket, request) = screen.next_request().unwrap();
        assert_eq!(
            (request.0, request.1.as_str(), request.2),
            (Site::MangaLib, "42--test", 1)
        );
        let mut page = Page::empty();
        page.items = vec![voice(1), voice(2), voice(1)];
        page.has_next = true;
        screen.apply(ticket, Ok(page)).unwrap();
        screen.choose(1);
        screen
    }

    fn play(screen: &mut Voices) {
        let (ticket, _) = screen.start_url(720).unwrap();
        let url = "https://video.example/test";
        assert_eq!(
            screen.url_loaded(ticket, Ok(Some(url.into()))).unwrap().as_deref(),
            Some(url)
        );
    }

    #[test]
    fn pages_deduplicate_and_advance() {
        let mut screen = voices(true);
        assert_eq!(screen.list().items().len(), 2);
        let (ticket, request) = screen.next_request().unwrap();
        assert_eq!(request.2, 2);
        assert!(screen.next_request().is_none());
        screen.apply(ticket, Ok(Page::empty())).unwrap();
        assert!(!screen.list().has_next());
    }

    #[test]
    fn guest_needs_login_for_direct_voice() {
        let mut screen = voices(false);
        assert!(!screen.needs_login());
        play(&mut screen);
        assert!(screen.playback_progress(1, 99.0, 100.0).is_none());
        screen.choose(3);
        assert!(screen.needs_login());
        assert!(screen.start_voice().is_none());
        assert!(screen.start_url(720).is_none());
    }

    #[test]
    fn only_matching_unauthorized_changes_guest_state() {
        let mut screen = voices(true);
        screen.choose(3);
        let (ticket, _) = screen.start_voice().unwrap();
        screen.voice_loaded(Ticket::new(), Err(Error::Unauthorized));
        assert!(!screen.needs_login() && screen.voice().is_loading());
        screen.voice_loaded(ticket, Err(Error::Unauthorized));
        assert!(screen.needs_login() && !screen.voice().is_loading());
    }

    #[test]
    fn late_voice_url_is_dropped() {
        let mut screen = voices(true);
        let (old, _) = screen.start_url(720).unwrap();
        screen.choose(2);
        let (current, request) = screen.start_url(480).unwrap();
        assert_eq!((request.0.id, request.1), (2, 480));
        assert_eq!(
            screen
                .url_loaded(old, Ok(Some("https://video.example/1".into())))
                .unwrap(),
            None
        );
        assert!(screen.is_resolving());
        let url = "https://video.example/2";
        assert_eq!(
            screen.url_loaded(current, Ok(Some(url.into()))).unwrap().as_deref(),
            Some(url)
        );
    }

    #[test]
    fn missing_url_ends_resolution() {
        let mut screen = voices(true);
        let (ticket, _) = screen.start_url(720).unwrap();
        assert!(screen.url_loaded(ticket, Ok(None)).is_err());
        assert!(!screen.is_resolving());
        assert!(screen.start_url(480).is_some());
    }

    #[test]
    fn viewed_once_at_anime_threshold() {
        let mut screen = voices(true);
        screen.choose(3);
        let (load, _) = screen.start_voice().unwrap();
        screen.voice_loaded(load, Ok(voice(3)));
        play(&mut screen);
        screen.choose(2);
        assert!(screen.playback_progress(2, 95.0, 100.0).is_none());
        assert!(screen.playback_progress(3, 0.0, 0.0).is_none());
        assert!(screen.playback_progress(3, 89.9, 100.0).is_none());
        let (ticket, request) = screen.playback_progress(3, 90.0, 100.0).unwrap();
        assert_eq!((request.0, request.1), (42, 3));
        assert!(screen.playback_progress(3, 93.0, 100.0).is_none());
        screen.viewed(ticket, Ok(()));
        assert!(!screen.voice().get().unwrap().is_viewed);
        let (next, _) = screen.next_request().unwrap();
        let mut page = Page::empty();
        page.items.push(voice(3));
        screen.apply(next, Ok(page)).unwrap();
        screen.choose(3);
        assert!(screen.voice().get().unwrap().is_viewed);
        play(&mut screen);
        assert!(screen.playback_progress(3, 99.0, 100.0).is_none());
    }

    #[test]
    fn direct_viewed_flag_survives_late_page_and_reselection() {
        let mut screen = voices(true);
        let (page_ticket, _) = screen.next_request().unwrap();
        screen.choose(3);
        let (direct_ticket, _) = screen.start_voice().unwrap();
        let mut direct = voice(3);
        direct.is_viewed = true;
        screen.voice_loaded(direct_ticket, Ok(direct));
        assert_eq!(screen.marks.get(&3), Some(&ViewState::Viewed));

        let mut page = Page::empty();
        page.items.push(voice(3));
        screen.apply(page_ticket, Ok(page)).unwrap();
        screen.choose(1);
        screen.choose(3);
        assert!(screen.voice().get().unwrap().is_viewed);
        play(&mut screen);
        assert!(screen.playback_progress(3, 90.0, 100.0).is_none());
    }

    #[test]
    fn viewed_error_leaves_playback_alone() {
        let mut screen = voices(true);
        play(&mut screen);
        let (ticket, _) = screen.playback_progress(1, 95.0, 100.0).unwrap();
        screen.viewed(Ticket::new(), Ok(()));
        assert!(screen.marking.contains(1));
        assert!(!screen.voice().get().unwrap().is_viewed);
        screen.viewed(ticket, Err(Error::NotFound));
        assert!(!screen.marking.contains(1));
        assert!(!screen.voice().get().unwrap().is_viewed);
        play(&mut screen);
        assert!(screen.playback_progress(1, 99.0, 100.0).is_none());
    }

    #[test]
    fn clone_drops_voice_operations() {
        let mut screen = voices(true);
        play(&mut screen);
        let (mark, _) = screen.playback_progress(1, 95.0, 100.0).unwrap();
        let (url, _) = screen.start_url(720).unwrap();
        let (page, _) = screen.next_request().unwrap();
        let mut copy = screen.clone();
        assert!(!copy.marking.contains(1));
        assert!(screen.marking.contains(1));
        assert!(!copy.is_resolving() && !copy.list().is_loading());
        assert!(copy.start_url(720).is_some() && copy.next_request().is_some());
        assert!(copy.url_loaded(url, Err(Error::NotFound)).unwrap().is_none());
        copy.apply(page, Err(Error::NotFound)).unwrap();
        copy.viewed(mark, Ok(()));
        assert!(copy.is_resolving() && copy.list().is_loading());
        assert!(!copy.voice().get().unwrap().is_viewed);
        assert!(copy.playback_progress(1, 99.0, 100.0).is_none());
    }
}
