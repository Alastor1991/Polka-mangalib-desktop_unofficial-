//! Обмены картами и история экземпляров. После записи оболочка запрашивает
//! сброшенные разделы даже при ошибке: карты уже могли перейти другому игроку.

use std::collections::{BTreeSet, HashMap, HashSet};

use libsocial::cards::{
    BuyLot, CardConstants, CardHistoryEntry, CardHistoryOptions, CardHistoryQuery, CardInstanceHistory, CardMarket,
    CardMarketTab, ChaosCardsQuery, ChaosExchange, ChaosRecipe, ChaosResult, DirectTrade, InventoryItem, MarketItem,
    MarketLot, MarketPage, MarketQuery, Offer, OrderDirection, OrderSection, SellGive, SellLot, TradeOrder,
    TradeSummary, WantMode,
};
use libsocial::{Client, Error, Page, Result};
use serde_json::Value;

use crate::cards::ConstantsRequest;
use crate::paging::{Busy, Listing, Pending, Section, Ticket};

/// Страница и условия рынка фиксируются до передачи запроса оболочке.
#[derive(Debug)]
pub struct MarketRequest(MarketQuery);

impl MarketRequest {
    /// Вместе со строками приходят допустимые фильтры текущей вкладки.
    pub async fn run(self, client: &Client) -> Result<MarketPage> {
        client.trade_market(&self.0).await
    }
}

/// У каждой вкладки карты собственные цены и границы страниц.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardMarketRequest {
    id: u64,
    tab: CardMarketTab,
    available: bool,
    page: u32,
}

impl CardMarketRequest {
    /// Ответ целиком относится к одной странице раздела карты.
    pub async fn run(self, client: &Client) -> Result<CardMarket> {
        client
            .trade_market_card(self.id, self.tab, self.available, self.page)
            .await
    }
}

/// Подробности лота содержат условия немедленного обмена.
#[derive(Debug)]
pub struct LotRequest(u64);

impl LotRequest {
    /// Доступность обмена зависит от текущего инвентаря игрока.
    pub async fn run(self, client: &Client) -> Result<MarketLot> {
        client.market_lot(self.0).await
    }
}

/// Участники и статус берутся из подробного заказа.
#[derive(Debug)]
pub struct OrderRequest(u64);

impl OrderRequest {
    /// Один адрес обслуживает и лоты, и прямые обмены.
    pub async fn run(self, client: &Client) -> Result<TradeOrder> {
        client.trade_order(self.0).await
    }
}

fn checked_order(id: Option<u64>, result: Result<TradeOrder>) -> Result<TradeOrder> {
    result.and_then(|order| {
        if order.id != 0 && Some(order.id) == id {
            Ok(order)
        } else {
            Err(Error::Other("Пришёл другой заказ. Обновите страницу.".into()))
        }
    })
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn distinct_instances(give: &[u64], receive: &[u64]) -> bool {
    let mut seen = HashSet::new();
    give.iter().chain(receive).all(|&id| id != 0 && seen.insert(id))
}

fn available_instance(lot: &MarketLot, id: u64) -> bool {
    lot.matching_inventory
        .iter()
        .any(|row| row.id == id && row.exchangeable && !row.locked && !row.user_locked)
}

fn quantity_matches(side: &Value, ids: &[u64]) -> bool {
    side.get("required_quantity")
        .is_none_or(|n| number(n) == Some(ids.len() as u64))
}

fn pool_contains(side: &Value, picks: &[u64]) -> bool {
    picks.is_empty()
        || side["items"].as_array().is_some_and(|rows| {
            picks.iter().all(|id| {
                rows.iter().any(|row| {
                    let instance = row.get("item_user_id").or_else(|| row.get("id")).unwrap_or(row);
                    number(instance) == Some(*id)
                })
            })
        })
}

#[derive(Debug)]
enum Write {
    AcceptLot(u64, Vec<u64>, Vec<u64>),
    Offer(u64, Offer),
    CancelLot(u64),
    AcceptOffer(u64),
    DeclineOffer(u64),
    AcceptDirect(u64),
    DeclineDirect(u64),
    CancelDirect(u64),
}

/// Право на действие проверено экраном. Шаг расходуется при отправке.
#[derive(Debug)]
pub struct TradeStep(Write);

impl TradeStep {
    /// Произвольное тело ответа не годится для восстановления нового состояния заказа.
    pub async fn run(self, client: &Client) -> Result<Value> {
        match self.0 {
            Write::AcceptLot(id, give, receive) => client.accept_market_lot(id, &give, &receive).await,
            Write::Offer(id, offer) => client.offer_to_lot(id, &offer).await,
            Write::CancelLot(id) => client.cancel_lot(id).await,
            Write::AcceptOffer(id) => client.accept_offer(id).await,
            Write::DeclineOffer(id) => client.decline_offer(id).await,
            Write::AcceptDirect(id) => client.accept_direct_trade(id).await,
            Write::DeclineDirect(id) => client.decline_direct_trade(id).await,
            Write::CancelDirect(id) => client.cancel_direct_trade(id).await,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    Lot(u64),
    Order(u64),
}

impl Detail {
    fn id(self) -> u64 {
        match self {
            Self::Lot(id) | Self::Order(id) => id,
        }
    }
}

/// Рынок вместе с открытыми подробностями: обмен меняет и заказ, и счётчики в выдаче.
#[derive(Debug)]
pub struct Market {
    query: MarketQuery,
    list: Listing<MarketItem>,
    // Числовой ключ Listing должен различать строки «card:1» и «condition:1».
    keys: HashMap<String, u64>,
    metadata: Option<MarketPage>,
    card_query: Option<CardMarketRequest>,
    card: Section<CardMarket>,
    detail: Option<Detail>,
    lot: Section<MarketLot>,
    order: Section<TradeOrder>,
    busy: Busy<()>,
    refreshing: bool,
}

impl Clone for Market {
    fn clone(&self) -> Self {
        let mut copy = Self {
            query: self.query.clone(),
            list: self.list.clone(),
            keys: self.keys.clone(),
            metadata: self.metadata.clone(),
            card_query: self.card_query.clone(),
            card: self.card.clone(),
            detail: self.detail,
            lot: self.lot.clone(),
            order: self.order.clone(),
            busy: self.busy.clone(),
            refreshing: self.refreshing,
        };
        if self.is_busy() {
            copy.invalidate_write();
        }
        copy
    }
}

impl Market {
    /// Ссылка может открыть рынок с уже выбранной вкладкой.
    pub fn new(query: MarketQuery) -> Self {
        Self {
            query,
            list: Listing::new(),
            keys: HashMap::new(),
            metadata: None,
            card_query: None,
            card: Section::new(),
            detail: None,
            lot: Section::new(),
            order: Section::new(),
            busy: Busy::new(),
            refreshing: false,
        }
    }

    /// Номер страницы принадлежит списку, даже если оболочка передала его в фильтре.
    pub fn set_filter(&mut self, query: MarketQuery) {
        let old = &self.query;
        if old.tab != query.tab
            || old.sort != query.sort
            || old.sort_direction != query.sort_direction
            || old.status != query.status
            || old.my_section != query.my_section
            || old.offers_section != query.offers_section
            || old.available_for_me != query.available_for_me
            || old.animated_only != query.animated_only
            || old.text != query.text
            || old.extra != query.extra
        {
            self.query = query;
            self.reset_list();
        }
    }

    fn reset_list(&mut self) {
        self.list.reset();
        self.keys.clear();
        self.metadata = None;
    }

    /// Обновление после закрытия формы сохраняет текущие фильтры и адреса.
    pub fn reload(&mut self) {
        if self.is_busy() {
            return;
        }
        self.reset_list();
        self.card.reset();
        self.lot.reset();
        self.order.reset();
    }

    /// Строки сохраняют порядок сайта при загрузке следующих страниц.
    pub fn list(&self) -> &Listing<MarketItem> {
        &self.list
    }

    /// Последняя принятая страница без строк: сводка, фильтры, вкладка и пагинация.
    /// Сами строки доступны через `list`.
    pub fn metadata(&self) -> Option<&MarketPage> {
        self.metadata.as_ref()
    }

    /// Пока идёт обмен, чтение могло бы вернуть прежние счётчики.
    pub fn next_request(&mut self) -> Option<(Ticket, MarketRequest)> {
        if self.is_busy() {
            return None;
        }
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            MarketRequest(MarketQuery {
                page,
                ..self.query.clone()
            }),
        ))
    }

    /// Строки и сводка меняются по одной метке, даже если страница пуста.
    /// Сводка другой вкладки не подтверждает обновление, поэтому ту же страницу можно запросить снова.
    pub fn apply(&mut self, ticket: Ticket, result: Result<MarketPage>) -> Result<()> {
        if ticket != self.list.fresh_ticket() || !self.list.is_loading() {
            return Ok(());
        }
        let page = result.and_then(|mut data| {
            if !data.tab.is_empty() && data.tab != self.query.tab.as_str() {
                return Err(Error::Other("Пришла другая вкладка рынка. Обновите страницу.".into()));
            }
            let items = std::mem::take(&mut data.items);
            for row in &items {
                let next = self.keys.len() as u64;
                self.keys.entry(row.id.clone()).or_insert(next);
            }
            let current = data.pagination.page.max(data.pagination.current_page);
            let has_next = data.pagination.has_next_page || (current > 0 && current < data.pagination.last_page);
            self.metadata = Some(data);
            Ok(Page {
                items,
                has_next,
                ..Page::empty()
            })
        });
        self.list.apply(ticket, page, |row| self.keys[&row.id])?;
        self.check_refresh();
        Ok(())
    }

    /// У карты страницы переключаются целиком. Закрытая карта больше не требует обновления.
    pub fn set_card(&mut self, id: Option<u64>, tab: CardMarketTab, available: bool, page: u32) {
        let query = id.map(|id| CardMarketRequest {
            id,
            tab,
            available,
            page: page.max(1),
        });
        if self.card_query != query {
            self.card_query = query;
            self.card.reset();
            self.check_refresh();
        }
    }

    /// Цены, лоты и ошибка чтения относятся к выбранной карте.
    pub fn card(&self) -> &Section<CardMarket> {
        &self.card
    }

    /// Если карточка закрыта, отдельный запрос цен не нужен.
    pub fn start_card(&mut self) -> Option<(Ticket, CardMarketRequest)> {
        if self.is_busy() {
            return None;
        }
        let query = self.card_query.clone()?;
        Some((self.card.start()?, query))
    }

    /// Ошибка идентичности завершает чтение и позволяет повторить его явно.
    /// Если сервер указал вкладку, она должна совпасть с запросом: у каждой вкладки свои лоты.
    pub fn card_loaded(&mut self, ticket: Ticket, result: Result<CardMarket>) {
        self.card.finish(
            ticket,
            result.and_then(|market| {
                if let Some(query) = &self.card_query {
                    if market.card.as_ref().is_some_and(|c| c.id != query.id) {
                        return Err(Error::Other("Пришла другая карта. Обновите страницу.".into()));
                    }
                    let tab = match query.tab {
                        CardMarketTab::Offers => "offers",
                        CardMarketTab::Wants => "wants",
                        CardMarketTab::Mine => "mine",
                    };
                    if !market.tab.is_empty() && market.tab != tab {
                        return Err(Error::Other("Пришла другая вкладка карты. Обновите страницу.".into()));
                    }
                }
                Ok(market)
            }),
        );
        self.check_refresh();
    }

    fn open(&mut self, detail: Detail) -> bool {
        if detail.id() == 0 || self.is_busy() {
            return false;
        }
        if self.detail != Some(detail) {
            self.detail = Some(detail);
            self.lot.reset();
            self.order.reset();
        }
        true
    }

    /// Условия приёма лота запрашиваются от лица текущего игрока.
    pub fn open_lot(&mut self, id: u64) -> bool {
        self.open(Detail::Lot(id))
    }

    /// Для действий автора нужны текущие предложения именно этого заказа.
    pub fn open_order(&mut self, id: u64) -> bool {
        self.open(Detail::Order(id))
    }

    /// Раздел хранит условия, с которыми игрок соглашался на обмен.
    pub fn lot(&self) -> &Section<MarketLot> {
        &self.lot
    }

    /// Предложения для кнопок автора приходят в подробностях заказа.
    pub fn order(&self) -> &Section<TradeOrder> {
        &self.order
    }

    /// После записи условия лота могли измениться целиком.
    pub fn start_lot(&mut self) -> Option<(Ticket, LotRequest)> {
        let Detail::Lot(id) = self.detail? else { return None };
        if self.is_busy() {
            return None;
        }
        Some((self.lot.start()?, LotRequest(id)))
    }

    /// Даже ответ с чужим id освобождает свою метку чтения.
    pub fn lot_loaded(&mut self, ticket: Ticket, result: Result<MarketLot>) {
        self.lot.finish(
            ticket,
            result.and_then(|lot| {
                if self.detail == Some(Detail::Lot(lot.id)) {
                    Ok(lot)
                } else {
                    Err(Error::Other("Пришёл другой лот. Обновите страницу.".into()))
                }
            }),
        );
    }

    /// После решения по предложению нужен заказ со всем списком предложений.
    pub fn start_order(&mut self) -> Option<(Ticket, OrderRequest)> {
        let Detail::Order(id) = self.detail? else { return None };
        if self.is_busy() {
            return None;
        }
        Some((self.order.start()?, OrderRequest(id)))
    }

    /// Чужой заказ не даёт права распоряжаться предложениями.
    pub fn order_loaded(&mut self, ticket: Ticket, result: Result<TradeOrder>) {
        self.order
            .finish(ticket, checked_order(self.detail.map(Detail::id), result));
    }

    /// Все кнопки открытого лота или заказа делят одну запись в пути.
    pub fn is_busy(&self) -> bool {
        self.detail.is_some_and(|d| self.busy.contains(d.id()))
    }

    fn begin(&mut self, write: Write) -> Option<(Ticket, TradeStep)> {
        if self.refreshing {
            return None;
        }
        Some((self.busy.begin(self.detail?.id(), ())?, TradeStep(write)))
    }

    fn active_lot(&self) -> Option<&MarketLot> {
        self.lot
            .get()
            .filter(|lot| !lot.is_guest && !lot.is_own && lot.status == "active")
    }

    /// Немедленный обмен требует подходящих свободных экземпляров и точного выбора из пула.
    pub fn accept_lot(&mut self, give: Vec<u64>, receive: Vec<u64>) -> Option<(Ticket, TradeStep)> {
        let lot = self.active_lot()?;
        if !lot.can_accept
            || give.is_empty()
            || !distinct_instances(&give, &receive)
            || !quantity_matches(&lot.give, &give)
            || !quantity_matches(&lot.receive, &receive)
            || !pool_contains(&lot.receive, &receive)
            || !give.iter().all(|&id| available_instance(lot, id))
        {
            return None;
        }
        self.begin(Write::AcceptLot(lot.id, give, receive))
    }

    /// Предложение адресуется заказу из лота. Оно может требовать решения автора.
    /// Для лота на покупку сверяем экземпляр со свежим инвентарём: его могли заблокировать или передать.
    pub fn offer(&mut self, offer: Offer) -> Option<(Ticket, TradeStep)> {
        let lot = self.active_lot()?;
        let order = lot.representative_order.as_ref();
        let (direction, give, picks) = match &offer {
            Offer::ForBuyLot {
                wanted_item_user_id,
                selected_pool_item_user_ids,
            } => {
                if !available_instance(lot, *wanted_item_user_id) {
                    return None;
                }
                (
                    "buy",
                    std::slice::from_ref(wanted_item_user_id),
                    selected_pool_item_user_ids,
                )
            }
            Offer::ForSellLot {
                offer_item_user_ids,
                selected_pool_item_user_ids,
            } => ("sell", offer_item_user_ids.as_slice(), selected_pool_item_user_ids),
        };
        let pool_picks = order.and_then(|o| o.get("pool_pick_count")).filter(|n| !n.is_null());
        // При продаже одного экземпляра сайт отправляет предложение без выбора из пула.
        let selects_pool = direction == "buy"
            || !picks.is_empty()
            || lot.receive["items"].as_array().is_some_and(|rows| rows.len() > 1);
        if order
            .and_then(|o| o["direction"].as_str())
            .is_some_and(|d| d != direction)
            || pool_picks.is_some_and(|n| number(n) != Some(picks.len() as u64))
            || (selects_pool && !quantity_matches(&lot.receive, picks))
            || order
                .and_then(|o| number(&o["min_offer_quantity"]))
                .is_some_and(|min| (give.len() as u64) < min)
            || give.is_empty()
            || !distinct_instances(give, picks)
            || !pool_contains(&lot.receive, picks)
        {
            return None;
        }
        let id = match order.and_then(|order| order.get("id")) {
            Some(value) => number(value).filter(|&id| id != 0)?,
            None => lot.id,
        };
        self.begin(Write::Offer(id, offer))
    }

    fn own_order(&self, viewer: u64) -> Option<&TradeOrder> {
        self.order.get().filter(|o| {
            viewer != 0
                && o.kind == "market_listing"
                && o.status == "active"
                && o.user_id.or_else(|| o.user.as_ref().map(|u| u.id)) == Some(viewer)
        })
    }

    /// Снять лот может его автор, пока заказ активен.
    pub fn cancel_lot(&mut self, viewer: u64) -> Option<(Ticket, TradeStep)> {
        let id = self.own_order(viewer)?.id;
        self.begin(Write::CancelLot(id))
    }

    /// Выбранное предложение должно ещё принадлежать открытому заказу.
    pub fn decide_offer(&mut self, viewer: u64, offer_id: u64, accept: bool) -> Option<(Ticket, TradeStep)> {
        let order = self.own_order(viewer)?;
        if offer_id == 0
            || !order.offers.iter().any(|o| {
                number(&o["id"]) == Some(offer_id)
                    && o.get("status")
                        .is_none_or(|s| matches!(s.as_str(), Some("pending" | "active")))
            })
        {
            return None;
        }
        self.begin(if accept {
            Write::AcceptOffer(offer_id)
        } else {
            Write::DeclineOffer(offer_id)
        })
    }

    fn check_refresh(&mut self) {
        if self.list.started() && (self.card_query.is_none() || self.card.get().is_some()) {
            self.refreshing = false;
        }
    }

    fn invalidate_write(&mut self) {
        self.reload();
        self.refreshing = true;
    }

    /// При любом своём ответе оболочка перечитывает список, открытую карту и подробности.
    pub fn finish(&mut self, ticket: Ticket, result: Result<Value>) -> Result<()> {
        if self.busy.end_ticket(ticket).is_none() {
            return Ok(());
        }
        self.invalidate_write();
        result.map(drop)
    }
}

/// Черновик сохраняет параметры сайта, в том числе ещё не известные ядру поля лота.
#[derive(Debug, Clone)]
pub enum TradeDraft {
    /// Игрок предлагает пул за карту на выбранных условиях.
    Buy(BuyLot),
    /// Игрок выставляет экземпляр или пул и ждёт предложений.
    Sell(SellLot),
    /// Адресат увидит указанные экземпляры обеих сторон.
    Direct(DirectTrade),
}

fn valid_pool(picks: u32, ids: &[u64]) -> bool {
    picks > 0 && picks as usize <= ids.len() && distinct_instances(ids, &[])
}

impl TradeDraft {
    /// Ошибка указывает, какое поле нужно поправить до отправки.
    pub fn validate(&self, viewer: u64) -> Result<()> {
        let error = |message: &str| Error::Other(message.into());
        let (comment, extra) = match self {
            Self::Buy(lot) => {
                let wanted = match lot.want_mode {
                    WantMode::ExactCard => lot.wanted_canonical_card_id.is_some_and(|id| id != 0),
                    WantMode::RankInTitle => {
                        lot.wanted_rank.is_some() && lot.wanted_title.is_some_and(|(_, id)| id != 0)
                    }
                    WantMode::AnyRank => lot.wanted_rank.is_some(),
                };
                if !wanted {
                    return Err(error("Заполните условие для выбранного способа обмена."));
                }
                if lot.wanted_quantity == 0 {
                    return Err(error("Укажите количество карт, которые хотите получить."));
                }
                if !valid_pool(lot.pool_pick_count, &lot.pool_item_user_ids) {
                    return Err(error(
                        "Выберите экземпляры для пула и укажите, сколько из них можно взять.",
                    ));
                }
                (&lot.comment, &lot.extra)
            }
            Self::Sell(lot) => {
                let valid_give = match &lot.give {
                    SellGive::Single(id) => *id != 0,
                    SellGive::Pool {
                        pick_count,
                        item_user_ids,
                    } => valid_pool(*pick_count, item_user_ids),
                };
                if !valid_give {
                    return Err(error("Выберите экземпляры для продажи и проверьте размер пула."));
                }
                if lot.required_quantity == 0 || lot.min_offer_quantity == 0 {
                    return Err(error("Укажите количество карт для обмена и минимального предложения."));
                }
                (&lot.comment, &lot.extra)
            }
            Self::Direct(trade) => {
                if viewer == 0 || trade.target_user_id == 0 || trade.target_user_id == viewer {
                    return Err(error("Выберите другого игрока для обмена."));
                }
                if trade.give.is_empty() && trade.receive.is_empty() {
                    return Err(error("Выберите хотя бы один экземпляр для обмена."));
                }
                if !distinct_instances(&trade.give, &trade.receive) {
                    return Err(error("Каждый экземпляр можно выбрать только один раз."));
                }
                return Ok(());
            }
        };
        if comment.chars().count() > 400 {
            return Err(error("Сократите комментарий до 400 символов."));
        }
        // libsocial накладывает extra поверх тела запроса. Проверенные поля формы
        // нельзя подменить таким способом уже после проверки.
        if extra.keys().any(|key| {
            matches!(
                key.as_str(),
                "direction"
                    | "want_mode"
                    | "give_mode"
                    | "comment"
                    | "wanted_quantity"
                    | "pool_pick_count"
                    | "pool_item_user_ids"
                    | "wanted_canonical_card_id"
                    | "wanted_rank"
                    | "wanted_title_type"
                    | "wanted_title_id"
                    | "wanted_card_type"
                    | "wanted_element"
                    | "wanted_min_power"
                    | "selling_item_user_id"
                    | "required_rank"
                    | "required_quantity"
                    | "min_offer_quantity"
            )
        }) {
            return Err(error("Задайте условия лота в полях формы."));
        }
        Ok(())
    }
}

/// Отправляется снимок черновика, чтобы дальнейший ввод не изменил параметры запроса.
#[derive(Debug)]
pub struct CreateStep(TradeDraft);

impl CreateStep {
    /// Повторная отправка создала бы второй обмен.
    pub async fn run(self, client: &Client) -> Result<Value> {
        match self.0 {
            TradeDraft::Buy(lot) => client.create_buy_lot(&lot).await,
            TradeDraft::Sell(lot) => client.create_sell_lot(&lot).await,
            TradeDraft::Direct(trade) => client.create_direct_trade(&trade).await,
        }
    }
}

/// Одна форма создаёт один заказ независимо от полноты успешного ответа.
#[derive(Debug, Clone)]
pub struct TradeForm {
    viewer: u64,
    /// Введённые значения остаются доступны после ошибки.
    pub draft: TradeDraft,
    pending: Pending<()>,
    done: bool,
}

impl TradeForm {
    /// Для прямого обмена форма запоминает отправителя, чтобы проверить адресата.
    pub fn new(viewer: u64, draft: TradeDraft) -> Self {
        Self {
            viewer,
            draft,
            pending: Pending(None),
            done: false,
        }
    }

    /// Во время отправки повторное нажатие не создаёт новый заказ.
    pub fn is_busy(&self) -> bool {
        self.pending.is_busy()
    }

    /// Подтверждённую форму можно закрыть даже при пустом теле ответа.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// При ошибке полей оболочка может показать причину рядом с черновиком.
    pub fn create(&mut self) -> Result<Option<(Ticket, CreateStep)>> {
        if self.done || self.is_busy() {
            return Ok(None);
        }
        self.draft.validate(self.viewer)?;
        Ok(self
            .pending
            .start(())
            .map(|ticket| (ticket, CreateStep(self.draft.clone()))))
    }

    /// После `Ok(true)` или ошибки оболочка перечитывает списки и сводку.
    /// Ответ `Ok(false)` относится к прежней форме.
    pub fn finish(&mut self, ticket: Ticket, result: Result<Value>) -> Result<bool> {
        if self.pending.finish(ticket).is_none() {
            return Ok(false);
        }
        result?;
        self.done = true;
        Ok(true)
    }
}

/// Для каждой страницы сохраняются направление и раздел, выбранные до отправки.
#[derive(Debug)]
pub struct DirectRequest {
    viewer: u64,
    section: OrderSection,
    direction: Option<OrderDirection>,
    per_page: Option<u32>,
    page: u32,
}

impl DirectRequest {
    /// Профиль участника у списка всегда свой.
    pub async fn run(self, client: &Client) -> Result<Page<TradeOrder>> {
        client
            .direct_trades(self.viewer, self.section, self.direction, self.page, self.per_page)
            .await
    }
}

/// Счётчики относятся ко всем обменам игрока независимо от текущего фильтра.
#[derive(Debug)]
pub struct SummaryRequest(u64);

impl SummaryRequest {
    /// Число входящих нельзя вывести из одной страницы.
    pub async fn run(self, client: &Client) -> Result<TradeSummary> {
        client.direct_trades_summary(self.0).await
    }
}

/// Решение относится к открытому заказу. Допустимая сторона определяется экраном.
#[derive(Debug, Clone, Copy)]
pub enum DirectAction {
    /// Адресат согласен на предложенные условия.
    Accept,
    /// Адресат отклоняет предложение.
    Decline,
    /// Отправитель отзывает своё предложение.
    Cancel,
}

/// Личные обмены текущего игрока. Решение по заказу меняет также выдачу и счётчики.
#[derive(Debug)]
pub struct DirectTrades {
    viewer: u64,
    filter: OrderSection,
    direction: Option<OrderDirection>,
    per_page: Option<u32>,
    list: Listing<TradeOrder>,
    summary: Section<TradeSummary>,
    order_id: Option<u64>,
    order: Section<TradeOrder>,
    busy: Busy<()>,
    refreshing: bool,
}

impl Clone for DirectTrades {
    fn clone(&self) -> Self {
        let mut copy = Self {
            viewer: self.viewer,
            filter: self.filter,
            direction: self.direction,
            per_page: self.per_page,
            list: self.list.clone(),
            summary: self.summary.clone(),
            order_id: self.order_id,
            order: self.order.clone(),
            busy: self.busy.clone(),
            refreshing: self.refreshing,
        };
        if self.is_busy() {
            copy.invalidate_write();
        }
        copy
    }
}

impl DirectTrades {
    /// Адрес запросов привязан к вошедшему игроку на всё время жизни экрана.
    pub fn new(viewer: u64) -> Self {
        Self {
            viewer,
            filter: OrderSection::Active,
            direction: None,
            per_page: None,
            list: Listing::new(),
            summary: Section::new(),
            order_id: None,
            order: Section::new(),
            busy: Busy::new(),
            refreshing: false,
        }
    }

    /// Архив и входящие начинают собственное листание, сохраняя общую сводку.
    pub fn set_filter(&mut self, section: OrderSection, direction: Option<OrderDirection>, per_page: Option<u32>) {
        if (self.filter, self.direction, self.per_page) != (section, direction, per_page) {
            (self.filter, self.direction, self.per_page) = (section, direction, per_page);
            self.list.reset();
        }
    }

    /// После создания обмена с отдельной формы оболочка обновляет весь экран.
    pub fn reload(&mut self) {
        if self.is_busy() {
            return;
        }
        self.list.reset();
        self.summary.reset();
        self.order.reset();
    }

    /// Список может обновляться независимо от выбранного заказа.
    pub fn list(&self) -> &Listing<TradeOrder> {
        &self.list
    }

    /// Общие счётчики остаются видны при смене фильтра.
    pub fn summary(&self) -> &Section<TradeSummary> {
        &self.summary
    }

    /// Только подробный ответ служит основанием для записи.
    pub fn order(&self) -> &Section<TradeOrder> {
        &self.order
    }

    /// Страница не запрашивается посередине изменения статуса заказа.
    pub fn next_request(&mut self) -> Option<(Ticket, DirectRequest)> {
        if self.viewer == 0 || self.is_busy() {
            return None;
        }
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            DirectRequest {
                viewer: self.viewer,
                section: self.filter,
                direction: self.direction,
                per_page: self.per_page,
                page,
            },
        ))
    }

    /// Заказ на границе двух страниц виден в списке один раз.
    pub fn apply(&mut self, ticket: Ticket, result: Result<Page<TradeOrder>>) -> Result<()> {
        self.list.apply(ticket, result, |o| o.id)?;
        self.check_refresh();
        Ok(())
    }

    /// После ошибки сводки чтение можно повторить независимо от списка.
    pub fn start_summary(&mut self) -> Option<(Ticket, SummaryRequest)> {
        if self.viewer == 0 || self.is_busy() {
            return None;
        }
        Some((self.summary.start()?, SummaryRequest(self.viewer)))
    }

    /// Запоздавшая сводка не подтверждает обновление после обмена.
    pub fn summary_loaded(&mut self, ticket: Ticket, result: Result<TradeSummary>) {
        self.summary.finish(ticket, result);
        self.check_refresh();
    }

    /// Заказ можно открыть по ссылке до загрузки первой страницы.
    pub fn open_order(&mut self, id: u64) -> bool {
        if id == 0 || self.is_busy() {
            return false;
        }
        if self.order_id != Some(id) {
            self.order_id = Some(id);
            self.order.reset();
        }
        true
    }

    /// Пока идёт запись, читать прежние права участников уже поздно.
    pub fn start_order(&mut self) -> Option<(Ticket, OrderRequest)> {
        if self.viewer == 0 || self.is_busy() {
            return None;
        }
        let id = self.order_id?;
        Some((self.order.start()?, OrderRequest(id)))
    }

    /// Перепутанный заказ не должен разрешить обмен.
    pub fn order_loaded(&mut self, ticket: Ticket, result: Result<TradeOrder>) {
        self.order.finish(ticket, checked_order(self.order_id, result));
    }

    /// Все три решения разделяют одну запись в пути.
    pub fn is_busy(&self) -> bool {
        self.order_id.is_some_and(|id| self.busy.contains(id))
    }

    /// Адресат отвечает на предложение, а отправитель может его отозвать.
    pub fn act(&mut self, action: DirectAction) -> Option<(Ticket, TradeStep)> {
        let order = self.order.get()?;
        if self.refreshing
            || self.viewer == 0
            || order.kind != "direct_exchange"
            || !matches!(order.status.as_str(), "pending" | "active")
        {
            return None;
        }
        let sender = order.user_id.or_else(|| order.user.as_ref().map(|u| u.id));
        let target = order
            .target_user_id
            .or_else(|| order.target_user.as_ref().map(|u| u.id));
        let write = match action {
            DirectAction::Accept if target == Some(self.viewer) => Write::AcceptDirect(order.id),
            DirectAction::Decline if target == Some(self.viewer) => Write::DeclineDirect(order.id),
            DirectAction::Cancel if sender == Some(self.viewer) => Write::CancelDirect(order.id),
            _ => return None,
        };
        Some((self.busy.begin(order.id, ())?, TradeStep(write)))
    }

    fn check_refresh(&mut self) {
        if self.list.started() && self.summary.get().is_some() {
            self.refreshing = false;
        }
    }

    fn invalidate_write(&mut self) {
        self.reload();
        self.refreshing = true;
    }

    /// Даже после ошибки состояние заказа, списка и сводки нужно получить заново.
    pub fn finish(&mut self, ticket: Ticket, result: Result<Value>) -> Result<()> {
        if self.busy.end_ticket(ticket).is_none() {
            return Ok(());
        }
        self.invalidate_write();
        result.map(drop)
    }
}

/// Рецепты сообщают, какие обмены доступны нынешнему игроку.
#[derive(Debug)]
pub struct RecipesRequest;

impl RecipesRequest {
    /// Шансы и число подходящих экземпляров определяет сервер.
    pub async fn run(self, client: &Client) -> Result<ChaosExchange> {
        client.chaos_exchange().await
    }
}

/// Выдача инвентаря относится к одному рецепту и фильтру.
#[derive(Debug)]
pub struct ChaosCardsRequest(String, ChaosCardsQuery);

impl ChaosCardsRequest {
    /// В списке важны id экземпляров, даже когда изображения совпадают.
    pub async fn run(self, client: &Client) -> Result<Page<InventoryItem>> {
        client.chaos_exchange_cards(&self.0, &self.1).await
    }
}

/// Снимок подтверждённого выбора. Отданные экземпляры будут уничтожены.
#[derive(Debug)]
pub struct ChaosStep(String, Vec<u64>);

impl ChaosStep {
    /// Шаг расходуется один раз независимо от наличия карты в ответе.
    pub async fn run(self, client: &Client) -> Result<ChaosResult> {
        client.chaos_exchange_run(&self.0, &self.1).await
    }
}

/// Хаос-обмен разрешается по справочнику сайта, рецепту и списку экземпляров.
#[derive(Debug)]
pub struct Chaos {
    constants: Section<CardConstants>,
    recipes: Section<ChaosExchange>,
    recipe: Option<String>,
    query: ChaosCardsQuery,
    cards: Listing<InventoryItem>,
    selection: BTreeSet<u64>,
    pending: Pending<()>,
    last_result: Option<ChaosResult>,
}

impl Default for Chaos {
    fn default() -> Self {
        Self {
            constants: Section::new(),
            recipes: Section::new(),
            recipe: None,
            query: ChaosCardsQuery::default(),
            cards: Listing::new(),
            selection: BTreeSet::new(),
            pending: Pending(None),
            last_result: None,
        }
    }
}

impl Clone for Chaos {
    fn clone(&self) -> Self {
        let mut copy = Self {
            constants: self.constants.clone(),
            recipes: self.recipes.clone(),
            recipe: self.recipe.clone(),
            query: self.query.clone(),
            cards: self.cards.clone(),
            selection: self.selection.clone(),
            pending: self.pending.clone(),
            last_result: self.last_result.clone(),
        };
        if self.is_busy() {
            copy.refresh_inventory();
        }
        copy
    }
}

impl Chaos {
    /// Общий справочник каталога можно использовать без второго запроса.
    pub fn set_constants(&mut self, constants: CardConstants) {
        self.constants.set(constants);
        if !self.enabled() {
            self.refresh_inventory();
        }
    }

    /// Причина недоступности бывает в самом справочнике или в ошибке его загрузки.
    pub fn constants(&self) -> &Section<CardConstants> {
        &self.constants
    }

    /// Если каталог ещё не открывали, экран сам выдаёт запрос справочника.
    pub fn start_constants(&mut self) -> Option<(Ticket, ConstantsRequest)> {
        if self.is_busy() {
            return None;
        }
        Some((self.constants.start()?, ConstantsRequest))
    }

    /// Метка защищает в том числе справочник, уже переданный каталогом.
    pub fn constants_loaded(&mut self, ticket: Ticket, result: Result<CardConstants>) {
        self.constants.finish(ticket, result);
    }

    /// Сервер может продолжать отдавать рецепты при выключенном обмене.
    pub fn enabled(&self) -> bool {
        self.constants.get().is_some_and(|c| c.chaos_exchange_enabled)
    }

    /// Рецепты содержат доступность и требуемое число карт.
    pub fn recipes(&self) -> &Section<ChaosExchange> {
        &self.recipes
    }

    /// На выключенном сервере читать рецепты для обмена не требуется.
    pub fn start_recipes(&mut self) -> Option<(Ticket, RecipesRequest)> {
        if !self.enabled() || self.is_busy() {
            return None;
        }
        Some((self.recipes.start()?, RecipesRequest))
    }

    /// После обмена доступность того же рецепта могла измениться.
    pub fn recipes_loaded(&mut self, ticket: Ticket, result: Result<ChaosExchange>) {
        self.recipes.finish(ticket, result);
    }

    /// Для подписи выбора оболочке нужны свежие условия именно открытого рецепта.
    pub fn current_recipe(&self) -> Option<&ChaosRecipe> {
        let key = self.recipe.as_ref()?;
        self.recipes.get()?.recipes.iter().find(|r| &r.key == key)
    }

    /// Смена рецепта сбрасывает экземпляры, пригодные только для прежнего условия.
    pub fn choose_recipe(&mut self, key: &str) -> bool {
        if self.is_busy()
            || !self.enabled()
            || key.is_empty()
            || !self
                .recipes
                .get()
                .is_some_and(|data| data.recipes.iter().any(|r| r.key == key))
        {
            return false;
        }
        if self.recipe.as_deref() != Some(key) {
            self.recipe = Some(key.to_owned());
            self.reset_cards();
        }
        true
    }

    /// Поиск меняет множество видимых экземпляров и снимает прежний выбор.
    pub fn set_filter(&mut self, query: ChaosCardsQuery) {
        let old = &self.query;
        if !self.is_busy()
            && (old.per_page != query.per_page
                || old.rank != query.rank
                || old.kind != query.kind
                || old.search != query.search)
        {
            self.query = query;
            self.reset_cards();
        }
    }

    fn reset_cards(&mut self) {
        self.cards.reset();
        self.selection.clear();
    }

    fn refresh_inventory(&mut self) {
        self.recipes.reset();
        self.reset_cards();
    }

    /// При ручном обновлении перечитывается также выключатель обмена.
    pub fn reload(&mut self) {
        if !self.is_busy() {
            self.constants.reset();
            self.refresh_inventory();
        }
    }

    /// Страницы дополняют выбор, уже сделанный на этом рецепте.
    pub fn cards(&self) -> &Listing<InventoryItem> {
        &self.cards
    }

    /// После обмена сначала нужен свежий рецепт: сервер мог убрать его совсем.
    pub fn next_cards_request(&mut self) -> Option<(Ticket, ChaosCardsRequest)> {
        if self.is_busy() || !self.enabled() {
            return None;
        }
        let key = self.current_recipe()?.key.clone();
        let (ticket, page) = self.cards.start()?;
        Some((
            ticket,
            ChaosCardsRequest(
                key,
                ChaosCardsQuery {
                    page,
                    ..self.query.clone()
                },
            ),
        ))
    }

    /// Два экземпляра одной канонической карты остаются двумя строками.
    pub fn apply_cards(&mut self, ticket: Ticket, result: Result<Page<InventoryItem>>) -> Result<()> {
        self.cards.apply(ticket, result, |row| row.id).map(drop)
    }

    fn required(&self) -> Option<u64> {
        let recipe = self.current_recipe()?;
        if !self.enabled() || !recipe.can_exchange {
            return None;
        }
        Some(if recipe.input_count == 0 { 3 } else { recipe.input_count })
    }

    /// Отмеченные экземпляры сохраняются при переходе на следующую страницу.
    pub fn selection(&self) -> &BTreeSet<u64> {
        &self.selection
    }

    /// Уничтожить можно только экземпляры из загруженной выдачи выбранного рецепта.
    pub fn select(&mut self, id: u64, selected: bool) -> bool {
        if self.is_busy() {
            return false;
        }
        if !selected {
            return self.selection.remove(&id);
        }
        if id == 0
            || !self
                .required()
                .is_some_and(|count| (self.selection.len() as u64) < count)
            || self
                .cards
                .find(|row| row.id == id && !row.locked && !row.user_locked)
                .is_none()
        {
            return false;
        }
        self.selection.insert(id)
    }

    /// Пока результат неизвестен, тот же набор нельзя отправить ещё раз.
    pub fn is_busy(&self) -> bool {
        self.pending.is_busy()
    }

    /// Выдаётся только по подтверждению игрока, когда набрано ровно столько карт, сколько нужно.
    pub fn exchange(&mut self) -> Option<(Ticket, ChaosStep)> {
        if self.selection.len() as u64 != self.required()? {
            return None;
        }
        let key = self.recipe.clone()?;
        Some((
            self.pending.start(())?,
            ChaosStep(key, self.selection.iter().copied().collect()),
        ))
    }

    /// После ошибки карты тоже могли исчезнуть. Новый выбор возможен по свежему инвентарю.
    pub fn finish(&mut self, ticket: Ticket, result: Result<ChaosResult>) -> Result<()> {
        if self.pending.finish(ticket).is_none() {
            return Ok(());
        }
        self.refresh_inventory();
        self.last_result = Some(result?);
        Ok(())
    }

    /// Последний подтверждённый результат доступен и во время обновления рецептов.
    pub fn last_result(&self) -> Option<&ChaosResult> {
        self.last_result.as_ref()
    }
}

/// Подписи фильтров истории общие для разных пользователей.
#[derive(Debug)]
pub struct HistoryOptionsRequest;

impl HistoryOptionsRequest {
    /// Набор доступных операций задаёт сайт.
    pub async fn run(self, client: &Client) -> Result<CardHistoryOptions> {
        client.card_history_options().await
    }
}

/// Условия истории фиксируются вместе с профилем.
#[derive(Debug)]
pub struct HistoryRequest(u64, CardHistoryQuery);

impl HistoryRequest {
    /// Страница содержит последние события по экземплярам.
    pub async fn run(self, client: &Client) -> Result<Page<CardHistoryEntry>> {
        client.user_card_history(self.0, &self.1).await
    }
}

/// Полная история запрашивается по экземпляру, поскольку у копий карты разные владельцы.
#[derive(Debug)]
pub struct InstanceRequest(u64);

impl InstanceRequest {
    /// Раздел может содержать события, которых нет в истории профиля.
    pub async fn run(self, client: &Client) -> Result<CardInstanceHistory> {
        client.card_instance_history(self.0).await
    }
}

/// История профиля сохраняет справочник и открытый экземпляр при смене фильтров.
#[derive(Debug, Clone)]
pub struct History {
    user: u64,
    query: CardHistoryQuery,
    list: Listing<CardHistoryEntry>,
    options: Section<CardHistoryOptions>,
    instance_id: Option<u64>,
    instance: Section<CardInstanceHistory>,
}

impl History {
    /// Начальная выдача включает все операции пользователя.
    pub fn new(user: u64) -> Self {
        Self {
            user,
            query: CardHistoryQuery::default(),
            list: Listing::new(),
            options: Section::new(),
            instance_id: None,
            instance: Section::new(),
        }
    }

    /// Значения фильтров относятся ко всему разделу истории.
    pub fn options(&self) -> &Section<CardHistoryOptions> {
        &self.options
    }

    /// Открытие фильтров не требует перезагрузки списка.
    pub fn start_options(&mut self) -> Option<(Ticket, HistoryOptionsRequest)> {
        Some((self.options.start()?, HistoryOptionsRequest))
    }

    /// Чужие справочники не меняют уже открытый раздел.
    pub fn options_loaded(&mut self, ticket: Ticket, result: Result<CardHistoryOptions>) {
        self.options.finish(ticket, result);
    }

    /// Введённый в форму номер страницы не меняет курсор списка.
    pub fn set_filter(&mut self, mut query: CardHistoryQuery) {
        query.page = self.query.page;
        if self.query != query {
            self.query = query;
            self.list.reset();
        }
    }

    /// Ручное обновление сохраняет условия и ссылку на выбранный экземпляр.
    pub fn reload(&mut self) {
        self.list.reset();
        self.instance.reset();
        self.options.reset();
    }

    /// В истории одна строка на экземпляр независимо от числа его событий.
    pub fn list(&self) -> &Listing<CardHistoryEntry> {
        &self.list
    }

    /// Следующая страница использует тот же профиль и фильтр.
    pub fn next_request(&mut self) -> Option<(Ticket, HistoryRequest)> {
        let (ticket, page) = self.list.start()?;
        Some((
            ticket,
            HistoryRequest(
                self.user,
                CardHistoryQuery {
                    page,
                    ..self.query.clone()
                },
            ),
        ))
    }

    /// Поздняя страница предыдущего поиска не меняет историю.
    pub fn apply(&mut self, ticket: Ticket, result: Result<Page<CardHistoryEntry>>) -> Result<()> {
        self.list.apply(ticket, result, |row| row.instance_id).map(drop)
    }

    /// Экземпляр доступен по прямой ссылке, даже если его ещё нет в списке.
    pub fn open_instance(&mut self, id: u64) {
        if self.instance_id != Some(id) {
            self.instance_id = Some(id);
            self.instance.reset();
        }
    }

    /// По одному экземпляру события приходят целиком.
    pub fn instance(&self) -> &Section<CardInstanceHistory> {
        &self.instance
    }

    /// При смене экземпляра ответ для прежнего больше не нужен.
    pub fn start_instance(&mut self) -> Option<(Ticket, InstanceRequest)> {
        let id = self.instance_id?;
        Some((self.instance.start()?, InstanceRequest(id)))
    }

    /// Сервер может вернуть только доступную игроку часть истории.
    pub fn instance_loaded(&mut self, ticket: Ticket, result: Result<CardInstanceHistory>) {
        self.instance.finish(ticket, result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsocial::cards::{MarketTab, Rank, TitleKind};
    use serde_json::json;

    fn market_page(ids: &[&str], next: bool) -> MarketPage {
        serde_json::from_value(json!({
            "items": ids.iter().map(|id| json!({"id":id})).collect::<Vec<_>>(),
            "tab":"buy","summary":{"orders":7},"filters":{"ranks":[]},"applied_filters":{"status":"active"},
            "pagination":{"has_next_page":next,"total":12}
        }))
        .unwrap()
    }

    #[test]
    fn market_filter_restarts_rows_and_metadata_together() {
        let mut screen = Market::new(MarketQuery::default());
        let (first, req) = screen.next_request().unwrap();
        assert_eq!(req.0.page, 1);
        screen
            .apply(first, Ok(market_page(&["card:1", "condition:1"], true)))
            .unwrap();
        let meta = screen.metadata().unwrap();
        assert_eq!((&*meta.tab, meta.pagination.total), ("buy", 12));
        assert_eq!(
            (
                &meta.summary["orders"],
                &meta.filters["ranks"],
                &meta.applied_filters["status"]
            ),
            (&json!(7), &json!([]), &json!("active"))
        );
        screen.set_filter(MarketQuery {
            page: 99,
            ..Default::default()
        });
        let (second, req) = screen.next_request().unwrap();
        assert_eq!(req.0.page, 2);
        screen
            .apply(second, Ok(market_page(&["condition:1", "condition:3"], true)))
            .unwrap();
        assert_eq!(
            screen.list().items().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["card:1", "condition:1", "condition:3"]
        );
        let (old, _) = screen.next_request().unwrap();
        screen.set_filter(MarketQuery {
            page: 99,
            tab: MarketTab::Offers,
            text: "карта".into(),
            ..Default::default()
        });
        let (new, req) = screen.next_request().unwrap();
        assert_eq!(
            (req.0.page, req.0.tab, req.0.text.as_str()),
            (1, MarketTab::Offers, "карта")
        );
        screen.apply(old, Ok(market_page(&["old"], false))).unwrap();
        screen.apply(Ticket::new(), Err(Error::NotFound)).unwrap();
        assert!(screen.list().is_loading() && screen.list().items().is_empty() && screen.metadata().is_none());
        screen
            .apply(
                new,
                Ok(MarketPage {
                    tab: "offers".into(),
                    ..market_page(&[], false)
                }),
            )
            .unwrap();
        assert!(screen.list().started() && !screen.list().has_next());
    }

    fn card_market(id: u64) -> CardMarket {
        serde_json::from_value(json!({"card":{"id":id}})).unwrap()
    }

    fn lot() -> MarketLot {
        serde_json::from_value(json!({
            "id":9,"type":"market_listing","status":"active","can_accept":true,
            "give":{"required_quantity":"1"},"receive":{"required_quantity":1,"items":[{"id":909, "item_user_id":"20"}, {"id":21}]},
            "representative_order":{"id":"19"},
            "matching_inventory":[{"id":10,"exchangeable":true,"item":{"id":100}},{"id":11,"exchangeable":true,"locked":true},
                                  {"id":12,"exchangeable":true,"user_locked":true},{"id":13,"exchangeable":false}]
        })).unwrap()
    }

    fn market_order() -> TradeOrder {
        serde_json::from_value(json!({
            "id":9,"type":"market_listing","status":"active","user":{"id":3},
            "offers":[{"id":"41","status":"pending"},{"id":42,"status":"declined"}]
        }))
        .unwrap()
    }

    fn load_lot(screen: &mut Market, lot: MarketLot) {
        let (t, req) = screen.start_lot().unwrap();
        assert_eq!(req.0, 9);
        screen.lot_loaded(t, Ok(lot));
    }

    fn load_market_order(screen: &mut Market, order: TradeOrder) {
        let (t, req) = screen.start_order().unwrap();
        assert_eq!(req.0, 9);
        screen.order_loaded(t, Ok(order));
    }

    fn offer() -> Offer {
        Offer::ForBuyLot {
            wanted_item_user_id: 10,
            selected_pool_item_user_ids: vec![20],
        }
    }

    #[test]
    fn lot_checks_permissions_instances_and_counts() {
        let mut m = Market::new(MarketQuery::default());
        m.open_lot(9);
        for invalid in [
            MarketLot {
                is_guest: true,
                ..lot()
            },
            MarketLot { is_own: true, ..lot() },
            MarketLot {
                status: "completed".into(),
                ..lot()
            },
        ] {
            load_lot(&mut m, invalid);
            assert!(m.accept_lot(vec![10], vec![20]).is_none() && m.offer(offer()).is_none());
            m.reload();
        }
        load_lot(
            &mut m,
            MarketLot {
                can_accept: false,
                ..lot()
            },
        );
        assert!(m.accept_lot(vec![10], vec![20]).is_none());
        m.reload();
        load_lot(&mut m, lot());
        for (give, picks) in [
            (vec![], vec![20]),
            (vec![100], vec![20]),
            (vec![11], vec![20]),
            (vec![12], vec![20]),
            (vec![13], vec![20]),
            (vec![10, 10], vec![20]),
            (vec![10], vec![909]),
            (vec![10], vec![]),
            (vec![10], vec![20, 21]),
        ] {
            assert!(m.accept_lot(give, picks).is_none());
        }
        assert!(
            m.offer(Offer::ForBuyLot {
                wanted_item_user_id: 10,
                selected_pool_item_user_ids: vec![]
            })
            .is_none()
        );
        let (t, step) = m.accept_lot(vec![10], vec![20]).unwrap();
        assert!(matches!(step.0, Write::AcceptLot(9,g,r) if g == [10] && r == [20]));
        m.finish(t, Ok(Value::Null)).unwrap();
        load_lot(
            &mut m,
            MarketLot {
                give: json!({"required_quantity":"?"}),
                ..lot()
            },
        );
        let (page, _) = m.next_request().unwrap();
        m.apply(page, Ok(market_page(&[], false))).unwrap();
        assert!(m.accept_lot(vec![10], vec![20]).is_none());
    }

    #[test]
    fn wrong_market_tabs_leave_refresh_pending_until_retry() {
        let mut market = Market::new(MarketQuery::default());
        market.open_lot(9);
        load_lot(&mut market, lot());
        market.set_card(Some(5), CardMarketTab::Wants, false, 1);
        let (write, _) = market.offer(offer()).unwrap();
        market.finish(write, Ok(Value::Null)).unwrap();
        load_lot(&mut market, lot());

        let (page, _) = market.next_request().unwrap();
        let wrong_page = MarketPage {
            tab: "sell".into(),
            ..market_page(&["wrong"], false)
        };
        assert!(market.apply(page, Ok(wrong_page)).is_err());
        assert!(!market.list().started() && market.list().items().is_empty() && market.metadata().is_none());
        let (page, req) = market.next_request().unwrap();
        assert_eq!((req.0.tab, req.0.page), (MarketTab::Buy, 1));
        market
            .apply(page, Ok(serde_json::from_value(json!({})).unwrap()))
            .unwrap();

        let (card, _) = market.start_card().unwrap();
        let wrong_card = CardMarket {
            tab: "offers".into(),
            ..card_market(5)
        };
        market.card_loaded(card, Ok(wrong_card));
        assert!(market.card().error().is_some() && market.offer(offer()).is_none());
        let (card, req) = market.start_card().unwrap();
        assert_eq!((req.id, req.tab), (5, CardMarketTab::Wants));
        market.card_loaded(
            card,
            Ok(CardMarket {
                tab: "wants".into(),
                ..card_market(5)
            }),
        );
        assert!(market.offer(offer()).is_some());
    }

    #[test]
    fn buy_offer_rechecks_instance_after_write_and_refresh() {
        for removed in [false, true] {
            let mut market = Market::new(MarketQuery::default());
            market.open_lot(9);
            load_lot(&mut market, lot());
            let (ticket, _) = market.offer(offer()).unwrap();
            market.finish(ticket, Ok(Value::Null)).unwrap();

            let mut fresh = lot();
            fresh.matching_inventory[0].locked = true;
            fresh.matching_inventory[1].locked = false;
            if removed {
                fresh.matching_inventory.retain(|row| row.id != 10);
            }
            load_lot(&mut market, fresh);
            let (page, _) = market.next_request().unwrap();
            market.apply(page, Ok(market_page(&[], false))).unwrap();
            assert!(market.offer(offer()).is_none());
            assert!(
                market
                    .offer(Offer::ForBuyLot {
                        wanted_item_user_id: 11,
                        selected_pool_item_user_ids: vec![20],
                    })
                    .is_some()
            );
        }
    }

    #[test]
    fn offers_follow_order_direction_pool_and_minimum() {
        let mut market = Market::new(MarketQuery::default());
        market.open_lot(9);
        let sell_offer = |give: &[u64], picks: &[u64]| Offer::ForSellLot {
            offer_item_user_ids: give.to_vec(),
            selected_pool_item_user_ids: picks.to_vec(),
        };
        load_lot(
            &mut market,
            MarketLot {
                can_accept: false,
                representative_order: Some(json!({
                    "id": 19, "direction": "sell", "pool_pick_count": "1", "min_offer_quantity": 2
                })),
                ..lot()
            },
        );
        assert!(market.offer(sell_offer(&[1], &[20])).is_none());
        assert!(market.offer(sell_offer(&[1, 2], &[])).is_none());
        assert!(market.offer(sell_offer(&[1, 2], &[10])).is_none());
        assert!(market.offer(sell_offer(&[1, 1], &[20])).is_none());
        assert!(market.offer(sell_offer(&[1, 2], &[20])).is_some());

        let mut pool = Market::new(MarketQuery::default());
        pool.open_lot(9);
        load_lot(
            &mut pool,
            MarketLot {
                representative_order: Some(json!({"id": 19, "direction": "sell"})),
                ..lot()
            },
        );
        assert!(pool.offer(offer()).is_none());
        assert!(pool.offer(sell_offer(&[1], &[20, 21])).is_none());
        assert!(pool.offer(sell_offer(&[1], &[])).is_none());

        let mut single = Market::new(MarketQuery::default());
        single.open_lot(9);
        load_lot(
            &mut single,
            MarketLot {
                receive: Value::Null,
                representative_order: None,
                ..lot()
            },
        );
        assert!(single.offer(sell_offer(&[1], &[20])).is_none());
        let (_, step) = single.offer(sell_offer(&[1], &[])).unwrap();
        assert!(matches!(step.0, Write::Offer(9, Offer::ForSellLot { .. })));
    }

    #[test]
    fn order_checks_owner_and_current_offer() {
        let mut m = Market::new(MarketQuery::default());
        m.open_order(9);
        load_market_order(&mut m, market_order());
        for viewer in [0, 4] {
            assert!(m.cancel_lot(viewer).is_none() && m.decide_offer(viewer, 41, true).is_none());
        }
        for id in [0, 42, 99] {
            assert!(m.decide_offer(3, id, false).is_none());
        }
        for closed in [
            TradeOrder {
                kind: "direct_exchange".into(),
                ..market_order()
            },
            TradeOrder {
                status: "completed".into(),
                ..market_order()
            },
        ] {
            m.reload();
            load_market_order(&mut m, closed);
            assert!(m.cancel_lot(3).is_none() && m.decide_offer(3, 41, true).is_none());
        }
    }

    #[test]
    fn card_lot_and_order_drop_old_reads_and_finish_wrong_ids() {
        let mut m = Market::new(MarketQuery::default());
        m.set_card(Some(5), CardMarketTab::Offers, false, 1);
        let (old, _) = m.start_card().unwrap();
        m.set_card(Some(6), CardMarketTab::Wants, true, 2);
        let (new, req) = m.start_card().unwrap();
        assert_eq!(
            (req.id, req.tab, req.available, req.page),
            (6, CardMarketTab::Wants, true, 2)
        );
        m.card_loaded(old, Ok(card_market(5)));
        assert!(m.card().is_loading());
        m.card_loaded(new, Ok(card_market(5)));
        assert!(m.card().error().is_some() && m.start_card().is_some());

        m.open_lot(8);
        let (old, _) = m.start_lot().unwrap();
        m.open_lot(9);
        let (new, _) = m.start_lot().unwrap();
        m.lot_loaded(old, Ok(lot()));
        assert!(m.lot().is_loading());
        m.lot_loaded(new, Ok(MarketLot { id: 8, ..lot() }));
        assert!(m.lot().error().is_some() && m.start_lot().is_some());
        m.open_order(9);
        let (t, _) = m.start_order().unwrap();
        let mut copy = m.clone();
        let (own, _) = copy.start_order().unwrap();
        copy.order_loaded(t, Ok(market_order()));
        assert!(copy.order().is_loading());
        copy.order_loaded(
            own,
            Ok(TradeOrder {
                id: 8,
                ..market_order()
            }),
        );
        assert!(copy.order().error().is_some() && copy.start_order().is_some());
    }

    #[derive(Clone, Copy, Debug)]
    enum MarketAction {
        Accept,
        BuyOffer,
        SellOffer,
        Cancel,
        AcceptOffer,
        DeclineOffer,
    }

    impl MarketAction {
        fn open(self, m: &mut Market) {
            match self {
                Self::Accept | Self::BuyOffer | Self::SellOffer => {
                    assert!(m.open_lot(9));
                    load_lot(m, lot());
                }
                _ => {
                    assert!(m.open_order(9));
                    load_market_order(m, market_order());
                }
            }
        }
        fn begin(self, m: &mut Market) -> Option<(Ticket, TradeStep)> {
            match self {
                Self::Accept => m.accept_lot(vec![10], vec![20]),
                Self::BuyOffer => m.offer(offer()),
                Self::SellOffer => m.offer(Offer::ForSellLot {
                    offer_item_user_ids: vec![10],
                    selected_pool_item_user_ids: vec![20],
                }),
                Self::Cancel => m.cancel_lot(3),
                Self::AcceptOffer => m.decide_offer(3, 41, true),
                Self::DeclineOffer => m.decide_offer(3, 41, false),
            }
        }
    }

    #[test]
    fn every_market_write_waits_for_detail_card_and_list_on_both_outcomes() {
        use MarketAction::*;
        for action in [Accept, BuyOffer, SellOffer, Cancel, AcceptOffer, DeclineOffer] {
            for success in [false, true] {
                let mut m = Market::new(MarketQuery::default());
                action.open(&mut m);
                m.set_card(Some(2), CardMarketTab::Mine, false, 1);
                let (old_card, _) = m.start_card().unwrap();
                let (old_page, _) = m.next_request().unwrap();
                let (ticket, step) = action.begin(&mut m).unwrap();
                assert!(matches!(
                    (action, step.0),
                    (Accept, Write::AcceptLot(9, _, _))
                        | (BuyOffer, Write::Offer(19, Offer::ForBuyLot { .. }))
                        | (SellOffer, Write::Offer(19, Offer::ForSellLot { .. }))
                        | (Cancel, Write::CancelLot(9))
                        | (AcceptOffer, Write::AcceptOffer(41))
                        | (DeclineOffer, Write::DeclineOffer(41))
                ));
                m.finish(Ticket::new(), Err(Error::NotFound)).unwrap();
                m.reload();
                assert!(m.is_busy() && !m.open_order(7));
                assert!(m.lot().get().is_some() || m.order().get().is_some());
                assert!(action.begin(&mut m).is_none() && m.offer(offer()).is_none() && m.cancel_lot(3).is_none());
                assert!(
                    m.start_lot().is_none()
                        && m.start_order().is_none()
                        && m.next_request().is_none()
                        && m.start_card().is_none()
                );
                let mut copy = m.clone();
                assert!(!copy.is_busy() && action.begin(&mut copy).is_none());
                copy.finish(ticket, Err(Error::NotFound)).unwrap();
                assert!(copy.next_request().is_some());

                let result = if success {
                    Ok(json!({"id":"чужой"}))
                } else {
                    Err(Error::NotFound)
                };
                assert_eq!(m.finish(ticket, result).is_ok(), success);
                assert!(!m.is_busy() && action.begin(&mut m).is_none());
                let (page, req) = m.next_request().unwrap();
                assert_eq!(req.0.page, 1);
                let (card, _) = m.start_card().unwrap();
                m.apply(old_page, Ok(market_page(&["old"], false))).unwrap();
                m.card_loaded(old_card, Ok(card_market(2)));
                assert!(m.card().is_loading() && m.list().is_loading());
                action.open(&mut m);
                assert!(action.begin(&mut m).is_none());
                m.apply(page, Ok(market_page(&[], false))).unwrap();
                assert!(action.begin(&mut m).is_none());
                m.card_loaded(card, Err(Error::NotFound));
                assert!(action.begin(&mut m).is_none());
                let (card, _) = m.start_card().unwrap();
                m.card_loaded(card, Ok(card_market(2)));
                let (next, _) = action.begin(&mut m).unwrap();
                m.finish(ticket, Ok(Value::Null)).unwrap();
                assert_ne!(ticket, next);
                assert!(m.is_busy());
            }
        }
    }

    fn buy() -> BuyLot {
        BuyLot {
            want_mode: WantMode::ExactCard,
            wanted_canonical_card_id: Some(7),
            wanted_rank: None,
            wanted_title: None,
            wanted_card_type: None,
            wanted_element: None,
            wanted_min_power: None,
            wanted_quantity: 1,
            pool_pick_count: 1,
            pool_item_user_ids: vec![11],
            comment: "я".repeat(400),
            extra: Default::default(),
        }
    }

    fn sell() -> SellLot {
        SellLot {
            give: SellGive::Single(8),
            required_rank: None,
            required_quantity: 1,
            min_offer_quantity: 1,
            comment: String::new(),
            extra: Default::default(),
        }
    }

    fn direct() -> DirectTrade {
        DirectTrade {
            target_user_id: 2,
            message: "Обмен?".into(),
            give: vec![3],
            receive: vec![],
        }
    }

    #[test]
    fn buy_validates_want_mode_pool_quantity_and_comment() {
        let title = Some((TitleKind::Manga, 5));
        for valid in [
            buy(),
            BuyLot {
                want_mode: WantMode::RankInTitle,
                wanted_title: title,
                wanted_rank: Some(Rank::B),
                ..buy()
            },
            BuyLot {
                want_mode: WantMode::AnyRank,
                wanted_rank: Some(Rank::A),
                ..buy()
            },
        ] {
            assert!(TradeDraft::Buy(valid).validate(1).is_ok());
        }
        for invalid in [
            BuyLot {
                wanted_canonical_card_id: None,
                ..buy()
            },
            BuyLot {
                wanted_canonical_card_id: Some(0),
                ..buy()
            },
            BuyLot {
                want_mode: WantMode::AnyRank,
                ..buy()
            },
            BuyLot {
                want_mode: WantMode::RankInTitle,
                wanted_title: title,
                ..buy()
            },
            BuyLot {
                want_mode: WantMode::RankInTitle,
                wanted_rank: Some(Rank::E),
                ..buy()
            },
            BuyLot {
                wanted_quantity: 0,
                ..buy()
            },
            BuyLot {
                pool_pick_count: 0,
                ..buy()
            },
            BuyLot {
                pool_pick_count: 2,
                ..buy()
            },
            BuyLot {
                pool_item_user_ids: vec![],
                ..buy()
            },
            BuyLot {
                pool_item_user_ids: vec![3, 3],
                ..buy()
            },
            BuyLot {
                comment: "я".repeat(401),
                ..buy()
            },
            BuyLot {
                extra: json!({"wanted_quantity":0}).as_object().unwrap().clone(),
                ..buy()
            },
        ] {
            let mut form = TradeForm::new(1, TradeDraft::Buy(invalid));
            assert!(form.create().is_err() && !form.is_busy());
        }
    }

    #[test]
    fn sell_validates_single_and_pool_and_both_quantities() {
        let pool = |pick_count, ids: &[u64]| SellGive::Pool {
            pick_count,
            item_user_ids: ids.to_vec(),
        };
        for give in [SellGive::Single(2), pool(2, &[1, 2])] {
            assert!(
                TradeDraft::Sell(SellLot {
                    give,
                    comment: "🂡".repeat(400),
                    ..sell()
                })
                .validate(1)
                .is_ok()
            );
        }
        for invalid in [
            SellLot {
                give: SellGive::Single(0),
                ..sell()
            },
            SellLot {
                give: pool(2, &[1]),
                ..sell()
            },
            SellLot {
                give: pool(1, &[]),
                ..sell()
            },
            SellLot {
                give: pool(0, &[1]),
                ..sell()
            },
            SellLot {
                give: pool(1, &[0]),
                ..sell()
            },
            SellLot {
                required_quantity: 0,
                ..sell()
            },
            SellLot {
                min_offer_quantity: 0,
                ..sell()
            },
            SellLot {
                comment: "🂡".repeat(401),
                ..sell()
            },
        ] {
            assert!(TradeForm::new(1, TradeDraft::Sell(invalid)).create().is_err());
        }
    }

    #[test]
    fn direct_form_checks_participants_and_instance_ids() {
        for trade in [
            direct(),
            DirectTrade {
                give: vec![],
                receive: vec![4],
                ..direct()
            },
            DirectTrade {
                receive: vec![4],
                ..direct()
            },
        ] {
            assert!(TradeDraft::Direct(trade).validate(1).is_ok());
        }
        for trade in [
            DirectTrade {
                target_user_id: 0,
                ..direct()
            },
            DirectTrade {
                target_user_id: 1,
                ..direct()
            },
            DirectTrade {
                give: vec![],
                ..direct()
            },
            DirectTrade {
                give: vec![0],
                ..direct()
            },
            DirectTrade {
                receive: vec![3],
                ..direct()
            },
            DirectTrade {
                give: vec![3, 3],
                ..direct()
            },
        ] {
            assert!(TradeForm::new(1, TradeDraft::Direct(trade)).create().is_err());
        }
    }

    #[test]
    fn each_create_is_a_snapshot_retries_explicitly_and_finishes_once() {
        for draft in [
            TradeDraft::Buy(buy()),
            TradeDraft::Sell(sell()),
            TradeDraft::Direct(direct()),
        ] {
            let mut form = TradeForm::new(1, draft.clone());
            let (first, step) = form.create().unwrap().unwrap();
            match &mut form.draft {
                TradeDraft::Buy(lot) => lot.pool_item_user_ids = vec![12],
                TradeDraft::Sell(lot) => lot.give = SellGive::Single(12),
                TradeDraft::Direct(trade) => trade.message = "Изменено".into(),
            }
            match (draft, step.0) {
                (TradeDraft::Buy(_), TradeDraft::Buy(lot)) => assert_eq!(lot.pool_item_user_ids, [11]),
                (TradeDraft::Sell(_), TradeDraft::Sell(lot)) => assert!(matches!(lot.give, SellGive::Single(8))),
                (TradeDraft::Direct(_), TradeDraft::Direct(trade)) => assert_eq!(trade.message, "Обмен?"),
                _ => panic!("Подменён черновик"),
            }
            assert!(form.create().unwrap().is_none());
            assert!(!form.finish(Ticket::new(), Err(Error::NotFound)).unwrap());
            let mut copy = form.clone();
            let (own, _) = copy.create().unwrap().unwrap();
            assert!(!copy.finish(first, Ok(Value::Null)).unwrap());
            assert!(copy.is_busy());
            assert!(copy.finish(own, Ok(json!(["не заказ"]))).unwrap());
            assert!(copy.is_done() && copy.create().unwrap().is_none());
            assert!(form.finish(first, Err(Error::NotFound)).is_err());
            assert!(!form.is_busy() && !form.is_done());
            let (second, _) = form.create().unwrap().unwrap();
            assert!(!form.finish(first, Ok(Value::Null)).unwrap() && form.is_busy());
            assert!(form.finish(second, Ok(Value::Null)).unwrap() && form.is_done());
            assert!(form.create().unwrap().is_none() && form.clone().create().unwrap().is_none());
        }
    }

    fn direct_order() -> TradeOrder {
        serde_json::from_value(
            json!({"id":9,"type":"direct_exchange","status":"pending","user_id":"1","target_user":{"id":2}}),
        )
        .unwrap()
    }

    fn load_direct(s: &mut DirectTrades, order: TradeOrder) {
        let (t, req) = s.start_order().unwrap();
        assert_eq!(req.0, 9);
        s.order_loaded(t, Ok(order));
    }

    #[test]
    fn direct_filter_restarts_and_keeps_viewer_and_summary() {
        let mut s = DirectTrades::new(8);
        let (t, req) = s.start_summary().unwrap();
        assert_eq!(req.0, 8);
        s.summary_loaded(
            t,
            Ok(TradeSummary {
                active: 4,
                ..Default::default()
            }),
        );
        let (t, _) = s.next_request().unwrap();
        s.apply(
            t,
            Ok(Page {
                has_next: true,
                items: vec![direct_order()],
                ..Page::empty()
            }),
        )
        .unwrap();
        let (old, req) = s.next_request().unwrap();
        assert_eq!(req.page, 2);
        s.set_filter(OrderSection::History, Some(OrderDirection::Incoming), Some(19));
        let (new, req) = s.next_request().unwrap();
        assert_eq!(
            (req.viewer, req.section, req.direction, req.per_page, req.page),
            (8, OrderSection::History, Some(OrderDirection::Incoming), Some(19), 1)
        );
        s.apply(old, Err(Error::NotFound)).unwrap();
        assert!(s.list().items().is_empty() && s.list().is_loading());
        s.apply(new, Ok(Page::empty())).unwrap();
        assert_eq!(s.summary().get().unwrap().active, 4);
        let mut guest = DirectTrades::new(0);
        guest.open_order(9);
        assert!(guest.next_request().is_none() && guest.start_summary().is_none() && guest.start_order().is_none());
    }

    #[test]
    fn direct_decisions_require_live_order_and_correct_side() {
        use DirectAction::*;
        for (viewer, actions) in [
            (1, vec![Accept, Decline]),
            (2, vec![Cancel]),
            (3, vec![Accept, Decline, Cancel]),
        ] {
            let mut s = DirectTrades::new(viewer);
            s.open_order(9);
            load_direct(&mut s, direct_order());
            for action in actions {
                assert!(s.act(action).is_none());
            }
        }
        let mut s = DirectTrades::new(2);
        s.open_order(9);
        load_direct(
            &mut s,
            TradeOrder {
                id: 7,
                ..direct_order()
            },
        );
        assert!(s.order().error().is_some() && s.act(Accept).is_none());
        for invalid in [
            TradeOrder {
                status: "accepted".into(),
                ..direct_order()
            },
            TradeOrder {
                target_user_id: Some(2),
                ..market_order()
            },
        ] {
            s.reload();
            load_direct(&mut s, invalid);
            assert!(s.act(Accept).is_none() && s.act(Decline).is_none());
        }
    }

    #[test]
    fn every_direct_write_waits_for_order_list_and_summary_on_both_outcomes() {
        use DirectAction::*;
        for action in [Accept, Decline, Cancel] {
            for success in [false, true] {
                let mut s = DirectTrades::new(if matches!(action, Cancel) { 1 } else { 2 });
                s.open_order(9);
                load_direct(&mut s, direct_order());
                let (old_list, _) = s.next_request().unwrap();
                let (old_summary, _) = s.start_summary().unwrap();
                let (t, step) = s.act(action).unwrap();
                assert!(matches!(
                    (action, step.0),
                    (Accept, Write::AcceptDirect(9))
                        | (Decline, Write::DeclineDirect(9))
                        | (Cancel, Write::CancelDirect(9))
                ));
                s.finish(Ticket::new(), Err(Error::NotFound)).unwrap();
                s.reload();
                assert_eq!(s.order().get().unwrap().status, "pending");
                assert!(s.is_busy() && s.act(Accept).is_none() && s.act(Decline).is_none() && s.act(Cancel).is_none());
                assert!(
                    !s.open_order(5)
                        && s.start_order().is_none()
                        && s.next_request().is_none()
                        && s.start_summary().is_none()
                );
                let mut copy = s.clone();
                assert!(!copy.is_busy() && copy.act(action).is_none() && copy.start_order().is_some());
                copy.finish(t, Err(Error::NotFound)).unwrap();
                assert_eq!(
                    s.finish(
                        t,
                        if success {
                            Ok(json!(false))
                        } else {
                            Err(Error::NotFound)
                        }
                    )
                    .is_ok(),
                    success
                );
                assert!(!s.is_busy() && s.act(action).is_none());
                load_direct(&mut s, direct_order());
                let (list, req) = s.next_request().unwrap();
                assert_eq!(req.page, 1);
                let (summary, _) = s.start_summary().unwrap();
                s.apply(old_list, Ok(Page::empty())).unwrap();
                s.summary_loaded(old_summary, Ok(TradeSummary::default()));
                assert!(s.summary().is_loading() && s.list().is_loading() && s.act(action).is_none());
                s.summary_loaded(summary, Ok(TradeSummary::default()));
                assert!(s.apply(list, Err(Error::NotFound)).is_err());
                assert!(s.act(action).is_none());
                let (list, _) = s.next_request().unwrap();
                s.apply(list, Ok(Page::empty())).unwrap();
                let (new, _) = s.act(action).unwrap();
                assert_ne!(t, new);
                s.finish(t, Ok(Value::Null)).unwrap();
                assert!(s.is_busy());
            }
        }
    }

    fn recipes(count: u64, allowed: bool) -> ChaosExchange {
        ChaosExchange {
            recipes: vec![
                ChaosRecipe {
                    key: "small".into(),
                    input_count: count,
                    can_exchange: allowed,
                    ..Default::default()
                },
                ChaosRecipe {
                    key: "large".into(),
                    input_count: 4,
                    can_exchange: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    fn inventory(ids: &[u64], more: bool) -> Page<InventoryItem> {
        Page {
            items: ids
                .iter()
                .map(|id| {
                    serde_json::from_value(json!({
                        "id": id,
                        "item": {"id": 777},
                        "locked": *id == 8,
                        "user_locked": *id == 9
                    }))
                    .unwrap()
                })
                .collect(),
            has_next: more,
            ..Page::empty()
        }
    }

    fn constants(enabled: bool) -> CardConstants {
        CardConstants {
            chaos_exchange_enabled: enabled,
            ..Default::default()
        }
    }

    fn load_recipes(c: &mut Chaos, count: u64, allowed: bool) {
        let (t, _) = c.start_recipes().unwrap();
        c.recipes_loaded(t, Ok(recipes(count, allowed)));
    }

    #[test]
    fn chaos_respects_constants_and_recipe_availability() {
        let mut c = Chaos::default();
        let (old, _) = c.start_constants().unwrap();
        c.set_constants(constants(false));
        c.constants_loaded(old, Ok(constants(true)));
        assert!(!c.enabled() && c.start_recipes().is_none() && !c.choose_recipe("small") && c.exchange().is_none());
        c.reload();
        let (new, _) = c.start_constants().unwrap();
        c.constants_loaded(old, Err(Error::NotFound));
        assert!(c.constants().is_loading());
        c.constants_loaded(new, Ok(constants(true)));
        load_recipes(&mut c, 1, false);
        assert!(!c.choose_recipe("wrong") && c.choose_recipe("small"));
        let (t, _) = c.next_cards_request().unwrap();
        c.apply_cards(t, Ok(inventory(&[1], false))).unwrap();
        assert!(!c.select(1, true) && c.exchange().is_none());
        c.set_constants(constants(false));
        assert!(c.recipes().get().is_none() && c.next_cards_request().is_none());
    }

    #[test]
    fn chaos_uses_fitting_instances_and_resets_selection_with_filter_or_recipe() {
        let mut c = Chaos::default();
        c.set_constants(constants(true));
        load_recipes(&mut c, 0, true);
        c.choose_recipe("small");
        let (t, req) = c.next_cards_request().unwrap();
        assert_eq!((req.0.as_str(), req.1.page), ("small", 1));
        c.apply_cards(t, Ok(inventory(&[1, 2, 8, 9], true))).unwrap();
        assert!(!c.select(777, true) && !c.select(8, true) && !c.select(9, true));
        assert!(c.select(1, true) && !c.select(1, true) && c.select(2, true));
        assert!(c.exchange().is_none());
        let (t, req) = c.next_cards_request().unwrap();
        assert_eq!(req.1.page, 2);
        c.apply_cards(t, Ok(inventory(&[2, 3, 4], true))).unwrap();
        assert_eq!(c.cards().items().len(), 6);
        assert!(c.select(3, true) && !c.select(4, true) && c.clone().exchange().is_some());
        assert!(c.select(3, false) && c.exchange().is_none());
        let (old, _) = c.next_cards_request().unwrap();
        c.set_filter(ChaosCardsQuery {
            search: "поиск".into(),
            page: 99,
            ..Default::default()
        });
        assert!(c.selection().is_empty());
        let (filtered, req) = c.next_cards_request().unwrap();
        assert_eq!((req.1.page, req.1.search.as_str()), (1, "поиск"));
        c.apply_cards(old, Ok(inventory(&[1], false))).unwrap();
        assert!(c.cards().is_loading() && !c.select(1, true));
        c.apply_cards(filtered, Ok(inventory(&[2, 3], true))).unwrap();
        c.select(2, true);
        let (old, _) = c.next_cards_request().unwrap();
        assert!(c.choose_recipe("large") && c.selection().is_empty());
        let (t, req) = c.next_cards_request().unwrap();
        assert_eq!((req.0.as_str(), req.1.page), ("large", 1));
        c.apply_cards(old, Err(Error::NotFound)).unwrap();
        c.apply_cards(t, Ok(inventory(&[1, 2, 3, 4], false))).unwrap();
        for id in [1, 2, 3] {
            assert!(c.select(id, true));
        }
        assert!(c.exchange().is_none() && c.select(4, true));
        assert_eq!(c.exchange().unwrap().1.1, [1, 2, 3, 4]);
    }

    #[test]
    fn chaos_consumes_one_step_and_rereads_both_inputs_on_both_outcomes() {
        for success in [false, true] {
            let mut c = Chaos::default();
            c.set_constants(constants(true));
            load_recipes(&mut c, 1, true);
            c.choose_recipe("small");
            let (t, _) = c.next_cards_request().unwrap();
            c.apply_cards(t, Ok(inventory(&[5], true))).unwrap();
            let (old_page, _) = c.next_cards_request().unwrap();
            assert!(c.select(5, true));
            let (t, step) = c.exchange().unwrap();
            assert_eq!((step.0.as_str(), step.1.as_slice()), ("small", &[5][..]));
            c.finish(Ticket::new(), Err(Error::NotFound)).unwrap();
            c.reload();
            assert!(c.is_busy() && c.exchange().is_none() && !c.select(5, false) && !c.choose_recipe("large"));
            assert!(c.selection().contains(&5) && c.last_result().is_none() && c.cards().items().len() == 1);
            assert!(c.start_recipes().is_none() && c.next_cards_request().is_none());
            let mut copy = c.clone();
            copy.finish(t, Err(Error::NotFound)).unwrap();
            assert!(!copy.is_busy() && copy.selection().is_empty() && copy.start_recipes().is_some());
            let result = if success {
                Ok(ChaosResult {
                    raw: json!({"unexpected":1}),
                    output_card: None,
                })
            } else {
                Err(Error::NotFound)
            };
            assert_eq!(c.finish(t, result).is_ok(), success);
            assert!(
                !c.is_busy() && c.selection().is_empty() && c.cards().items().is_empty() && c.recipes().get().is_none()
            );
            assert_eq!(
                c.last_result().map(|r| &r.raw),
                success.then_some(&json!({"unexpected":1}))
            );
            assert!(c.exchange().is_none() && c.next_cards_request().is_none());
            let (recipes_ticket, _) = c.start_recipes().unwrap();
            c.recipes_loaded(Ticket::new(), Ok(recipes(1, true)));
            assert!(c.recipes().is_loading());
            c.recipes_loaded(recipes_ticket, Err(Error::NotFound));
            assert!(c.next_cards_request().is_none());
            load_recipes(&mut c, 1, true);
            let (page, req) = c.next_cards_request().unwrap();
            assert_eq!(req.1.page, 1);
            c.apply_cards(old_page, Ok(inventory(&[5], false))).unwrap();
            assert!(c.cards().is_loading() && !c.select(5, true));
            c.apply_cards(page, Ok(inventory(&[6], false))).unwrap();
            assert!(c.exchange().is_none() && c.select(6, true));
            let (next, _) = c.exchange().unwrap();
            assert_ne!(t, next);
            c.finish(t, Err(Error::NotFound)).unwrap();
            assert!(c.is_busy());
            assert!(c.finish(next, Err(Error::NotFound)).is_err());
            assert_eq!(c.last_result().is_some(), success);
        }
    }

    #[test]
    fn history_restarts_filters_and_isolates_options_and_instance_tickets() {
        let mut h = History::new(6);
        let (opts, _) = h.start_options().unwrap();
        h.options_loaded(Ticket::new(), Err(Error::NotFound));
        assert!(h.options().is_loading());
        h.options_loaded(opts, Ok(CardHistoryOptions::default()));
        let (t, req) = h.next_request().unwrap();
        assert_eq!((req.0, req.1.page), (6, 1));
        let entry = |id| CardHistoryEntry {
            instance_id: id,
            card: None,
            last_event: None,
        };
        h.apply(
            t,
            Ok(Page {
                items: vec![entry(1), entry(1)],
                has_next: true,
                ..Page::empty()
            }),
        )
        .unwrap();
        assert_eq!(h.list().items().len(), 1);
        h.set_filter(CardHistoryQuery {
            page: 99,
            ..Default::default()
        });
        let (old, req) = h.next_request().unwrap();
        assert_eq!(req.1.page, 2);
        h.open_instance(11);
        let (old_instance, req) = h.start_instance().unwrap();
        assert_eq!(req.0, 11);
        h.set_filter(CardHistoryQuery {
            page: 99,
            text: "новое".into(),
            op_types: vec!["destroy".into()],
            ..Default::default()
        });
        let (t, req) = h.next_request().unwrap();
        assert_eq!(
            (req.1.page, req.1.text.as_str(), req.1.op_types[0].as_str()),
            (1, "новое", "destroy")
        );
        h.apply(
            old,
            Ok(Page {
                items: vec![entry(3)],
                ..Page::empty()
            }),
        )
        .unwrap();
        assert!(h.list().is_loading() && h.options().get().is_some() && h.instance().is_loading());
        h.apply(t, Ok(Page::empty())).unwrap();
        assert!(h.list().items().is_empty());
        h.open_instance(12);
        let (new, req) = h.start_instance().unwrap();
        assert_eq!(req.0, 12);
        h.instance_loaded(old_instance, Ok(CardInstanceHistory::default()));
        assert!(h.instance().is_loading());
        let mut copy = h.clone();
        let (own, _) = copy.start_instance().unwrap();
        copy.instance_loaded(new, Err(Error::NotFound));
        assert!(copy.instance().is_loading());
        copy.instance_loaded(own, Ok(CardInstanceHistory::default()));
        h.instance_loaded(new, Err(Error::NotFound));
        assert!(copy.instance().get().is_some() && h.instance().error().is_some());
        h.reload();
        let (fresh, _) = h.start_options().unwrap();
        h.options_loaded(opts, Ok(CardHistoryOptions::default()));
        assert!(h.options().is_loading());
        h.options_loaded(fresh, Err(Error::NotFound));
        assert!(h.options().error().is_some() && h.start_options().is_some());
    }
}
