//! Economy Stage E (docs/design/economy.md §6.3, §6.4, §7.2): the **Gringotts Exchange**, an order
//! book per item at the goblin banker's counter (owl orders from the Owlery), and the chat / bot
//! command that delivers goods to a shopkeeper's **commission**. Wire types and the rules both
//! sides share; the server decides everything.
//!
//! - Limit **sell** orders escrow the items, **buy** orders escrow the galleons; orders match by
//!   price, then time; a partial fill is fine; an order never fills against its own account.
//! - Fees: [`LISTING_FEE_PCT`] % to list (at least 1 g, never refunded); the goblins' tax on each
//!   sale (5 %, 2.5 % on Market Day: the server sends the rate in force).
//! - Fills, cancels and expiries travel by Owl Post (collected at the Owlery or the Post Office).

use serde::{Deserialize, Serialize};

use crate::inventory::Money;

/// The listing fee, percent of the order's value (at least 1 g; not refunded).
pub const LISTING_FEE_PCT: u32 = 1;

/// The listing fee for `qty` at `price`: 1 % rounded up, at least 1 g.
pub fn listing_fee(qty: u32, price: Money) -> Money {
    let v = qty as u64 * price as u64;
    (v * LISTING_FEE_PCT as u64).div_ceil(100).max(1).min(Money::MAX as u64) as Money
}

/// The goblins' cut of a sale worth `value` at `permille` ‰ (rounded down; a 1 g sale pays none).
pub fn tax(value: Money, permille: u32) -> Money {
    (value as u64 * permille as u64 / 1000) as Money
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Side {
    #[default]
    Buy,
    Sell,
}

/// One of my open orders.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct OrderEntry {
    pub id: i64,
    pub side: Side,
    pub item: String,
    pub price: Money,
    /// Units still open.
    pub qty: u32,
    /// Units filled so far.
    pub filled: u32,
    /// Unix seconds it lapses (its escrow comes back by owl).
    pub expires_at: i64,
}

/// One item's market as the counter shows it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct Quote {
    pub item: String,
    /// Lowest sell order (price, units at that price).
    pub ask: Option<(Money, u32)>,
    /// Highest buy order.
    pub bid: Option<(Money, u32)>,
    pub last: Option<Money>,
    pub volume_24h: u32,
    pub median_7d: Option<Money>,
    /// The band orders must fall in (0.25 × – 4 × the reference price).
    pub band: (Money, Money),
}

/// One price level of a book.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Level {
    pub price: Money,
    pub qty: u32,
}

/// Client -> server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum ExchangeRequest {
    /// The market list and my orders.
    Open,
    /// One item's book.
    Book(String),
    Place { side: Side, item: String, qty: u32, price: Money },
    Cancel(i64),
}

/// Server -> the asking player.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct ExchangeSync {
    pub ok: bool,
    pub reason: String,
    /// At the Gringotts counter (or ordering by owl from the Owlery).
    pub at_counter: bool,
    /// The goblins' tax in force, ‰ (50 = 5 %).
    pub tax_permille: u32,
    /// Saturday: Market Day.
    pub market_day: bool,
    /// A market event's title ("Goblin Unrest"), empty when none.
    pub event: String,
    pub quotes: Vec<Quote>,
    pub mine: Vec<OrderEntry>,
    /// The book asked for: (item, asks low to high, bids high to low).
    pub book: Option<(String, Vec<Level>, Vec<Level>)>,
}

/// A command typed in chat or given as a bot step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Exchange(ExchangeRequest),
    /// Deliver goods to a shopkeeper's commission (`None`: the first one this shop posted).
    Deliver(Option<String>),
}

/// `/ex [open] | book <item> | buy|sell <item> <qty> <price> | cancel <id>` (also `/exchange`), and
/// `/deliver [commission]`.
pub fn parse_command(line: &str) -> Option<Command> {
    let line = line.trim().strip_prefix('/')?;
    let w: Vec<&str> = line.split_whitespace().collect();
    let head = w.first()?.to_ascii_lowercase();
    if head == "deliver" {
        return Some(Command::Deliver(w.get(1).map(|s| (*s).to_owned())));
    }
    if head != "ex" && head != "exchange" {
        return None;
    }
    let req = match w.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
        None | Some("open") => ExchangeRequest::Open,
        Some("book") => ExchangeRequest::Book((*w.get(2)?).to_owned()),
        Some(s @ ("buy" | "sell")) => {
            let side = if s == "buy" { Side::Buy } else { Side::Sell };
            ExchangeRequest::Place { side, item: (*w.get(2)?).to_owned(), qty: w.get(3)?.parse().ok()?, price: w.get(4)?.trim_end_matches('g').parse().ok()? }
        }
        Some("cancel") => ExchangeRequest::Cancel(w.get(2)?.parse().ok()?),
        _ => return None,
    };
    Some(Command::Exchange(req))
}

/// Registers this module's messages (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut bevy::prelude::App) {
    use lightyear::prelude::*;
    app.register_message::<ExchangeRequest>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<ExchangeSync>().add_direction(NetworkDirection::ServerToClient);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fees() {
        assert_eq!(listing_fee(1, 10), 1, "at least 1 g");
        assert_eq!(listing_fee(10, 60), 6, "1 % of 600");
        assert_eq!(listing_fee(3, 61), 2, "rounded up");
        assert_eq!(tax(100, 50), 5);
        assert_eq!(tax(100, 25), 2, "Market Day, rounded down");
        assert_eq!(tax(19, 50), 0);
    }

    #[test]
    fn chat_commands() {
        let ex = |r| Some(Command::Exchange(r));
        assert_eq!(parse_command("/ex"), ex(ExchangeRequest::Open));
        assert_eq!(parse_command("/exchange book Maxima"), ex(ExchangeRequest::Book("Maxima".into())));
        assert_eq!(parse_command("/ex sell Maxima 3 55"), ex(ExchangeRequest::Place { side: Side::Sell, item: "Maxima".into(), qty: 3, price: 55 }));
        assert_eq!(parse_command("/EX buy LeechJuice 10 25g"), ex(ExchangeRequest::Place { side: Side::Buy, item: "LeechJuice".into(), qty: 10, price: 25 }));
        assert_eq!(parse_command("/ex cancel 77"), ex(ExchangeRequest::Cancel(77)));
        assert_eq!(parse_command("/ex buy Maxima"), None);
        assert_eq!(parse_command("/deliver"), Some(Command::Deliver(None)));
        assert_eq!(parse_command("/deliver commission:3@d9"), Some(Command::Deliver(Some("commission:3@d9".into()))));
        assert_eq!(parse_command("/trade Bea"), None);
    }

    #[test]
    fn wire_round_trip() {
        fn rt<T: Serialize + for<'a> Deserialize<'a> + PartialEq + std::fmt::Debug>(v: T) {
            let b = postcard::to_allocvec(&v).expect("postcard");
            assert_eq!(postcard::from_bytes::<T>(&b).expect("back"), v);
        }
        for r in [ExchangeRequest::Open, ExchangeRequest::Book("Maxima".into()), ExchangeRequest::Place { side: Side::Sell, item: "Maxima".into(), qty: 2, price: 50 }, ExchangeRequest::Cancel(9)] {
            rt(r);
        }
        rt(ExchangeSync {
            ok: true,
            reason: String::new(),
            at_counter: true,
            tax_permille: 50,
            market_day: false,
            event: "Goblin Unrest".into(),
            quotes: vec![Quote { item: "Maxima".into(), ask: Some((55, 3)), bid: Some((40, 1)), last: Some(50), volume_24h: 12, median_7d: Some(52), band: (15, 240) }],
            mine: vec![OrderEntry { id: 1, side: Side::Buy, item: "Maxima".into(), price: 40, qty: 1, filled: 0, expires_at: 99 }],
            book: Some(("Maxima".into(), vec![Level { price: 55, qty: 3 }], vec![Level { price: 40, qty: 1 }])),
        });
    }
}
