//! Общее для экранов: список по страницам и раздел, который грузится один раз.
//!
//! Оба в сеть не ходят. Экран берёт у них метку запроса (`start`), оболочка
//! выполняет запрос на клиенте и отдаёт ответ обратно с меткой (`apply`,
//! `finish`). Так у любой оболочки одно поведение: второй запрос, пока не вернулся
//! первый, не уходит, ответ на устаревший запрос (сменили фильтр или обновили
//! раздел, пока грузилось) выбрасывается, запись, которую сервер прислал на двух
//! страницах, в списке одна.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fmt::Display;
use std::sync::atomic::{AtomicU64, Ordering};

use libsocial::Page;

/// Метка запроса: по ней экран узнаёт устаревший или чужой ответ. Её удобно
/// носить в сообщении оболочки вместо самого запроса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u64);

impl Ticket {
    pub(crate) fn new() -> Self {
        // Ответ может прийти, когда оболочка уже заменила экран новым (открыли другой
        // диалог или профиль). Метки берутся из одного счётчика на весь процесс,
        // поэтому метка прежнего экрана новому не подойдёт.
        static GENERATION: AtomicU64 = AtomicU64::new(1);
        Self(GENERATION.fetch_add(1, Ordering::Relaxed))
    }
}

/// Записи по страницам без повторов. Повтор узнаётся по id записи.
#[derive(Debug)]
pub struct Listing<T> {
    items: Vec<T>,
    seen: HashSet<u64>,
    /// Наибольший id, пришедший со страниц сервера. Свои отправленные сообщения
    /// (`insert_new`) его не двигают: за ними на сервере могут быть сообщения,
    /// которых список не видел, и по ним одним дыру не заметить.
    max_page_id: Option<u64>,
    /// Следующая страница, `None` – дальше нет.
    next_page: Option<u32>,
    /// Запрос ушёл и ещё не вернулся.
    loading: bool,
    /// Метка поколения, новая при каждом сбросе. Ответ с другой меткой выбрасывается.
    generation: Ticket,
}

impl<T: Clone> Clone for Listing<T> {
    // Копия живёт сама по себе: ответ на запрос оригинала ей не подходит, и запроса
    // в пути она не ждёт.
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            seen: self.seen.clone(),
            max_page_id: self.max_page_id,
            next_page: self.next_page,
            loading: false,
            generation: Ticket::new(),
        }
    }
}

impl<T> Default for Listing<T> {
    fn default() -> Self {
        Listing::new()
    }
}

impl<T> Listing<T> {
    pub fn new() -> Listing<T> {
        Listing {
            items: Vec::new(),
            seen: HashSet::new(),
            max_page_id: None,
            next_page: Some(1),
            loading: false,
            generation: Ticket::new(),
        }
    }

    /// Пустой список с первой страницы. Ответы на прежние запросы устарели.
    pub fn reset(&mut self) {
        self.generation = Ticket::new();
        self.items.clear();
        self.seen.clear();
        self.max_page_id = None;
        self.next_page = Some(1);
        self.loading = false;
    }

    pub fn items(&self) -> &[T] {
        &self.items
    }

    pub fn has_next(&self) -> bool {
        self.next_page.is_some()
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Первая страница уже пришла.
    pub fn started(&self) -> bool {
        self.next_page != Some(1)
    }

    /// Метка и номер следующей страницы, если она есть и прежний запрос вернулся.
    /// После ошибки страница та же.
    pub fn start(&mut self) -> Option<(Ticket, u32)> {
        if self.loading {
            return None;
        }
        let page = self.next_page?;
        self.loading = true;
        Some((self.generation, page))
    }

    /// Ответ на запрос. Отдаёт записи, которые добавились в конец. Ответ на
    /// устаревший запрос не меняет ничего.
    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<T>, E>, id: impl Fn(&T) -> u64) -> Result<&[T], E> {
        let Some(page) = self.finish_page(ticket, result)? else {
            return Ok(&[]);
        };
        let start = self.items.len();
        for item in page.items {
            let key = id(&item);
            self.max_page_id = self.max_page_id.max(Some(key));
            if self.seen.insert(key) {
                self.items.push(item);
            }
        }
        Ok(&self.items[start..])
    }

    /// Общее у `apply` и `apply_ordered`: проверка метки и номер следующей страницы.
    /// `None` – ответ устарел.
    fn finish_page<E>(&mut self, ticket: Ticket, result: Result<Page<T>, E>) -> Result<Option<Page<T>>, E> {
        if ticket != self.generation {
            return Ok(None);
        }
        self.loading = false;
        let page = result?;
        self.next_page = match self.next_page {
            Some(current) if page.has_next => Some(current + 1),
            _ => None,
        };
        Ok(Some(page))
    }

    /// Ответ на запрос для списка, где записи стоят по убыванию id (сообщения).
    /// Каждая встаёт на своё место: после свежей первой страницы (`merge_fresh`)
    /// страницы на сервере сдвинулись, и в конец старые записи ставить нельзя.
    pub(crate) fn apply_ordered<E>(
        &mut self,
        ticket: Ticket,
        result: Result<Page<T>, E>,
        id: impl Fn(&T) -> u64,
    ) -> Result<(), E> {
        if let Some(page) = self.finish_page(ticket, result)? {
            self.insert_ordered_page(page, id);
        }
        Ok(())
    }

    pub fn find(&self, pred: impl Fn(&T) -> bool) -> Option<&T> {
        self.items.iter().find(|t| pred(t))
    }

    pub fn find_mut(&mut self, pred: impl Fn(&T) -> bool) -> Option<&mut T> {
        self.items.iter_mut().find(|t| pred(t))
    }

    /// Убирает запись. Если сервер пришлёт её снова на следующей странице, она не
    /// вернётся.
    pub fn remove(&mut self, pred: impl Fn(&T) -> bool) -> Option<T> {
        let at = self.items.iter().position(pred)?;
        Some(self.items.remove(at))
    }

    /// Убирает запись по id так, что она не вернётся, даже если сейчас её в списке
    /// нет.
    pub(crate) fn remove_id(&mut self, key: u64, id: impl Fn(&T) -> u64) {
        // Пока шло удаление, свежая страница могла начать листание заново и убрать
        // эту запись: без отметки она вернулась бы со следующей страницей.
        self.seen.insert(key);
        self.remove(|item| id(item) == key);
    }

    /// Метка для запроса свежей первой страницы поверх уже загруженного списка
    /// (новые сообщения диалога). Пока ответ не пришёл, листание идёт как шло.
    pub fn fresh_ticket(&self) -> Ticket {
        self.generation
    }

    /// Свежая страница по метке `fresh_ticket` для списков, где у новой записи id
    /// больше, а показываются они от новых к старым (сообщения). Записи, которых
    /// список ещё не видел, встают на место по id; виденные, в том числе удалённые и
    /// исправленные здесь, не трогаются. Если у свежей страницы есть продолжение, а
    /// её наименьший id больше всех id с прежних страниц, между ней и загруженным
    /// могла остаться дыра. Тогда загруженное убирается, листание идёт заново со
    /// второй страницы, а ответ на запрос, ушедший раньше, устаревает. Свои
    /// сообщения, вставленные `insert_new`, в этом сравнении не участвуют: за ними
    /// может прятаться дыра. Запоздавшая свежая страница, которая не новее
    /// загруженного, просто встаёт по id. Устаревший ответ, даже с ошибкой, не
    /// меняет ничего.
    pub fn merge_fresh<E>(
        &mut self,
        ticket: Ticket,
        result: Result<Page<T>, E>,
        id: impl Fn(&T) -> u64,
    ) -> Result<(), E> {
        if ticket != self.generation {
            return Ok(());
        }
        let page = result?;
        if page.has_next && (self.max_page_id.is_none() || page.items.iter().map(&id).min() > self.max_page_id) {
            // Убранные записи придут снова с дальних страниц, поэтому их id
            // забываются. Id удалённых здесь остаются, и они не вернутся.
            for old in self.items.drain(..) {
                self.seen.remove(&id(&old));
            }
            self.generation = Ticket::new();
            self.loading = false;
            self.next_page = Some(2);
        }
        self.insert_ordered_page(page, id);
        Ok(())
    }

    fn insert_ordered_page(&mut self, page: Page<T>, id: impl Fn(&T) -> u64) {
        for item in page.items {
            self.max_page_id = self.max_page_id.max(Some(id(&item)));
            self.insert_new(item, &id);
        }
    }

    /// Вставляет запись, которой список ещё не видел, на место по убыванию id.
    /// Годится только для списка, который уже стоит по убыванию id. `false`, если
    /// запись уже была (или её убрали).
    pub fn insert_new(&mut self, item: T, id: impl Fn(&T) -> u64) -> bool {
        let key = id(&item);
        if !self.seen.insert(key) {
            return false;
        }
        let at = self.items.partition_point(|t| id(t) > key);
        self.items.insert(at, item);
        true
    }

    /// Ставит записи в начало в данном порядке. Такие же записи, что уже были в
    /// списке, убираются с прежних мест.
    pub fn put_front(&mut self, fresh: impl IntoIterator<Item = T>, id: impl Fn(&T) -> u64) {
        let fresh: Vec<T> = fresh.into_iter().collect();
        let ids: HashSet<u64> = fresh.iter().map(&id).collect();
        self.items.retain(|t| !ids.contains(&id(t)));
        self.seen.extend(ids);
        self.items.splice(0..0, fresh);
    }
}

/// Состояние раздела.
#[derive(Debug, Clone, Default)]
pub enum SectionState<T> {
    /// Ещё не запрашивали.
    #[default]
    Idle,
    Loading,
    Ready(T),
    /// Не загрузился: текст ошибки для показа. `start` попробует снова, поэтому
    /// оболочка зовёт его по действию пользователя (открыл раздел, нажал «Повторить»),
    /// а не на каждой отрисовке.
    Failed(String),
}

/// Раздел, который грузится одним запросом: обложки, статистика, связанные.
#[derive(Debug)]
pub struct Section<T> {
    state: SectionState<T>,
    /// Метка поколения, новая при каждом сбросе. Ответ с другой меткой выбрасывается.
    generation: Ticket,
}

impl<T: Clone> Clone for Section<T> {
    // Копия ответа на запрос оригинала не дождётся, поэтому грузящийся раздел в
    // копии ещё не запрошен.
    fn clone(&self) -> Self {
        Self {
            state: if self.is_loading() {
                SectionState::Idle
            } else {
                self.state.clone()
            },
            generation: Ticket::new(),
        }
    }
}

impl<T> Default for Section<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Section<T> {
    pub fn new() -> Section<T> {
        Section {
            state: SectionState::Idle,
            generation: Ticket::new(),
        }
    }

    pub fn state(&self) -> &SectionState<T> {
        &self.state
    }

    /// Метка запроса, если пора запрашивать: раздел не загружен и не грузится.
    /// Раздел становится `Loading`.
    pub fn start(&mut self) -> Option<Ticket> {
        match self.state {
            SectionState::Idle | SectionState::Failed(_) => {
                self.state = SectionState::Loading;
                Some(self.generation)
            }
            SectionState::Loading | SectionState::Ready(_) => None,
        }
    }

    /// Ответ на запрос с этой меткой. Ответ на запрос, ушедший до сброса,
    /// выбрасывается, даже если раздел уже запросили снова.
    pub fn finish<E: Display>(&mut self, ticket: Ticket, result: Result<T, E>) {
        if ticket != self.generation || !matches!(self.state, SectionState::Loading) {
            return;
        }
        self.state = match result {
            Ok(value) => SectionState::Ready(value),
            Err(e) => SectionState::Failed(e.to_string()),
        };
    }

    /// Загрузить заново при следующем `start`. Ответы на прежние запросы устарели.
    pub fn reset(&mut self) {
        self.generation = Ticket::new();
        self.state = SectionState::Idle;
    }

    /// Готовое значение без запроса, например то, что уже загрузила другая часть
    /// экрана. Ответы на прежние запросы устарели.
    pub fn set(&mut self, value: T) {
        self.generation = Ticket::new();
        self.state = SectionState::Ready(value);
    }

    pub fn get(&self) -> Option<&T> {
        match &self.state {
            SectionState::Ready(value) => Some(value),
            _ => None,
        }
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        match &mut self.state {
            SectionState::Ready(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, SectionState::Loading)
    }

    /// Текст ошибки, если раздел не загрузился.
    pub fn error(&self) -> Option<&str> {
        match &self.state {
            SectionState::Failed(e) => Some(e),
            _ => None,
        }
    }
}

/// Повторное удаление уже достигло цели, если сервер больше не находит запись.
pub(crate) fn deleted(result: libsocial::Result<()>) -> libsocial::Result<()> {
    match result {
        Err(libsocial::Error::NotFound) => Ok(()),
        other => other,
    }
}

/// Записи, над которыми идёт действие. Второе действие над той же записью не
/// начинается, пока первое не вернулось.
#[derive(Debug)]
pub(crate) struct Busy<A>(HashMap<u64, (Ticket, A)>);

impl<A> Clone for Busy<A> {
    fn clone(&self) -> Self {
        // Ответы на действия оригинала в копию не придут.
        Self::new()
    }
}

impl<A> Busy<A> {
    pub(crate) fn new() -> Self {
        Self(HashMap::new())
    }

    pub(crate) fn begin(&mut self, id: u64, action: A) -> Option<Ticket> {
        if let Entry::Vacant(entry) = self.0.entry(id) {
            let ticket = Ticket::new();
            entry.insert((ticket, action));
            Some(ticket)
        } else {
            None
        }
    }

    pub(crate) fn end(&mut self, ticket: Ticket, id: u64) -> Option<A> {
        self.end_if(ticket, id, |_| true)
    }

    /// Находит и завершает действие по метке, чтобы оболочке не пришлось возвращать id записи.
    pub(crate) fn end_ticket(&mut self, ticket: Ticket) -> Option<(u64, A)> {
        let id = self
            .0
            .iter()
            .find_map(|(&id, (pending, _))| (*pending == ticket).then_some(id))?;
        self.end(ticket, id).map(|action| (id, action))
    }

    /// Завершает действие над записью, если метка его и оно подходит под условие.
    /// Ответ на чужое действие оставляет запись занятой своим.
    pub(crate) fn end_if(&mut self, ticket: Ticket, id: u64, matches_action: impl FnOnce(&A) -> bool) -> Option<A> {
        if let Entry::Occupied(entry) = self.0.entry(id)
            && entry.get().0 == ticket
            && matches_action(&entry.get().1)
        {
            return Some(entry.remove().1);
        }
        None
    }

    /// Копия экрана возвращает прежние значения записей, для которых ответ ещё в пути.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (u64, &A)> {
        self.0.iter().map(|(&id, (_, action))| (id, action))
    }

    pub(crate) fn contains(&self, id: u64) -> bool {
        self.0.contains_key(&id)
    }
}

/// Одно действие в пути и его метка. Копия экрана ничего не ждёт: ответ на
/// запрос оригинала ей не подходит.
#[derive(Debug)]
pub(crate) struct Pending<T>(pub(crate) Option<(Ticket, T)>);

impl<T> Clone for Pending<T> {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl<T> Pending<T> {
    pub(crate) fn start(&mut self, value: T) -> Option<Ticket> {
        if self.0.is_some() {
            return None;
        }
        let ticket = Ticket::new();
        self.0 = Some((ticket, value));
        Some(ticket)
    }

    pub(crate) fn finish(&mut self, ticket: Ticket) -> Option<T> {
        self.0
            .take_if(|(pending, _)| *pending == ticket)
            .map(|(_, value)| value)
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.0.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(ids: &[u64], has_next: bool) -> Page<u64> {
        let mut page = Page::empty();
        page.items = ids.to_vec();
        page.has_next = has_next;
        page
    }

    #[test]
    fn busy_ends_only_the_entry_with_the_matching_ticket() {
        let mut busy = Busy::new();
        let a = busy.begin(6, true).unwrap();
        let b = busy.begin(7, false).unwrap();
        assert_eq!(busy.end_ticket(Ticket::new()), None);
        assert_eq!(busy.end_ticket(b), Some((7, false)));
        assert!(!busy.contains(7));
        assert_eq!(busy.end_ticket(a), Some((6, true)));
        assert!(!busy.contains(6));
    }

    #[test]
    fn listing_pages_without_repeats_and_drops_stale() {
        let mut list: Listing<u64> = Listing::new();
        let (t1, p1) = list.start().unwrap();
        assert_eq!(p1, 1);
        assert!(list.start().is_none());
        assert_eq!(list.apply::<()>(t1, Ok(page(&[1, 2], true)), |x| *x).unwrap(), &[1, 2]);
        assert!(list.started());

        let (t2, p2) = list.start().unwrap();
        assert_eq!(p2, 2);
        assert!(list.apply(t2, Err("сеть"), |x| *x).is_err());
        let (t2, p2) = list.start().unwrap();
        assert_eq!(p2, 2);
        assert_eq!(list.apply::<()>(t2, Ok(page(&[2, 3], false)), |x| *x).unwrap(), &[3]);
        assert!(!list.has_next());

        list.put_front([9, 3], |x| *x);
        assert_eq!(list.items(), &[9, 3, 1, 2]);
        assert_eq!(list.remove(|x| *x == 1), Some(1));

        let (stale, _) = {
            list.reset();
            list.start().unwrap()
        };
        list.reset();
        assert!(
            list.apply::<()>(stale, Ok(page(&[5], false)), |x| *x)
                .unwrap()
                .is_empty()
        );
        assert!(list.items().is_empty());
    }

    #[test]
    fn fresh_pages_keep_order_and_skip_known() {
        let mut list: Listing<u64> = Listing::new();
        let early = list.fresh_ticket();
        let (t, _) = list.start().unwrap();
        // Свежая страница пришла раньше первой: не теряется.
        list.merge_fresh::<()>(early, Ok(page(&[10, 9], false)), |x| *x)
            .unwrap();
        list.apply::<()>(t, Ok(page(&[9, 8, 7], true)), |x| *x).unwrap();
        assert_eq!(list.items(), &[10, 9, 8, 7]);
        list.remove(|x| *x == 8);
        // Два ответа вперемешку: старый после нового ничего не ломает и удалённое
        // не возвращает.
        let fresh = list.fresh_ticket();
        list.merge_fresh::<()>(fresh, Ok(page(&[12, 11, 10], false)), |x| *x)
            .unwrap();
        list.merge_fresh::<()>(fresh, Ok(page(&[10, 9, 8], false)), |x| *x)
            .unwrap();
        assert_eq!(list.items(), &[12, 11, 10, 9, 7]);
        assert!(!list.insert_new(11, |x| *x));
        // После сброса прежняя метка не действует, даже с ошибкой.
        list.reset();
        assert_eq!(list.merge_fresh(fresh, Err("сеть"), |x| *x), Ok(()));
        assert!(list.items().is_empty());
    }

    #[test]
    fn late_disjoint_fresh_page_keeps_newer_rows() {
        let mut list = Listing::new();
        let late = list.fresh_ticket();
        let (first, _) = list.start().unwrap();
        list.apply::<()>(first, Ok(page(&[8, 7], false)), |id| *id).unwrap();
        let fresh = list.fresh_ticket();
        list.merge_fresh::<()>(fresh, Ok(page(&[9, 8], true)), |id| *id)
            .unwrap();
        list.merge_fresh::<()>(late, Ok(page(&[4, 3], true)), |id| *id).unwrap();
        assert_eq!(list.items(), &[9, 8, 7, 4, 3]);
        assert!(!list.has_next());
    }

    #[test]
    fn listing_removed_item_does_not_come_back() {
        let mut list: Listing<u64> = Listing::new();
        let (t, _) = list.start().unwrap();
        list.apply::<()>(t, Ok(page(&[1, 2], true)), |x| *x).unwrap();
        list.remove(|x| *x == 2);
        let (t, _) = list.start().unwrap();
        assert_eq!(list.apply::<()>(t, Ok(page(&[2, 3], false)), |x| *x).unwrap(), &[3]);
        assert_eq!(list.items(), &[1, 3]);
    }

    #[test]
    fn section_loads_once_and_retries_after_failure() {
        let mut s: Section<u32> = Section::new();
        let t = s.start().unwrap();
        assert!(s.start().is_none());
        s.finish::<&str>(t, Err("нет сети"));
        assert_eq!(s.error(), Some("нет сети"));
        let t = s.start().unwrap();
        s.finish::<&str>(t, Ok(7));
        assert_eq!(s.get(), Some(&7));
        assert!(s.start().is_none());
    }

    #[test]
    fn section_drops_answer_sent_before_reset() {
        let mut s: Section<u32> = Section::new();
        let old = s.start().unwrap();
        // Обновили раздел, пока первый запрос был в пути, и запросили снова.
        s.reset();
        let new = s.start().unwrap();
        s.finish::<&str>(old, Ok(1));
        assert!(s.is_loading());
        s.finish::<&str>(new, Ok(2));
        assert_eq!(s.get(), Some(&2));
        s.set(3);
        s.finish::<&str>(new, Ok(4));
        assert_eq!(s.get(), Some(&3));
    }

    #[test]
    fn replacement_lists_and_sections_reject_foreign_tickets() {
        let mut a = Listing::<u64>::new();
        let (old, _) = a.start().unwrap();
        for mut b in [Listing::default(), a.clone()] {
            let (own, _) = b.start().unwrap();
            b.apply::<()>(old, Ok(page(&[1], false)), |id| *id).unwrap();
            assert!(b.is_loading() && b.items().is_empty());
            b.apply::<()>(own, Ok(page(&[2], false)), |id| *id).unwrap();
            assert_eq!(b.items(), &[2]);
        }
        let mut a = Section::<u64>::new();
        let old = a.start().unwrap();
        for mut b in [Section::default(), a.clone()] {
            let own = b.start().unwrap();
            b.finish::<&str>(old, Ok(1));
            assert!(b.is_loading());
            b.finish::<&str>(own, Ok(2));
            assert_eq!(b.get(), Some(&2));
        }
    }
}
