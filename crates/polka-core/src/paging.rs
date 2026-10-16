//! Общее для экранов: список по страницам и раздел, который грузится один раз.
//!
//! Оба в сеть не ходят. Экран берёт у них метку запроса (`start`), оболочка
//! выполняет запрос на клиенте и отдаёт ответ обратно с меткой (`apply`,
//! `finish`). Так у любой оболочки одно поведение: второй запрос, пока не вернулся
//! первый, не уходит, ответ на устаревший запрос (сменили фильтр или обновили
//! раздел, пока грузилось) выбрасывается, запись, которую сервер прислал на двух
//! страницах, в списке одна.

use std::collections::HashSet;
use std::fmt::Display;

use libsocial::Page;

/// Метка запроса страницы: по ней список узнаёт устаревший ответ. Её удобно носить
/// в сообщении оболочки вместо самого запроса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket {
    generation: u64,
}

/// Записи по страницам без повторов. Повтор узнаётся по id записи.
#[derive(Debug, Clone)]
pub struct Listing<T> {
    items: Vec<T>,
    seen: HashSet<u64>,
    /// Следующая страница, `None` – дальше нет.
    next_page: Option<u32>,
    /// Запрос ушёл и ещё не вернулся.
    loading: bool,
    /// Растёт при каждом сбросе. Ответ со старым номером выбрасывается.
    generation: u64,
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
            next_page: Some(1),
            loading: false,
            generation: 0,
        }
    }

    /// Пустой список с первой страницы. Ответы на прежние запросы устарели.
    pub fn reset(&mut self) {
        self.generation += 1;
        self.items.clear();
        self.seen.clear();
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
        Some((
            Ticket {
                generation: self.generation,
            },
            page,
        ))
    }

    /// Ответ на запрос. Отдаёт записи, которые добавились в конец. Ответ на
    /// устаревший запрос не меняет ничего.
    pub fn apply<E>(&mut self, ticket: Ticket, result: Result<Page<T>, E>, id: impl Fn(&T) -> u64) -> Result<&[T], E> {
        if ticket.generation != self.generation {
            return Ok(&[]);
        }
        self.loading = false;
        let page = result?;
        self.next_page = match self.next_page {
            Some(current) if page.has_next => Some(current + 1),
            _ => None,
        };
        let start = self.items.len();
        for item in page.items {
            if self.seen.insert(id(&item)) {
                self.items.push(item);
            }
        }
        Ok(&self.items[start..])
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
#[derive(Debug, Clone, Default)]
pub struct Section<T> {
    state: SectionState<T>,
    /// Растёт при каждом сбросе. Ответ со старым номером выбрасывается.
    generation: u64,
}

impl<T> Section<T> {
    pub fn new() -> Section<T> {
        Section {
            state: SectionState::Idle,
            generation: 0,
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
                Some(Ticket {
                    generation: self.generation,
                })
            }
            SectionState::Loading | SectionState::Ready(_) => None,
        }
    }

    /// Ответ на запрос с этой меткой. Ответ на запрос, ушедший до сброса,
    /// выбрасывается, даже если раздел уже запросили снова.
    pub fn finish<E: Display>(&mut self, ticket: Ticket, result: Result<T, E>) {
        if ticket.generation != self.generation || !matches!(self.state, SectionState::Loading) {
            return;
        }
        self.state = match result {
            Ok(value) => SectionState::Ready(value),
            Err(e) => SectionState::Failed(e.to_string()),
        };
    }

    /// Загрузить заново при следующем `start`. Ответы на прежние запросы устарели.
    pub fn reset(&mut self) {
        self.generation += 1;
        self.state = SectionState::Idle;
    }

    /// Готовое значение без запроса, например то, что уже загрузила другая часть
    /// экрана. Ответы на прежние запросы устарели.
    pub fn set(&mut self, value: T) {
        self.generation += 1;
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
}
