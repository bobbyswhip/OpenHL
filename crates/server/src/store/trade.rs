//! Economy Stage D (docs/design/economy.md §6.1, §6.2, §9): the rows of the trade window and the
//! Owl Post, written in one transaction with every inventory they touch, with audit rows, so an
//! item is never in two places (or in none) after a crash (economy-audit.md §2.4.7: a trade built
//! on the 30 s diff would dupe).
//!
//! - `trades`: one row per committed trade; its id is the idempotency key (a second commit of the
//!   same id fails on the primary key and rolls the whole transaction back). Both characters'
//!   inventories and their paired `audit_log` rows (kind `trade`, detail `trade <id> with <char>`)
//!   land in the same transaction.
//! - `mail` + `mail_items`: the Owl Post's escrow. A letter's items and galleons leave the sender
//!   in the transaction that inserts the letter; they reach the recipient in the transaction that
//!   marks it collected (conditionally: a letter is collected once). A Cash on Delivery payment
//!   travels back as a new letter in the collecting transaction. Uncollected letters go back to
//!   their sender after `expires_at` (an `UPDATE` that swaps sender and recipient: the escrow
//!   never leaves the table).

use super::db::{Db, DbExt, OptionalExtension};
use crate::params;

use super::{AuditEntry, InvSnapshot};

/// One side of a committed trade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeSide {
    pub account: i64,
    pub character: i64,
    /// The character's whole inventory after the trade.
    pub inv: InvSnapshot,
    /// Its audit rows (kind `trade`).
    pub audit: Vec<AuditEntry>,
    /// What this side gave (for the `trades` row).
    pub gave_gold: u32,
    pub gave_items: Vec<(String, u32)>,
}

/// Everything [`super::Repo::commit_trade`] writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeCommit {
    /// The idempotency key (minted by the server: unique across restarts).
    pub id: i64,
    pub sides: [TradeSide; 2],
}

/// `item:qty,item:qty`.
fn items_text(items: &[(String, u32)]) -> String {
    items.iter().map(|(i, q)| format!("{i}:{q}")).collect::<Vec<_>>().join(",")
}

pub(super) fn commit_trade(tx: &dyn Db, t: &TradeCommit, now: i64) -> anyhow::Result<()> {
    anyhow::ensure!(t.sides[0].character != t.sides[1].character, "a trade needs two characters");
    let [a, b] = &t.sides;
    tx.execute(
        "INSERT INTO trades (id, at, a_character, b_character, a_gold, b_gold, a_items, b_items) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![t.id, now, a.character, b.character, a.gave_gold as i64, b.gave_gold as i64, items_text(&a.gave_items), items_text(&b.gave_items)],
    )?;
    for s in &t.sides {
        super::sqlite::write_inventory(tx, s.account, s.character, &s.inv, &s.audit, now)?;
    }
    Ok(())
}

/// One letter row (with its parcel).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct MailRow {
    /// Minted by the server (the idempotency key).
    pub id: i64,
    /// `None` once the sending character is deleted.
    pub sender_id: Option<i64>,
    pub sender_name: String,
    pub recipient_id: i64,
    /// `letter`, `cod_payment`, `returned`.
    pub kind: String,
    pub text: String,
    pub gold: u32,
    pub cod: u32,
    pub postage: u32,
    pub items: Vec<(String, u32)>,
    pub sent_at: i64,
    pub deliver_at: i64,
    /// 0: never goes back.
    pub expires_at: i64,
}

/// A change inside [`super::Repo::commit_mail`]'s transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MailOp {
    /// A new letter (its parcel already left the sender's inventory, given with the op).
    Send(MailRow),
    /// The recipient takes a delivered letter's parcel (its COD already paid from the inventory
    /// given with the op); `reply` carries the COD galleons back to the sender.
    Collect { id: i64, recipient: i64, reply: Option<MailRow> },
    /// The recipient sends a delivered letter back unopened; it reaches the sender at `deliver_at`.
    Return { id: i64, recipient: i64, deliver_at: i64 },
    /// Lore-loop §2: a server-written issue (the Daily Prophet; no sender, no parcel) of `kind`, printed
    /// at `sent_at`. Not written if the recipient already has an issue of that kind printed at or after
    /// it (`Ok(false)`); otherwise it replaces their unread issue of that kind, so one waits at most.
    Issue(MailRow),
}

/// A recipient looked up by name: (character id, account id, exact name, letters waiting).
pub type Recipient = (i64, i64, String, u32);

pub(super) fn insert_mail(tx: &dyn Db, m: &MailRow) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO mail (id, sender_id, sender_name, recipient_id, kind, text, gold, cod, postage, sent_at, deliver_at, expires_at, state, notified)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'sent', 0)",
        params![m.id, m.sender_id, m.sender_name, m.recipient_id, m.kind, m.text, m.gold as i64, m.cod as i64, m.postage as i64, m.sent_at, m.deliver_at, m.expires_at],
    )?;
    let mut ins = tx.prepare("INSERT INTO mail_items (mail_id, item_id, qty) VALUES (?1, ?2, ?3) ON CONFLICT (mail_id, item_id) DO UPDATE SET qty = mail_items.qty + excluded.qty")?;
    for (id, q) in m.items.iter().filter(|(_, q)| *q > 0) {
        ins.execute(params![m.id, id, *q as i64])?;
    }
    Ok(())
}

/// The op and (if given) the character's inventory; `Ok(false)`: the letter was not there to
/// collect / return (already handled, not yet delivered, someone else's): nothing was written.
pub(super) fn commit_mail(tx: &dyn Db, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, op: &MailOp, now: i64) -> anyhow::Result<bool> {
    match op {
        MailOp::Send(m) => insert_mail(tx, m)?,
        MailOp::Collect { id, recipient, reply } => {
            let n = tx.execute("UPDATE mail SET state = 'collected', collected_at = ?3 WHERE id = ?1 AND recipient_id = ?2 AND state = 'sent' AND deliver_at <= ?3", params![id, recipient, now])?;
            if n != 1 {
                return Ok(false);
            }
            if let Some(r) = reply {
                insert_mail(tx, r)?;
            }
        }
        MailOp::Return { id, recipient, deliver_at } => {
            if !return_one(tx, Some((*id, *recipient)), *deliver_at, now)? {
                return Ok(false);
            }
        }
        MailOp::Issue(m) => {
            anyhow::ensure!(m.sender_id.is_none() && m.items.is_empty() && m.gold == 0 && m.cod == 0, "an issue has no sender and no parcel");
            let had: i64 = tx.query_row("SELECT COUNT(*) FROM mail WHERE recipient_id = ?1 AND kind = ?2 AND sender_id IS NULL AND sent_at >= ?3", params![m.recipient_id, m.kind, m.sent_at], |r| r.get(0))?;
            if had > 0 {
                return Ok(false);
            }
            tx.execute("DELETE FROM mail WHERE recipient_id = ?1 AND kind = ?2 AND sender_id IS NULL AND state = 'sent'", params![m.recipient_id, m.kind])?;
            insert_mail(tx, m)?;
        }
    }
    if let Some((inv, audit)) = inv {
        super::sqlite::write_inventory(tx, account, character, inv, audit, now)?;
    }
    Ok(true)
}

/// Sends letters back to their senders (one letter, or every expired `letter`): sender and
/// recipient swap, the COD is dropped, it never expires again. `true` if any row moved.
fn return_one(tx: &dyn Db, one: Option<(i64, i64)>, deliver_at: i64, now: i64) -> anyhow::Result<bool> {
    const SET: &str = "UPDATE mail SET recipient_id = sender_id, sender_id = recipient_id,
                       sender_name = COALESCE((SELECT name FROM characters WHERE id = mail.recipient_id), sender_name),
                       kind = 'returned', cod = 0, deliver_at = ?1, expires_at = 0, notified = 0";
    let n = match one {
        Some((id, recipient)) => tx.execute(&format!("{SET} WHERE id = ?2 AND recipient_id = ?3 AND state = 'sent' AND deliver_at <= ?4 AND sender_id IS NOT NULL"), params![deliver_at, id, recipient, now])?,
        None => tx.execute(&format!("{SET} WHERE state = 'sent' AND kind = 'letter' AND expires_at > 0 AND expires_at <= ?2 AND sender_id IS NOT NULL"), params![deliver_at, now])?,
    };
    Ok(n > 0)
}

/// Every expired letter goes back to its sender (arriving at `deliver_at`); letters whose sender
/// is gone never expire; collected rows older than `prune_before` are dropped. The number returned.
pub(super) fn expire(tx: &dyn Db, deliver_at: i64, now: i64, prune_before: i64) -> anyhow::Result<u32> {
    let before: i64 = tx.query_row("SELECT COUNT(*) FROM mail WHERE state = 'sent' AND kind = 'letter' AND expires_at > 0 AND expires_at <= ?1 AND sender_id IS NOT NULL", [now], |r| r.get(0))?;
    return_one(tx, None, deliver_at, now)?;
    tx.execute("UPDATE mail SET expires_at = 0 WHERE state = 'sent' AND sender_id IS NULL AND expires_at > 0", params![])?;
    tx.execute("DELETE FROM mail WHERE state = 'collected' AND collected_at < ?1", [prune_before])?;
    Ok(before as u32)
}

pub(super) fn lookup(conn: &dyn Db, name: &str) -> anyhow::Result<Option<Recipient>> {
    let row = conn
        .query_row("SELECT id, account_id, name FROM characters WHERE lower(name) = lower(?1) ORDER BY dev, id LIMIT 1", [name.trim()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))
        .optional()?;
    let Some((id, account, name)) = row else { return Ok(None) };
    let waiting: i64 = conn.query_row("SELECT COUNT(*) FROM mail WHERE recipient_id = ?1 AND state = 'sent'", [id], |r| r.get(0))?;
    Ok(Some((id, account, name, waiting as u32)))
}

fn rows(conn: &dyn Db, sql: &str, p: impl super::db::Params) -> anyhow::Result<Vec<MailRow>> {
    let mut st = conn.prepare(sql)?;
    let mut out: Vec<MailRow> = st
        .query_map(p, |r| {
            Ok(MailRow {
                id: r.get(0)?,
                sender_id: r.get(1)?,
                sender_name: r.get(2)?,
                recipient_id: r.get(3)?,
                kind: r.get(4)?,
                text: r.get(5)?,
                gold: r.get::<_, i64>(6)?.clamp(0, u32::MAX as i64) as u32,
                cod: r.get::<_, i64>(7)?.clamp(0, u32::MAX as i64) as u32,
                postage: r.get::<_, i64>(8)?.clamp(0, u32::MAX as i64) as u32,
                items: vec![],
                sent_at: r.get(9)?,
                deliver_at: r.get(10)?,
                expires_at: r.get(11)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut it = conn.prepare("SELECT item_id, qty FROM mail_items WHERE mail_id = ?1 AND qty > 0 ORDER BY item_id")?;
    for m in &mut out {
        m.items = it.query_map([m.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32)))?.collect::<Result<_, _>>()?;
    }
    Ok(out)
}

const COLS: &str = "id, sender_id, sender_name, recipient_id, kind, text, gold, cod, postage, sent_at, deliver_at, expires_at";

/// A character's delivered, uncollected letters (oldest first).
pub(super) fn inbox(conn: &dyn Db, character: i64, now: i64) -> anyhow::Result<Vec<MailRow>> {
    rows(conn, &format!("SELECT {COLS} FROM mail WHERE recipient_id = ?1 AND state = 'sent' AND deliver_at <= ?2 ORDER BY deliver_at, id"), params![character, now])
}

/// Letters that have arrived for any of `characters` and not been announced yet: (recipient,
/// sender name). Marks them announced.
pub(super) fn due(tx: &dyn Db, characters: &[i64], now: i64) -> anyhow::Result<Vec<(i64, String)>> {
    let mut out = vec![];
    let mut sel = tx.prepare("SELECT id, sender_name FROM mail WHERE recipient_id = ?1 AND state = 'sent' AND notified = 0 AND deliver_at <= ?2")?;
    let mut upd = tx.prepare("UPDATE mail SET notified = 1 WHERE id = ?1")?;
    for &c in characters {
        let got: Vec<(i64, String)> = sel.query_map(params![c, now], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        for (id, from) in got {
            upd.execute([id])?;
            out.push((c, from));
        }
    }
    Ok(out)
}

/// What the Owl Post holds in escrow: galleons and item totals of every uncollected letter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Escrow {
    pub letters: u32,
    pub gold: i64,
    pub items: std::collections::BTreeMap<String, i64>,
}

pub(super) fn escrow(conn: &dyn Db) -> anyhow::Result<Escrow> {
    let (letters, gold): (i64, i64) = conn.query_row("SELECT COUNT(*), COALESCE(SUM(gold), 0) FROM mail WHERE state = 'sent'", params![], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut st = conn.prepare("SELECT i.item_id, SUM(i.qty) FROM mail_items i JOIN mail m ON m.id = i.mail_id WHERE m.state = 'sent' GROUP BY i.item_id")?;
    let items = st.query_map(params![], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?.collect::<Result<_, _>>()?;
    Ok(Escrow { letters: letters as u32, gold, items })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    /// Lore-loop §2: an issue reaches a reader once, and a new one replaces an unread one.
    #[test]
    fn an_issue_replaces_the_unread_one_and_comes_once() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("an_issue_replaces_the_unread_one_and_comes_once: {be}");
            an_issue_replaces_the_unread_one_and_comes_once_on(r);
        }
    }

    fn an_issue_replaces_the_unread_one_and_comes_once_on(mut r: crate::store::tests::TestRepo) {
        let [(_, ada), (_, bea)] = two_characters(&mut r);
        let issue = |id: i64, to: i64, printed: i64| MailRow { id, sender_id: None, sender_name: "The Daily Prophet".into(), recipient_id: to, kind: "prophet".into(), text: format!("issue {printed}"), sent_at: printed, deliver_at: printed, ..Default::default() };
        assert!(r.commit_mail(0, ada, None, &MailOp::Issue(issue(1, ada, 100)), 100).unwrap());
        assert!(!r.commit_mail(0, ada, None, &MailOp::Issue(issue(2, ada, 100)), 101).unwrap(), "the same issue again: nothing");
        // A letter from Bea stays; the next issue replaces the unread one.
        let letter = MailRow { id: 9, sender_id: Some(bea), sender_name: "Bea".into(), recipient_id: ada, kind: "letter".into(), text: "hi".into(), sent_at: 150, deliver_at: 150, ..Default::default() };
        assert!(r.commit_mail(0, bea, None, &MailOp::Send(letter), 150).unwrap());
        assert!(r.commit_mail(0, ada, None, &MailOp::Issue(issue(3, ada, 200)), 200).unwrap());
        let inbox = r.load_inbox(ada, 300).unwrap();
        assert_eq!(inbox.iter().map(|m| (m.id, m.kind.as_str())).collect::<Vec<_>>(), vec![(9, "letter"), (3, "prophet")]);
        // Read (collected), then the same issue never comes back; the next one does.
        assert!(r.commit_mail(0, ada, None, &MailOp::Collect { id: 3, recipient: ada, reply: None }, 300).unwrap());
        assert!(!r.commit_mail(0, ada, None, &MailOp::Issue(issue(4, ada, 200)), 310).unwrap());
        assert!(r.commit_mail(0, ada, None, &MailOp::Issue(issue(5, ada, 400)), 400).unwrap());
        assert_eq!(r.load_inbox(ada, 500).unwrap().iter().filter(|m| m.kind == "prophet").count(), 1);
        assert!(r.commit_mail(0, ada, None, &MailOp::Issue(MailRow { gold: 5, ..issue(6, ada, 600) }), 600).is_err(), "never a parcel");
        // Nothing for the expiry sweep to send back (no sender).
        assert_eq!(r.expire_mail(1000, 10_000_000, 0).unwrap(), 0);
        assert_eq!(r.load_inbox(ada, 10_000_000).unwrap().iter().filter(|m| m.kind == "prophet").count(), 1);
    }

    use super::*;
    use crate::{
        inventory::Inventory,
        store::{Repo, sqlite::SqliteRepo},
    };
    use shared::{appearance::Appearance, inventory::ItemStack, trade::Offer};

    /// A small xorshift (the server has no rand crate).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    const ITEMS: [&str; 3] = ["Wiggenweld", "Spider_Fang", "Mallowsweet"];
    const START_GOLD: u32 = 1000;
    const START_QTY: u32 = 50;

    fn two_characters(r: &mut SqliteRepo) -> [(i64, i64); 2] {
        let mut out = [(0, 0); 2];
        for (i, (acct, name)) in [("ada_acct", "Ada"), ("bea_acct", "Bea")].into_iter().enumerate() {
            let a = r.create_account(acct, "h", 1).unwrap().unwrap();
            let c = r.save_character(a.id, name, &Appearance::default(), 1).unwrap().unwrap();
            let inv = InvSnapshot { money: START_GOLD, items: ITEMS.iter().map(|i| ((*i).to_owned(), START_QTY)).collect(), ..Default::default() };
            r.save_inventory(a.id, c, &inv, &[], 1).unwrap();
            out[i] = (a.id, c);
        }
        out
    }

    fn inv_of(r: &mut SqliteRepo, c: i64) -> Inventory {
        let s = r.load_character(c).unwrap().unwrap().inventory.unwrap_or_default();
        Inventory { money: s.money, items: s.items.iter().map(|(id, q)| ItemStack { id: id.clone(), qty: *q }).collect(), ..Default::default() }
    }

    fn stack(id: &str, qty: u32) -> ItemStack {
        ItemStack { id: id.into(), qty }
    }

    /// One random trade through the server's own `trade::settle` and audit diff, committed as
    /// `trade::commit` does.
    fn one_trade(r: &mut SqliteRepo, rng: &mut Rng, chars: [(i64, i64); 2], id: i64) {
        let mut a = inv_of(r, chars[0].1);
        let mut b = inv_of(r, chars[1].1);
        let (sa, sb) = (crate::persist::inv_snapshot(&a), crate::persist::inv_snapshot(&b));
        let offer = |inv: &Inventory, rng: &mut Rng| {
            let mut o = Offer { gold: rng.below(inv.money as u64 / 4 + 1) as u32, items: vec![] };
            for it in ITEMS {
                let have = inv.qty(it);
                if have > 0 && rng.below(2) == 0 {
                    o.items.push(stack(it, 1 + rng.below(have.min(5) as u64) as u32));
                }
            }
            o
        };
        let (oa, ob) = (offer(&a, rng), offer(&b, rng));
        crate::trade::settle(&mut a, &mut b, &oa, &ob, |_| true).unwrap();
        let side = |snap: &InvSnapshot, inv: &Inventory, acct_char: (i64, i64), other: i64, o: &Offer| {
            let new = crate::persist::inv_snapshot(inv);
            let audit = crate::persist::audit_diff_ledger(snap, &new, Some("trade"), &inv.ledger.take())
                .into_iter()
                .map(|mut e| {
                    e.detail = format!("trade {id} with {other}");
                    e
                })
                .collect();
            TradeSide { account: acct_char.0, character: acct_char.1, inv: new, audit, gave_gold: o.gold, gave_items: o.items.iter().map(|s| (s.id.clone(), s.qty)).collect() }
        };
        let c = TradeCommit { id, sides: [side(&sa, &a, chars[0], chars[1].1, &oa), side(&sb, &b, chars[1], chars[0].1, &ob)] };
        r.commit_trade(&c, crate::store::now()).unwrap();
    }

    /// A letter from Ada to Bea (an item, galleons, maybe a COD), through `owlpost::take_parcel`.
    fn one_letter(r: &mut SqliteRepo, rng: &mut Rng, chars: [(i64, i64); 2], id: i64) {
        let mut a = inv_of(r, chars[0].1);
        let it = ITEMS[rng.below(3) as usize];
        if a.qty(it) == 0 || a.money < 20 {
            return;
        }
        let send = shared::trade::MailSend { to: "Bea".into(), text: "harness".into(), items: vec![stack(it, 1)], gold: rng.below(5) as u32, cod: if rng.below(2) == 0 { 7 } else { 0 } };
        let before = crate::persist::inv_snapshot(&a);
        let items = crate::owlpost::take_parcel(&mut a, &send);
        let (_, post) = crate::owlpost::send_cost(&send);
        let after = crate::persist::inv_snapshot(&a);
        let audit = crate::persist::audit_diff_ledger(&before, &after, Some("mail"), &a.ledger.take());
        let now = crate::store::now();
        let row = MailRow { id, sender_id: Some(chars[0].1), sender_name: "Ada".into(), recipient_id: chars[1].1, kind: "letter".into(), text: send.text, gold: send.gold, cod: send.cod, postage: post, items, sent_at: now, deliver_at: now - 1, expires_at: now + 600 };
        assert!(r.commit_mail(chars[0].0, chars[0].1, Some((&after, &audit)), &MailOp::Send(row), now).unwrap());
    }

    /// `who` collects everything waiting (paying CODs), as `owlpost` does.
    fn collect_all(r: &mut SqliteRepo, who: (i64, i64), other: i64, next_id: &mut i64) {
        let now = crate::store::now();
        for m in r.load_inbox(who.1, now).unwrap() {
            let mut inv = inv_of(r, who.1);
            let before = crate::persist::inv_snapshot(&inv);
            if crate::owlpost::open_parcel(&mut inv, &m).is_err() {
                continue;
            }
            let after = crate::persist::inv_snapshot(&inv);
            let audit = crate::persist::audit_diff_ledger(&before, &after, Some("mail"), &inv.ledger.take());
            *next_id += 1;
            let reply = (m.cod > 0).then(|| MailRow { id: *next_id, sender_id: Some(who.1), sender_name: "x".into(), recipient_id: other, kind: "cod_payment".into(), gold: m.cod, sent_at: now, deliver_at: now - 1, ..Default::default() });
            r.commit_mail(who.0, who.1, Some((&after, &audit)), &MailOp::Collect { id: m.id, recipient: who.1, reply }, now).unwrap();
        }
    }

    /// The child side of [`trade_crash_harness`]: trades and letters until it is killed.
    #[test]
    #[ignore = "run by trade_crash_harness in a child process"]
    fn crash_child() {
        let Ok(path) = std::env::var("OPENHL_STAGED_CRASH_DB") else { return };
        let mut r = SqliteRepo::open(std::path::Path::new(&path)).unwrap();
        let ids: Vec<(i64, i64)> = r.db.prepare("SELECT account_id, id FROM characters ORDER BY id").unwrap().query_map(params![], |x| Ok((x.get(0)?, x.get(1)?))).unwrap().flatten().collect();
        let chars = [ids[0], ids[1]];
        let max = |r: &SqliteRepo, t: &str| r.db.query_row(&format!("SELECT COALESCE(MAX(id), 0) FROM {t}"), params![], |x| x.get::<_, i64>(0)).unwrap();
        let mut next_trade = max(&r, "trades");
        let mut next_mail = max(&r, "mail");
        let mut rng = Rng((crate::store::now() as u64) ^ ((std::process::id() as u64) << 20) | 1);
        loop {
            next_trade += 1;
            one_trade(&mut r, &mut rng, chars, next_trade);
            if rng.below(3) == 0 {
                next_mail += 1;
                one_letter(&mut r, &mut rng, chars, next_mail);
                collect_all(&mut r, chars[1], chars[0].1, &mut next_mail);
                collect_all(&mut r, chars[0], chars[1].1, &mut next_mail);
            }
        }
    }

    /// Totals that never change: gold (characters + escrow + postage burnt) and items (characters
    /// + escrow); every trade's audit rows pair up. Returns (trades, letters) so far.
    fn check(r: &mut SqliteRepo, chars: [(i64, i64); 2]) -> (u32, u32) {
        let mut gold = 0i64;
        let mut items: BTreeMap<String, i64> = BTreeMap::new();
        for (_, c) in chars {
            let inv = r.load_character(c).unwrap().unwrap().inventory.unwrap();
            gold += inv.money as i64;
            for (id, q) in inv.totals() {
                *items.entry(id).or_default() += q;
            }
        }
        let esc = r.mail_escrow().unwrap();
        gold += esc.gold;
        for (id, q) in &esc.items {
            *items.entry(id.clone()).or_default() += q;
        }
        let postage: i64 = r.db.query_row("SELECT COALESCE(SUM(postage), 0) FROM mail", params![], |x| x.get(0)).unwrap();
        assert_eq!(gold + postage, 2 * START_GOLD as i64, "gold conserved (escrow {} g, postage {postage} g)", esc.gold);
        for it in ITEMS {
            assert_eq!(items.get(it).copied().unwrap_or(0), 2 * START_QTY as i64, "{it} conserved");
        }
        let trades: Vec<i64> = r.db.prepare("SELECT id FROM trades").unwrap().query_map(params![], |x| x.get(0)).unwrap().flatten().collect();
        for id in &trades {
            let rows: Vec<(i64, Option<String>, i64, i64)> = r
                .db
                .prepare("SELECT character_id, item_id, qty_delta, gold_delta FROM audit_log WHERE detail LIKE ?1")
                .unwrap()
                .query_map([format!("trade {id} with %")], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)))
                .unwrap()
                .flatten()
                .collect();
            assert_eq!(rows.iter().map(|x| x.3).sum::<i64>(), 0, "trade {id}: gold rows pair up");
            let mut per: BTreeMap<String, i64> = BTreeMap::new();
            for (_, it, q, _) in &rows {
                if let Some(it) = it {
                    *per.entry(it.clone()).or_default() += q;
                }
            }
            assert!(per.values().all(|v| *v == 0), "trade {id}: item rows pair up {per:?}");
            let sides: std::collections::BTreeSet<i64> = rows.iter().map(|x| x.0).collect();
            assert!(rows.is_empty() || sides.len() == 2, "trade {id}: rows on both characters");
        }
        let traded: Vec<String> = r.db.prepare("SELECT DISTINCT detail FROM audit_log WHERE detail LIKE 'trade % with %'").unwrap().query_map(params![], |x| x.get(0)).unwrap().flatten().collect();
        for d in traded {
            let id: i64 = d.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(-1);
            assert!(trades.contains(&id), "audit rows of trade {id} without its trades row");
        }
        let letters: i64 = r.db.query_row("SELECT COUNT(*) FROM mail", params![], |x| x.get(0)).unwrap();
        (trades.len() as u32, letters as u32)
    }

    /// Economy Stage D proof (§10): two characters trade (and post letters) over and over in a
    /// child process killed at random points (mid-transaction included); after every kill the store
    /// is reopened, as a restarted server would, and checked: gold and items across both
    /// characters plus the Owl Post escrow are constant, and every trade's audit rows pair up.
    #[test]
    fn trade_crash_harness() {
        let dir = crate::store::tests::scratch("trade-crash");
        let path = dir.join("store.db");
        let chars = {
            let mut r = SqliteRepo::open(&path).unwrap();
            two_characters(&mut r)
        };
        let exe = std::env::current_exe().unwrap();
        let mut rng = Rng(crate::store::now() as u64 | 1);
        let (mut kills, mut trades, mut letters, mut busy_kills) = (0, 0, 0, 0);
        let t0 = std::time::Instant::now();
        // At least 100 trades, and at least 25 kills that land while the child is committing.
        while (trades < 100 || busy_kills < 25) && kills < 600 && t0.elapsed().as_secs() < 600 {
            let mut child = std::process::Command::new(&exe)
                .args(["--exact", "store::trade::tests::crash_child", "--ignored", "--nocapture", "--test-threads", "1"])
                .env("OPENHL_STAGED_CRASH_DB", &path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15 + rng.below(70)));
            let _ = child.kill();
            let _ = child.wait();
            kills += 1;
            let mut r = SqliteRepo::open(&path).unwrap();
            let before = trades;
            (trades, letters) = check(&mut r, chars);
            if trades > before {
                busy_kills += 1;
            }
        }
        println!("trade crash harness: {kills} kills ({busy_kills} mid-run), {trades} trades and {letters} letters committed; totals constant, audit pairs match ({:.1} s)", t0.elapsed().as_secs_f32());
        assert!(trades >= 100 && busy_kills >= 25, "only {trades} trades / {busy_kills} mid-run kills in {kills} runs");
        // Passed: its own scratch store goes (a failure keeps it for forensics).
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trades_are_idempotent_and_mail_round_trips() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("trades_are_idempotent_and_mail_round_trips: {be}");
            trades_are_idempotent_and_mail_round_trips_on(r);
        }
    }

    fn trades_are_idempotent_and_mail_round_trips_on(mut r: crate::store::tests::TestRepo) {
        let chars = two_characters(&mut r);
        let mut rng = Rng(7);
        one_trade(&mut r, &mut rng, chars, 42);
        // The same id again: refused, nothing written.
        let snap = r.load_character(chars[0].1).unwrap().unwrap().inventory.unwrap();
        let blank = |c: (i64, i64)| TradeSide { account: c.0, character: c.1, inv: InvSnapshot::default(), audit: vec![], gave_gold: 0, gave_items: vec![] };
        assert!(r.commit_trade(&TradeCommit { id: 42, sides: [blank(chars[0]), blank(chars[1])] }, 5).is_err());
        assert_eq!(r.load_character(chars[0].1).unwrap().unwrap().inventory.unwrap(), snap, "a repeated trade id writes nothing");
        check(&mut r, chars);

        // Owl Post: delivery after the game hour, COD round trip, expiry back to the sender.
        let t = 1_000_000;
        let delay = crate::owlpost::delivery_s(60.0, 0.5);
        assert_eq!(delay, 120, "1 game hour = 2 real minutes at clock.scale 0.5");
        let mut a = inv_of(&mut r, chars[0].1);
        let before = crate::persist::inv_snapshot(&a);
        let send = shared::trade::MailSend { to: "bea".into(), text: "Fangs for your Maxima".into(), items: vec![stack("Spider_Fang", 3)], gold: 0, cod: 30 };
        assert_eq!(r.mail_recipient("BEA").unwrap().map(|x| (x.0, x.2, x.3)), Some((chars[1].1, "Bea".into(), 0)));
        assert_eq!(r.mail_recipient("Nobody").unwrap(), None);
        let items = crate::owlpost::take_parcel(&mut a, &send);
        let (_, post) = crate::owlpost::send_cost(&send);
        assert_eq!(post, 2 + 1 + 1, "2 g + 1 g a stack + 2 % of 30 rounded up");
        let after = crate::persist::inv_snapshot(&a);
        let row = MailRow { id: 9, sender_id: Some(chars[0].1), sender_name: "Ada".into(), recipient_id: chars[1].1, kind: "letter".into(), text: send.text.clone(), gold: 0, cod: 30, postage: post, items, sent_at: t, deliver_at: t + delay, expires_at: t + delay + 600 };
        let audit = crate::persist::audit_diff_ledger(&before, &after, Some("mail"), &a.ledger.take());
        assert!(audit.iter().any(|e| e.kind == "postage" && e.gold_delta == -4), "postage is its own sink row: {audit:?}");
        assert!(r.commit_mail(chars[0].0, chars[0].1, Some((&after, &audit)), &MailOp::Send(row), t).unwrap());
        assert!(r.load_inbox(chars[1].1, t + delay - 1).unwrap().is_empty(), "not before the game hour");
        assert!(r.mail_due(&[chars[1].1], t + delay - 1).unwrap().is_empty());
        let inbox = r.load_inbox(chars[1].1, t + delay).unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].items, vec![("Spider_Fang".to_owned(), 3)]);
        assert_eq!(r.mail_due(&[chars[1].1], t + delay).unwrap(), vec![(chars[1].1, "Ada".to_owned())], "announced once");
        assert!(r.mail_due(&[chars[1].1], t + delay).unwrap().is_empty());
        // Bea pays the COD and takes the fangs; the 30 g fly back to Ada.
        let mut b = inv_of(&mut r, chars[1].1);
        let (b_gold, b_fangs) = (b.money, b.qty("Spider_Fang"));
        let bb = crate::persist::inv_snapshot(&b);
        crate::owlpost::open_parcel(&mut b, &inbox[0]).unwrap();
        let ba = crate::persist::inv_snapshot(&b);
        let baudit = crate::persist::audit_diff_ledger(&bb, &ba, Some("mail"), &b.ledger.take());
        assert!(baudit.iter().any(|e| e.kind == "cod" && e.gold_delta == -30), "{baudit:?}");
        let reply = MailRow { id: 10, sender_id: Some(chars[1].1), sender_name: "Bea".into(), recipient_id: chars[0].1, kind: "cod_payment".into(), gold: 30, sent_at: t + delay, deliver_at: t + 2 * delay, ..Default::default() };
        let op = MailOp::Collect { id: 9, recipient: chars[1].1, reply: Some(reply) };
        assert!(r.commit_mail(chars[1].0, chars[1].1, Some((&ba, &baudit)), &op, t + delay).unwrap());
        assert!(!r.commit_mail(chars[1].0, chars[1].1, Some((&ba, &baudit)), &op, t + delay).unwrap(), "collected once");
        let b2 = inv_of(&mut r, chars[1].1);
        assert_eq!((b2.money, b2.qty("Spider_Fang")), (b_gold - 30, b_fangs + 3));
        let pay = r.load_inbox(chars[0].1, t + 2 * delay).unwrap();
        assert_eq!((pay.len(), pay[0].gold, pay[0].kind.as_str(), pay[0].expires_at), (1, 30, "cod_payment", 0));
        check(&mut r, chars);
        // Ada collects the payment: the round trip is closed.
        let mut a = inv_of(&mut r, chars[0].1);
        let a_gold = a.money;
        crate::owlpost::open_parcel(&mut a, &pay[0]).unwrap();
        let snap = crate::persist::inv_snapshot(&a);
        assert!(r.commit_mail(chars[0].0, chars[0].1, Some((&snap, &[])), &MailOp::Collect { id: 10, recipient: chars[0].1, reply: None }, t + 2 * delay).unwrap());
        assert_eq!(inv_of(&mut r, chars[0].1).money, a_gold + 30);
        check(&mut r, chars);
        // An unanswered letter goes back to its sender after expiry, and only then.
        let mut a = inv_of(&mut r, chars[0].1);
        let send = shared::trade::MailSend { to: "Bea".into(), text: String::new(), items: vec![stack("Wiggenweld", 2)], gold: 5, cod: 0 };
        let items = crate::owlpost::take_parcel(&mut a, &send);
        let (_, post) = crate::owlpost::send_cost(&send);
        let after = crate::persist::inv_snapshot(&a);
        let row = MailRow { id: 11, sender_id: Some(chars[0].1), sender_name: "Ada".into(), recipient_id: chars[1].1, kind: "letter".into(), gold: 5, postage: post, items, sent_at: t, deliver_at: t, expires_at: t + 1000, ..Default::default() };
        r.commit_mail(chars[0].0, chars[0].1, Some((&after, &[])), &MailOp::Send(row), t).unwrap();
        assert_eq!(r.expire_mail(t + 999 + delay, t + 999, 0).unwrap(), 0);
        assert_eq!(r.expire_mail(t + 1000 + delay, t + 1000, 0).unwrap(), 1);
        let back = r.load_inbox(chars[0].1, t + 1000 + delay).unwrap();
        let ret = back.iter().find(|m| m.id == 11).unwrap();
        assert_eq!((ret.kind.as_str(), ret.sender_name.as_str(), ret.gold, ret.expires_at), ("returned", "Bea", 5, 0));
        assert!(r.load_inbox(chars[1].1, t + 2000).unwrap().is_empty());
        check(&mut r, chars);
    }
}
