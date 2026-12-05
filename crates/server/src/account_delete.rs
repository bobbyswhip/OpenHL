//! Account deletion: console `/account delete <username>` (what goes, and how to confirm), then
//! `/account delete <username> confirm`.
//!
//! - An account online here is kicked first (the moderation kick); the deletion runs once its body has
//!   gone and its last save is queued ahead of it. One online on another realm of a shared store is refused.
//! - The store deletes the account, its sessions and characters and every row keyed by them
//!   (`store::erase`). This module then takes the account out of the shared `world_state` JSON rows its
//!   modules keep: mutes (`moderation`), bios, ignores and reports (`rp`), prefect rosters
//!   (`school::prefects`) and Relief Fund givers (`economy::fund`).
//! - A **banned** account keeps the minimum for the ban to hold: its ban entry, the reports about it, and
//!   its account row, locked, with only the username and creation time (the name can't be registered again).
//! - Kept, not about the account: the Daily Prophet's current issue and week's notes (names in the in-game
//!   news, replaced by the next weekly issue) and letters already delivered to other players.

use std::collections::HashSet;
use std::sync::{Mutex, mpsc};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::net::{ReliableChannel, ServerNotice};

use crate::persist::Persisted;
use crate::store::{Repo, Store, erase::Erased};
use shared::net::PlayerName;

/// Seconds to wait for a kicked account's bodies to leave before giving up.
const KICK_WAIT_S: f32 = 30.0;

/// Console lines to run.
static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A console `/account ...` line.
pub fn push_console(line: String) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

const USAGE: &str = "usage: /account delete <username> [confirm]";

/// `/account delete <username> [confirm]` → (username, confirmed).
pub fn parse(line: &str) -> Result<(String, bool), String> {
    let w: Vec<&str> = line.split_whitespace().collect();
    match w.as_slice() {
        [_, sub, user] if sub.eq_ignore_ascii_case("delete") => Ok(((*user).to_owned(), false)),
        [_, sub, user, c] if sub.eq_ignore_ascii_case("delete") && c.eq_ignore_ascii_case("confirm") => Ok(((*user).to_owned(), true)),
        _ => Err(USAGE.into()),
    }
}

/// Deletes `account` (module doc): the store's rows, then the shared JSON rows. `None`: no such account.
pub fn erase(r: &mut dyn Repo, account: i64, now: i64) -> anyhow::Result<Option<Erased>> {
    let banned = crate::moderation::List::parse(r.update_world_state(crate::moderation::KEY, &mut |_| None, now)?.as_deref()).bans.contains_key(&account);
    let Some(e) = r.delete_account(account, banned)? else { return Ok(None) };
    let ids: HashSet<i64> = e.characters.iter().map(|c| c.0).collect();
    let names: HashSet<String> = e.characters.iter().map(|c| c.1.to_lowercase()).collect();
    // Writes `f`'s value only when it changed something.
    let mut edit = |key: &str, f: &mut dyn FnMut(&str) -> Option<String>| r.update_world_state(key, &mut |v| v.and_then(&mut *f), now).map(|_| ());
    edit(crate::moderation::KEY, &mut |v| {
        let mut l = crate::moderation::List::parse(Some(v));
        l.mutes.remove(&account)?;
        serde_json::to_string(&l).ok()
    })?;
    edit(crate::rp::WS_BIOS, &mut |v| {
        let mut b: crate::rp::Bios = serde_json::from_str(v).ok()?;
        let n = b.len();
        b.retain(|c, _| !ids.contains(c));
        (b.len() != n).then(|| serde_json::to_string(&b).ok()).flatten()
    })?;
    edit(crate::rp::WS_IGNORES, &mut |v| {
        let mut m: crate::rp::Ignores = serde_json::from_str(v).ok()?;
        let mut changed = m.remove(&account).is_some();
        for list in m.values_mut() {
            changed |= list.remove(&account).is_some();
        }
        changed.then(|| serde_json::to_string(&m).ok()).flatten()
    })?;
    edit(crate::rp::WS_REPORTS, &mut |v| {
        let mut l: Vec<crate::rp::Report> = serde_json::from_str(v).ok()?;
        let n = l.len();
        l.retain(|x| x.by_account != account && (banned || x.who_account != account));
        (l.len() != n).then(|| serde_json::to_string(&l).ok()).flatten()
    })?;
    let keys: Vec<String> = r.world_state()?.into_iter().map(|(k, _)| k).filter(|k| k.starts_with(crate::school::prefects::WS_PREFIX) || k.starts_with(crate::economy::fund::WS_PREFIX)).collect();
    let mut edit = |key: &str, f: &mut dyn FnMut(&str) -> Option<String>| r.update_world_state(key, &mut |v| v.and_then(&mut *f), now).map(|_| ());
    for k in keys {
        if k.starts_with(crate::school::prefects::WS_PREFIX) {
            edit(&k, &mut |v| {
                let mut ro: crate::school::prefects::Roster = serde_json::from_str(v).ok()?;
                let n = ro.stands.len() + ro.prefects.len() + ro.stripped.len();
                ro.stands.retain(|s| !ids.contains(&s.character));
                ro.prefects.retain(|b| !ids.contains(&b.character));
                ro.stripped.retain(|b| !ids.contains(&b.character));
                (ro.stands.len() + ro.prefects.len() + ro.stripped.len() != n).then(|| serde_json::to_string(&ro).ok()).flatten()
            })?;
        } else {
            edit(&k, &mut |v| {
                let mut p: crate::economy::fund::Pot = serde_json::from_str(v).ok()?;
                let n = p.givers.len();
                p.givers.retain(|g| !names.contains(&g.to_lowercase()));
                (p.givers.len() != n).then(|| serde_json::to_string(&p).ok()).flatten()
            })?;
        }
    }
    Ok(Some(e))
}

/// A confirmed deletion waiting for the account's bodies to leave.
struct Pending {
    account: i64,
    username: String,
    until: f32,
    /// Frames since none of its bodies remain (one more frame lets their last save be queued first).
    clear: u8,
}

#[derive(Resource, Default)]
pub struct AccountDeletes {
    pending: Vec<Pending>,
    running: Vec<(String, Mutex<mpsc::Receiver<anyhow::Result<Option<Erased>>>>)>,
}

/// What a deletion would remove, for the unconfirmed line.
fn preview(store: &Store, username: &str) -> Result<(i64, String), String> {
    let user = username.to_owned();
    let got = store
        .auth_blocking(move |r| -> anyhow::Result<Option<(i64, String, Vec<String>, bool, Option<String>)>> {
            let Some(a) = r.account_by_name(&user)? else { return Ok(None) };
            let chars = r.list_characters(a.id)?.into_iter().map(|c| c.name).collect();
            let banned = crate::moderation::List::parse(r.update_world_state(crate::moderation::KEY, &mut |_| None, crate::store::now())?.as_deref()).bans.contains_key(&a.id);
            let elsewhere = r.lease_holder(a.id, crate::store::now())?;
            Ok(Some((a.id, a.username, chars, banned, elsewhere)))
        })
        .map_err(|e| format!("/account: the store didn't answer: {e:#}"))?
        .map_err(|e| format!("/account: {e:#}"))?;
    let Some((id, name, chars, banned, elsewhere)) = got else { return Err(format!("/account: no account {username}")) };
    if let Some(w) = elsewhere {
        return Err(format!("/account: {w}; delete it there"));
    }
    let list = if chars.is_empty() { "no characters".to_owned() } else { format!("{} character(s): {}", chars.len(), chars.join(", ")) };
    let ban = if banned { "; it is banned, so its name and ban stay" } else { "" };
    Ok((id, format!("account {name} ({list}{ban})")))
}

#[allow(clippy::type_complexity)]
fn run(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    mut d: ResMut<AccountDeletes>,
    players: Query<(&PlayerName, &Persisted, &crate::ServerPlayer)>,
    mut links: Query<(&mut crate::ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
) {
    let now_s = time.elapsed_secs();
    for line in QUEUE.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default() {
        let (user, confirmed) = match parse(&line) {
            Ok(p) => p,
            Err(e) => {
                println!("{e}");
                continue;
            }
        };
        let Some(s) = store.as_deref() else {
            println!("/account: this server has no account store");
            continue;
        };
        let (account, what) = match preview(s, &user) {
            Ok(p) => p,
            Err(e) => {
                println!("{e}");
                continue;
            }
        };
        if !confirmed {
            println!("/account: deletes {what} for good. To go ahead: /account delete {user} confirm");
            continue;
        }
        for (n, p, sp) in &players {
            if p.account_id == account
                && let Ok((mut info, mut tx)) = links.get_mut(sp.link)
                && info.kick_at.is_none()
            {
                tx.send::<ReliableChannel>(ServerNotice { text: "This account is being deleted.".into(), kicked: true });
                info.kick_at = Some(time.elapsed_secs() + 0.5);
                println!("/account: kicking {}", n.0);
            }
        }
        if !d.pending.iter().any(|p| p.account == account) {
            d.pending.push(Pending { account, username: user, until: now_s + KICK_WAIT_S, clear: 0 });
        }
    }
    // Run each pending deletion once its account has no body here.
    let online: HashSet<i64> = players.iter().map(|(_, p, _)| p.account_id).collect();
    let mut start = vec![];
    d.pending.retain_mut(|p| {
        if online.contains(&p.account) {
            p.clear = 0;
            if now_s > p.until {
                println!("/account: {} is still in the game after {KICK_WAIT_S:.0} s; nothing deleted", p.username);
                return false;
            }
            return true;
        }
        p.clear += 1;
        if p.clear < 2 {
            return true;
        }
        start.push((p.account, p.username.clone()));
        false
    });
    if let Some(s) = store.as_deref() {
        for (account, username) in start {
            let rx = s.call(move |r| erase(r, account, crate::store::now()));
            d.running.push((username, Mutex::new(rx)));
        }
    }
    d.running.retain(|(username, rx)| {
        let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
        match got {
            Err(mpsc::TryRecvError::Empty) => return true,
            Ok(Ok(Some(e))) => {
                println!("/account: deleted account {} and {} character(s){}", e.username, e.characters.len(), if e.kept_name { " (banned: its name and ban stay)" } else { "" });
                info!("account deleted: {} ({} character(s))", e.username, e.characters.len());
            }
            Ok(Ok(None)) => println!("/account: no account {username} (already deleted?)"),
            Ok(Err(e)) => println!("/account: deleting {username} failed, nothing changed: {e:#}"),
            Err(mpsc::TryRecvError::Disconnected) => println!("/account: deleting {username}: the store went away"),
        }
        false
    });
}

pub struct AccountDeletePlugin;

impl Plugin for AccountDeletePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<AccountDeletes>().add_systems(Update, run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{
        InvSnapshot,
        sqlite::SqliteRepo,
        trade::{MailOp, MailRow},
    };
    use shared::appearance::Appearance;

    #[test]
    fn the_command_parses() {
        assert_eq!(parse("/account delete ada"), Ok(("ada".into(), false)));
        assert_eq!(parse("/account DELETE ada CONFIRM"), Ok(("ada".into(), true)));
        assert!(parse("/account").is_err() && parse("/account delete").is_err() && parse("/account delete ada now").is_err() && parse("/account remove ada").is_err());
    }

    fn count(r: &mut SqliteRepo, sql: &str, p: i64) -> i64 {
        use crate::store::db::DbExt;
        r.db.query_row(sql, [p], |x| x.get(0)).unwrap()
    }

    /// Every table keyed by the account or its characters, and the shared JSON rows: nothing about the
    /// deleted account survives; the other player keeps their letters and records.
    #[test]
    fn an_account_and_everything_about_it_goes() {
        let mut r = SqliteRepo::memory().unwrap();
        let a = r.create_account("ada_acct", "h", 1).unwrap().unwrap();
        let b = r.create_account("bea_acct", "h", 1).unwrap().unwrap();
        let ada = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
        let ada2 = r.save_character(a.id, "Adalind", &Appearance::default(), 1).unwrap().unwrap();
        let bea = r.save_character(b.id, "Bea", &Appearance::default(), 1).unwrap().unwrap();
        r.create_session(a.id, &[7; 32], 1, 99).unwrap();
        let inv = InvSnapshot { money: 50, items: vec![("Wiggenweld".into(), 2)], ..Default::default() };
        let audit = [crate::store::AuditEntry { kind: "trade".into(), item_id: None, qty_delta: 0, gold_delta: 5, detail: "trade 1 with Bea".into() }];
        r.save_inventory(a.id, ada, &inv, &audit, 2).unwrap();
        let baudit = [crate::store::AuditEntry { kind: "trade".into(), item_id: None, qty_delta: 0, gold_delta: -5, detail: "trade 1 with Ada".into() }];
        r.save_inventory(b.id, bea, &inv, &baudit, 2).unwrap();
        {
            use crate::store::db::DbExt;
            let db = &r.db;
            db.execute("INSERT INTO trades (at, a_character, b_character) VALUES (2, ?1, ?2)", crate::params![ada, bea]).unwrap();
            db.execute("INSERT INTO pvp_results (kind, winner_acct, loser_acct, winner_char, loser_char, duration_ms, loser_damage, loser_casts, xp_awarded, at) VALUES ('duel', ?1, ?2, ?3, ?4, 1, 1.0, 1, 1, 2)", crate::params![b.id, a.id, bea, ada]).unwrap();
            db.execute("INSERT INTO bank_vaults (account_id, gold, updated) VALUES (?1, 9, 2)", [a.id]).unwrap();
            db.execute("INSERT INTO bank_items (account_id, item_id, qty) VALUES (?1, 'Wiggenweld', 1)", [a.id]).unwrap();
            db.execute("INSERT INTO account_claims (account_id, claim_id, at) VALUES (?1, 'start', 2)", [a.id]).unwrap();
            db.execute("INSERT INTO pots (key, account_id, paid) VALUES ('smuggler:1', ?1, 3)", [a.id]).unwrap();
            db.execute("INSERT INTO orders (account_id, character_id, name, side, item_id, price, qty, open_qty, placed_at, expires_at) VALUES (?1, ?2, 'Ada', 'sell', 'Wiggenweld', 5, 1, 1, 2, 99)", crate::params![a.id, ada]).unwrap();
            db.execute("INSERT INTO house_points (house, character_id, term, week, delta, counted, reason, ref, idem_key, at) VALUES ('Ravenclaw', ?1, 1, 1, 5, 5, 'x', 'Ada', 'k1', 2)", [bea]).unwrap();
        }
        // Letters: Ada -> Bea collected, Ada -> Bea on its way (a parcel with COD), Bea -> Ada.
        let letter = |id: i64, from: i64, from_name: &str, to: i64, text: &str, cod: u32| MailRow { id, sender_id: Some(from), sender_name: from_name.into(), recipient_id: to, kind: "letter".into(), text: text.into(), gold: 3, cod, sent_at: 2, deliver_at: 2, expires_at: 999, ..Default::default() };
        for m in [letter(1, ada, "Ada", bea, "read me", 0), letter(2, ada2, "Adalind", bea, "secret words", 4), letter(3, bea, "Bea", ada, "hello Ada", 0)] {
            r.commit_mail(a.id, m.sender_id.unwrap(), None, &MailOp::Send(m.clone()), 2).unwrap();
        }
        r.commit_mail(b.id, bea, None, &MailOp::Collect { id: 1, recipient: bea, reply: None }, 3).unwrap();
        // Shared rows: a mute, a bio, ignores both ways, reports both ways, a prefect, a fund giver, plugin data.
        let ws = |r: &mut SqliteRepo, k: &str, v: String| r.set_world_state(k, Some(&v), 2).unwrap();
        ws(&mut r, crate::moderation::KEY, serde_json::to_string(&crate::moderation::List { mutes: [(a.id, 0), (b.id, 0)].into(), ..Default::default() }).unwrap());
        ws(&mut r, crate::rp::WS_BIOS, serde_json::json!({ ada.to_string(): {"name": "Ada", "text": "bio", "at": 1}, bea.to_string(): {"name": "Bea", "text": "b", "at": 1} }).to_string());
        ws(&mut r, crate::rp::WS_IGNORES, serde_json::json!({ a.id.to_string(): { b.id.to_string(): "Bea" }, b.id.to_string(): { a.id.to_string(): "Ada" } }).to_string());
        let report = |by: i64, who: i64| serde_json::json!({"at": 1, "by": "x", "by_account": by, "who": "y", "who_account": who, "why": "z"});
        ws(&mut r, crate::rp::WS_REPORTS, serde_json::json!([report(a.id, b.id), report(b.id, a.id), report(b.id, 99)]).to_string());
        ws(&mut r, &format!("{}3", crate::school::prefects::WS_PREFIX), serde_json::json!({"stands": [{"character": ada, "name": "Ada", "house": "Ravenclaw", "year": 2}], "prefects": [], "stripped": []}).to_string());
        ws(&mut r, &format!("{}pox:9", crate::economy::fund::WS_PREFIX), serde_json::json!({"pot": 5, "goal": 10, "givers": ["Ada", "Bea"], "ended": false}).to_string());
        ws(&mut r, &format!("plugin:notes:data:{ada}:mood"), "1".into());
        ws(&mut r, &format!("conduct:dark:{ada}"), "1".into());

        let e = erase(&mut r, a.id, 5).unwrap().unwrap();
        assert_eq!((e.username.as_str(), e.characters.len(), e.kept_name), ("ada_acct", 2, false));
        assert!(r.account_by_id(a.id).unwrap().is_none() && r.account_by_name("ada_acct").unwrap().is_none());
        for (sql, p) in [
            ("SELECT COUNT(*) FROM characters WHERE account_id = ?1", a.id),
            ("SELECT COUNT(*) FROM sessions WHERE account_id = ?1", a.id),
            ("SELECT COUNT(*) FROM bank_vaults WHERE account_id = ?1", a.id),
            ("SELECT COUNT(*) FROM bank_items WHERE account_id = ?1", a.id),
            ("SELECT COUNT(*) FROM account_claims WHERE account_id = ?1", a.id),
            ("SELECT COUNT(*) FROM pots WHERE account_id = ?1", a.id),
            ("SELECT COUNT(*) FROM orders WHERE account_id = ?1", a.id),
            ("SELECT COUNT(*) FROM audit_log WHERE account_id = ?1", a.id),
            ("SELECT COUNT(*) FROM audit_log WHERE character_id = ?1 OR detail LIKE '%Ada%'", ada),
            ("SELECT COUNT(*) FROM trades WHERE a_character = ?1 OR b_character = ?1", ada),
            ("SELECT COUNT(*) FROM pvp_results WHERE loser_acct = ?1 OR loser_char = ?1", a.id),
            ("SELECT COUNT(*) FROM mail WHERE sender_id IN (?1, ?1 + 1) OR recipient_id = ?1 OR sender_name LIKE 'Ada%' OR text = 'secret words'", ada),
            ("SELECT COUNT(*) FROM house_points WHERE ref = 'Ada' AND character_id = ?1", bea),
            ("SELECT COUNT(*) FROM world_state WHERE key LIKE '%:' || ?1 || ':%' OR key LIKE '%:' || ?1", ada),
        ] {
            assert_eq!(count(&mut r, sql, p), 0, "{sql}");
        }
        // Bea keeps her account, her side of the records and the parcel on its way (now unsigned, no COD).
        assert_eq!(count(&mut r, "SELECT COUNT(*) FROM audit_log WHERE character_id = ?1", bea), 1);
        assert_eq!(count(&mut r, "SELECT COUNT(*) FROM trades WHERE b_character = ?1 AND a_character = 0", bea), 1);
        let inbox = r.load_inbox(bea, 10).unwrap();
        assert_eq!(inbox.iter().map(|m| (m.sender_id, m.sender_name.as_str(), m.text.as_str(), m.cod, m.gold)).collect::<Vec<_>>(), vec![(None, crate::store::erase::FORMER, "", 0, 3)]);
        let state: std::collections::HashMap<String, String> = r.world_state().unwrap().into_iter().collect();
        let all: String = state.values().cloned().collect();
        assert!(!all.contains("\"Ada\"") && !all.contains(&format!("\"{}\"", a.id)), "{state:?}");
        let l = crate::moderation::List::parse(state.get(crate::moderation::KEY).map(|s| s.as_str()));
        assert!(!l.mutes.contains_key(&a.id) && l.mutes.contains_key(&b.id));
        let reports: Vec<crate::rp::Report> = serde_json::from_str(&state[crate::rp::WS_REPORTS]).unwrap();
        assert_eq!(reports.iter().map(|x| (x.by_account, x.who_account)).collect::<Vec<_>>(), vec![(b.id, 99)]);
        assert!(state[&format!("{}pox:9", crate::economy::fund::WS_PREFIX)].contains("Bea"));
        // A second run finds nothing.
        assert!(erase(&mut r, a.id, 6).unwrap().is_none());
    }

    /// A banned account keeps only what the ban needs: the locked name, the ban and the reports about it.
    #[test]
    fn a_banned_account_keeps_only_its_name_and_ban() {
        let mut r = SqliteRepo::memory().unwrap();
        let a = r.create_account("rogue", "h", 1).unwrap().unwrap();
        let b = r.create_account("victim", "h", 1).unwrap().unwrap();
        r.save_character(a.id, "Rook", &Appearance::default(), 1).unwrap().unwrap();
        r.create_session(a.id, &[8; 32], 1, 99).unwrap();
        {
            use crate::store::db::DbExt;
            r.db.execute("UPDATE accounts SET recovery_hash = 'rh' WHERE id = ?1", [a.id]).unwrap();
        }
        let mut list = crate::moderation::List::default();
        list.apply(&crate::moderation::Op::Ban { account: a.id, ban: crate::moderation::Ban { who: "Rook".into(), why: "spam".into(), at: 1 } }, 1);
        list.apply(&crate::moderation::Op::Mute { account: a.id, until: 0 }, 1);
        r.set_world_state(crate::moderation::KEY, Some(&serde_json::to_string(&list).unwrap()), 1).unwrap();
        let rep = serde_json::json!([{"at": 1, "by": "v", "by_account": b.id, "who": "Rook", "who_account": a.id, "why": "spam"}]).to_string();
        r.set_world_state(crate::rp::WS_REPORTS, Some(&rep), 1).unwrap();
        let e = erase(&mut r, a.id, 5).unwrap().unwrap();
        assert!(e.kept_name);
        assert!(r.account_by_name("rogue").unwrap().is_some(), "the name stays");
        assert_eq!(count(&mut r, "SELECT COUNT(*) FROM accounts WHERE id = ?1 AND pass_hash = '!' AND recovery_hash IS NULL", a.id), 1);
        assert!(r.list_characters(a.id).unwrap().is_empty());
        assert!(r.create_account("rogue", "h2", 6).unwrap().is_err(), "the name can't be taken again");
        assert_eq!(count(&mut r, "SELECT COUNT(*) FROM sessions WHERE account_id = ?1", a.id), 0);
        let l = crate::moderation::List::parse(r.update_world_state(crate::moderation::KEY, &mut |_| None, 6).unwrap().as_deref());
        assert!(l.bans.contains_key(&a.id) && !l.mutes.contains_key(&a.id));
        assert!(r.update_world_state(crate::rp::WS_REPORTS, &mut |_| None, 6).unwrap().unwrap().contains("spam"));
    }

    /// Deleting one character clears its letters, item and gold record and trades too (account kept).
    #[test]
    fn a_deleted_character_leaves_no_record_behind() {
        let mut r = SqliteRepo::memory().unwrap();
        let a = r.create_account("ada_acct", "h", 1).unwrap().unwrap();
        let b = r.create_account("bea_acct", "h", 1).unwrap().unwrap();
        let ada = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
        let bea = r.save_character(b.id, "Bea", &Appearance::default(), 1).unwrap().unwrap();
        let audit = [crate::store::AuditEntry { kind: "trade".into(), item_id: None, qty_delta: 0, gold_delta: 5, detail: "trade 1 with Bea".into() }];
        r.save_inventory(a.id, ada, &InvSnapshot::default(), &audit, 2).unwrap();
        let baudit = [crate::store::AuditEntry { kind: "trade".into(), item_id: None, qty_delta: 0, gold_delta: -5, detail: "trade 1 with Ada".into() }];
        r.save_inventory(b.id, bea, &InvSnapshot::default(), &baudit, 2).unwrap();
        {
            use crate::store::db::DbExt;
            r.db.execute("INSERT INTO trades (at, a_character, b_character) VALUES (2, ?1, ?2)", crate::params![ada, bea]).unwrap();
        }
        let m = MailRow { id: 1, sender_id: Some(ada), sender_name: "Ada".into(), recipient_id: bea, kind: "letter".into(), text: "hi".into(), sent_at: 2, deliver_at: 2, expires_at: 999, ..Default::default() };
        r.commit_mail(a.id, ada, None, &MailOp::Send(m), 2).unwrap();
        r.commit_mail(b.id, bea, None, &MailOp::Collect { id: 1, recipient: bea, reply: None }, 3).unwrap();
        assert!(r.delete_character(a.id, "Ada").unwrap());
        assert_eq!(count(&mut r, "SELECT COUNT(*) FROM audit_log WHERE character_id = ?1 OR detail LIKE '%Ada%'", ada), 0);
        assert_eq!(count(&mut r, "SELECT COUNT(*) FROM audit_log WHERE account_id = ?1", a.id), 1, "the account keeps its own record");
        assert_eq!(count(&mut r, "SELECT COUNT(*) FROM trades WHERE a_character = ?1", ada), 0);
        assert_eq!(count(&mut r, "SELECT COUNT(*) FROM mail WHERE sender_id = ?1 OR sender_name = 'Ada'", ada), 0);
        assert!(r.account_by_id(a.id).unwrap().is_some());
    }
}
