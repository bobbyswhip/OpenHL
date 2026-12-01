//! The gold ledger (docs/design/economy.md §10 Stage A): every write to `Inventory.money` goes
//! through [`credit`], [`debit`], [`debit_upto`] or [`adjust`] with a [`Reason`]. The reason is
//! kept on the inventory (aggregated per reason, so it stays tiny) until `persist` writes the
//! next audit baseline; [`audit_rows`] then turns it into one exact `audit_log` gold row per
//! reason instead of the 30 s diff's inferred kind (`economy-audit.md` §1, leak §2.4.6).
//!
//! `OPENHL_ECON_LEDGER=0`: the reasons are still recorded but ignored, so the audit rows are the
//! old inferred kinds (`buy` / `sell` / `loot` / `gold` / `change`, or the one pushed reason).

use std::sync::Mutex;

use shared::inventory::Money;

use crate::{inventory::Inventory, store::AuditEntry};

/// Where gold came from or went (`audit_log.kind`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Reason {
    /// A quest, task, challenge or collection reward (`quests::pay`).
    Quest,
    /// A server-wide happening goal reward.
    Happening,
    /// An Overland chest (or a Flying Keys / house chest).
    Chest,
    /// A dungeon chest's purse or Knuts (once per account, dungeon and day).
    DungeonPurse,
    /// Selling to a shopkeeper (the capped buy-back).
    Sell,
    /// Buying from a shopkeeper.
    Buy,
    /// Floo Powder bought (a sink with lore).
    Floo,
    /// A curfew fine.
    Fine,
    /// An exam retake fee.
    ExamFee,
    /// A Contested knock-out (a transfer between players).
    Pvp,
    /// Gringotts deposit / withdrawal (a transfer within the account).
    Bank,
    /// `/gold` and other operator changes.
    Admin,
    /// A plugin's `economy.gold` effect.
    Plugin(String),
    /// Economy Stage D: galleons moved through the trade window (a transfer).
    Trade,
    /// Economy Stage D: galleons sent in a letter (out at sending, in at collection; a transfer).
    Mail,
    /// Economy Stage D: Cash on Delivery paid by a recipient, and its galleons back to the sender (a transfer).
    Cod,
    /// Economy Stage D: Owl Post postage (a sink).
    Postage,
    /// Economy Stage C (and later stages): an audit kind named by its caller — `plot_rent`,
    /// `licence`, `pen` (sinks), `fence` (the poacher fence's payout, a capped faucet).
    Kind(&'static str),
}

impl Reason {
    pub fn kind(&self) -> String {
        match self {
            Reason::Quest => "quest".into(),
            Reason::Happening => "happening".into(),
            Reason::Chest => "chest".into(),
            Reason::DungeonPurse => "dungeon_purse".into(),
            Reason::Sell => "sell".into(),
            Reason::Buy => "buy".into(),
            Reason::Floo => "floo".into(),
            Reason::Fine => "fine".into(),
            Reason::ExamFee => "exam_fee".into(),
            Reason::Pvp => "pvp".into(),
            Reason::Bank => "bank".into(),
            Reason::Admin => "admin".into(),
            Reason::Plugin(id) => format!("plugin:{id}"),
            Reason::Trade => "trade".into(),
            Reason::Mail => "mail".into(),
            Reason::Cod => "cod".into(),
            Reason::Postage => "postage".into(),
            Reason::Kind(k) => (*k).into(),
        }
    }

    /// The reason a chest-claim id pays its Knuts under (`persist::ChestClaimed` ids:
    /// `quest:<...>`, `quest:happening:<...>`, `dungeon:<key>:<id>#<cycle>`, `flying_key:<...>`,
    /// `house_chest:reward`, or a bare HL chest id for an Overland chest).
    pub fn of_claim(id: &str) -> Reason {
        if id.starts_with("quest:happening:") || id.starts_with("happening:") {
            Reason::Happening
        } else if id.starts_with("quest:") {
            Reason::Quest
        } else if id.starts_with("dungeon:") {
            Reason::DungeonPurse
        } else {
            Reason::Chest
        }
    }
}

/// Is this claim an Overland chest? Every other claim is namespaced in lowercase by its system
/// (`quest:`, `dungeon:`, `worldboss:`, `flying_key:`, `house_chest:`, `cupboard:`, `happening:`);
/// a chest's id is its HL `<level>:<actor>` (`SUB_ClockTower_Tech:BP_S_Container17`), so the old
/// "no colon" test matched no real chest and the once-per-account coin never applied (rc149).
/// `OPENHL_CHEST_COIN_REAL_IDS=0` restores that test.
pub fn is_overland_chest(id: &str) -> bool {
    match id.split_once(':') {
        None => true,
        Some((ns, _)) => shared::social::env_on("OPENHL_CHEST_COIN_REAL_IDS") && !ns.is_empty() && ns.chars().any(|c| c.is_ascii_uppercase()),
    }
}

/// Kinds that move gold between holders without creating or destroying it (`/economy report`).
pub fn is_transfer(kind: &str) -> bool {
    // Economy Stage E: `exchange` is galleons into / out of the Exchange's escrow (its tax pairs with an
    // `exchange` row on the seller); `exchange_fee` and `exchange_tax` are sinks.
    // Economy Stage G: `stall` is a Market Day stall sale between two players (`stall_tax` and
    // `stall_rent` are sinks).
    // Social pass: `duel` is a formal duel's wager (into escrow on accept, the pot to the winner or back).
    matches!(kind, "pvp" | "bank" | "bank_deposit" | "bank_withdraw" | "trade" | "mail" | "cod" | "exchange" | "stall" | "duel")
}

/// The gold movements since the inventory's last audit baseline, one net amount per reason.
#[derive(Default, Debug)]
pub struct Ledger(Mutex<Vec<(String, i64)>>);

impl Ledger {
    fn push(&self, kind: String, delta: i64) {
        if delta == 0 {
            return;
        }
        let mut v = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match v.iter_mut().find(|(k, _)| *k == kind) {
            Some(e) => e.1 += delta,
            None => v.push((kind, delta)),
        }
    }

    /// Everything recorded since the last call (the caller writes the audit baseline).
    pub fn take(&self) -> Vec<(String, i64)> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    #[cfg(test)]
    pub fn peek(&self) -> Vec<(String, i64)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// `OPENHL_ECON_LEDGER=0`: audit kinds are inferred from the 30 s diff, as before Stage A.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_ECON_LEDGER"))
}

/// Adds `n` (saturating); the amount actually added.
pub fn credit(inv: &mut Inventory, n: Money, reason: Reason) -> Money {
    let before = inv.money;
    inv.money = inv.money.saturating_add(n);
    let got = inv.money - before;
    inv.ledger.push(reason.kind(), got as i64);
    got
}

/// Takes exactly `n`, or nothing (`false`) when the purse holds less.
pub fn debit(inv: &mut Inventory, n: Money, reason: Reason) -> bool {
    if inv.money < n {
        return false;
    }
    inv.money -= n;
    inv.ledger.push(reason.kind(), -(n as i64));
    true
}

/// Takes up to `n` (a fine never goes below zero); the amount taken.
pub fn debit_upto(inv: &mut Inventory, n: Money, reason: Reason) -> Money {
    let n = n.min(inv.money);
    inv.money -= n;
    inv.ledger.push(reason.kind(), -(n as i64));
    n
}

/// Adds a signed amount, clamped to the purse's range (admin and plugin changes).
pub fn adjust(inv: &mut Inventory, delta: i64, reason: Reason) -> Money {
    let before = inv.money;
    inv.money = (inv.money as i64 + delta).clamp(0, Money::MAX as i64) as Money;
    inv.ledger.push(reason.kind(), inv.money as i64 - before as i64);
    inv.money
}

/// The gold audit rows for a diff whose total gold change is `gold` (new balance `balance`):
/// one row per ledger reason, plus a residual row of `fallback` (the inferred kind) for any part
/// the ledger doesn't explain. `use_ledger = false` is the pre-Stage-A single row.
pub fn gold_rows(gold: i64, balance: Money, ledger: &[(String, i64)], fallback: &str, use_ledger: bool) -> Vec<AuditEntry> {
    let row = |kind: &str, d: i64| AuditEntry { kind: kind.into(), item_id: None, qty_delta: 0, gold_delta: d, detail: format!("balance {balance}") };
    if !use_ledger || ledger.is_empty() {
        return if gold != 0 { vec![row(fallback, gold)] } else { vec![] };
    }
    let mut out: Vec<AuditEntry> = ledger.iter().filter(|(_, d)| *d != 0).map(|(k, d)| row(k, *d)).collect();
    let rest = gold - ledger.iter().map(|(_, d)| d).sum::<i64>();
    if rest != 0 {
        out.push(row(fallback, rest));
    }
    out
}

/// The kind item rows of the same diff carry: the pushed reason, else the ledger's only reason,
/// else the inferred kind.
pub fn item_kind<'a>(pushed: Option<&'a str>, ledger: &'a [(String, i64)], inferred: &'a str, use_ledger: bool) -> &'a str {
    if let Some(p) = pushed {
        return p;
    }
    match ledger {
        [(k, _)] if use_ledger => k,
        _ => inferred,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overland_chests_are_told_from_namespaced_claims() {
        for id in ["SUB_ClockTower_Tech:BP_S_Container17", "Chest_Sim_0000"] {
            assert!(is_overland_chest(id), "{id}");
        }
        for id in ["quest:q1", "happening:x", "dungeon:Cav_Dungeon_06:Chest1#3", "worldboss:1:2", "flying_key:Cab", "house_chest:reward", "cupboard:A:Item"] {
            assert!(!is_overland_chest(id), "{id}");
        }
    }

    fn bag(money: Money) -> Inventory {
        Inventory { money, ..Default::default() }
    }

    #[test]
    fn writers_record_their_reason() {
        let mut inv = bag(100);
        assert_eq!(credit(&mut inv, 40, Reason::Quest), 40);
        assert!(debit(&mut inv, 30, Reason::Buy));
        assert!(!debit(&mut inv, 1000, Reason::Buy), "not enough: nothing taken");
        assert_eq!(debit_upto(&mut inv, 500, Reason::Fine), 110);
        assert_eq!(inv.money, 0);
        adjust(&mut inv, 25, Reason::Plugin("shop".into()));
        adjust(&mut inv, -5, Reason::Admin);
        credit(&mut inv, 7, Reason::Quest);
        assert_eq!(inv.ledger.peek(), vec![("quest".into(), 47), ("buy".into(), -30), ("fine".into(), -110), ("plugin:shop".into(), 25), ("admin".into(), -5)]);
        assert_eq!(inv.ledger.take().len(), 5);
        assert!(inv.ledger.peek().is_empty());
    }

    #[test]
    fn saturating_credit_records_what_was_added() {
        let mut inv = bag(Money::MAX - 3);
        assert_eq!(credit(&mut inv, 10, Reason::Sell), 3);
        assert_eq!(inv.ledger.peek(), vec![("sell".into(), 3)]);
    }

    #[test]
    fn gold_rows_split_by_reason_with_a_residual() {
        let l = vec![("dungeon_purse".to_string(), 30), ("sell".to_string(), 12)];
        let rows = gold_rows(50, 250, &l, "gold", true);
        assert_eq!(rows.iter().map(|r| (r.kind.as_str(), r.gold_delta)).collect::<Vec<_>>(), vec![("dungeon_purse", 30), ("sell", 12), ("gold", 8)]);
        // The escape: one inferred row, as before.
        let old = gold_rows(50, 250, &l, "gold", false);
        assert_eq!(old.iter().map(|r| (r.kind.as_str(), r.gold_delta)).collect::<Vec<_>>(), vec![("gold", 50)]);
        assert!(gold_rows(0, 1, &[], "x", true).is_empty());
        assert_eq!(item_kind(None, &l[..1], "loot", true), "dungeon_purse");
        assert_eq!(item_kind(None, &l, "loot", true), "loot");
        assert_eq!(item_kind(Some("floo"), &l, "loot", true), "floo");
    }

    #[test]
    fn claim_ids_map_to_reasons() {
        assert_eq!(Reason::of_claim("quest:daily_page@d20123"), Reason::Quest);
        assert_eq!(Reason::of_claim("quest:happening:incursion:5"), Reason::Happening);
        assert_eq!(Reason::of_claim("dungeon:Castle_Dungeon_1:Chest_3#0"), Reason::DungeonPurse);
        assert_eq!(Reason::of_claim("Chest_Overland_12"), Reason::Chest);
        assert_eq!(Reason::of_claim("house_chest:reward"), Reason::Chest);
    }
}
