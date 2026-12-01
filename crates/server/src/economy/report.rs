//! `/economy report [24h|7d]` and `/economy player <name>` (docs/design/economy.md §1.2: gold
//! created vs destroyed per active hour per Year, measured from `audit_log`).
//!
//! Created = positive gold rows, destroyed = negative ones, over every kind except transfers
//! (`pvp`, `bank*`: gold moving between holders). An **active hour** is a (character, clock hour)
//! with at least one audit row: a proxy for play time that needs no new table.

use crate::store::economy::{EconReport, KindRow, PlayerEcon};

/// `24h` / `7d` (also `<n>h`, `<n>d`) in seconds.
pub fn span_secs(s: &str) -> Option<i64> {
    let (n, unit) = s.split_at(s.len().checked_sub(1)?);
    let n: i64 = n.parse().ok().filter(|&n| n > 0)?;
    match unit {
        "h" => Some(n * 3600),
        "d" => Some(n * 86_400),
        _ => None,
    }
}

fn ratio(c: i64, d: i64) -> String {
    if d == 0 { "-".into() } else { format!("{:.2}", c as f64 / d as f64) }
}

fn per_h(g: i64, h: i64) -> String {
    if h == 0 { "-".into() } else { format!("{:.0}", g as f64 / h as f64) }
}

fn kinds_table(out: &mut String, kinds: &[KindRow]) {
    out.push_str(&format!("  {:<22} {:>9} {:>10} {:>6}\n", "reason", "created", "destroyed", "rows"));
    for k in kinds {
        let tag = if super::ledger::is_transfer(&k.kind) { " (transfer)" } else { "" };
        out.push_str(&format!("  {:<22} {:>9} {:>10} {:>6}{tag}\n", k.kind, k.created, k.destroyed, k.rows));
    }
}

/// rc155: the starting purses (`start` rows) are not income: they stay out of the created totals and rates and are shown
/// on their own line (`OPENHL_REPORT_START_APART=0`: rc154, a fresh Year 1's 150 g purse read as 150 g/h created).
pub fn start_apart() -> bool {
    shared::social::env_on("OPENHL_REPORT_START_APART")
}

/// The server report.
pub fn render(span: &str, r: &EconReport) -> String {
    render_with(span, r, start_apart())
}

fn render_with(span: &str, r: &EconReport, apart: bool) -> String {
    let mut out = format!("economy report, last {span}\n");
    kinds_table(&mut out, &r.kinds);
    let counts = |k: &KindRow| !super::ledger::is_transfer(&k.kind) && !(apart && k.kind == "start");
    let (c, d): (i64, i64) = r.kinds.iter().filter(|k| counts(k)).fold((0, 0), |a, k| (a.0 + k.created, a.1 + k.destroyed));
    let h: i64 = r.years.iter().map(|y| y.active_h).sum();
    out.push_str(&format!("  total created {c} g, destroyed {d} g, created/destroyed {} (target 1.00-1.15), {h} active hour(s)\n", ratio(c, d)));
    let start: i64 = r.years.iter().map(|y| y.start).sum();
    if apart && start > 0 {
        out.push_str(&format!("  starting purses {start} g (not counted as created)\n"));
    }
    out.push_str(&format!("  {:<6} {:>8} {:>10} {:>11} {:>13}\n", "Year", "active h", "created/h", "destroyed/h", "target g/h"));
    for y in &r.years {
        let created = if apart { y.created } else { y.created + y.start };
        out.push_str(&format!("  {:<6} {:>8} {:>10} {:>11} {:>13}\n", y.year, y.active_h, per_h(created, y.active_h), per_h(y.destroyed, y.active_h), target_for_year(y.year)));
    }
    out
}

/// One character's (or same-named characters') last 7 days and today's book.
pub fn render_player(name: &str, p: &PlayerEcon) -> String {
    if p.characters.is_empty() {
        return format!("/economy player: no character \"{name}\"");
    }
    let mut out = String::new();
    for c in &p.characters {
        out.push_str(&format!("economy: {} (character {}, account {}, Year {}): purse {} g, {} active hour(s) in 7 days\n", c.name, c.id, c.account, c.year, c.gold, c.active_h));
        kinds_table(&mut out, &c.kinds);
        match &c.today {
            Some(d) => out.push_str(&format!(
                "  today: buy-back paid {} g (full price to {} g, at most {} g); dungeon purses: {}; dungeon gold {} g, rare finds {}\n",
                d.buyback_g,
                super::BUYBACK_DAILY.get(),
                super::BUYBACK_DAILY_MAX.get(),
                if d.purses().next().is_none() { "none".into() } else { d.purses().cloned().collect::<Vec<_>>().join(", ") },
                d.tally(crate::dungeon_loot::GOLD_TALLY),
                d.tally(crate::dungeon_loot::RARE_TALLY)
            )),
            None => out.push_str("  today: nothing sold, no dungeon purse\n"),
        }
    }
    out
}

/// docs/design/economy.md §1.2's created g/h per Year.
pub fn target_for_year(year: i64) -> i64 {
    match year {
        ..=1 => 60,
        2 => 80,
        3 => 100,
        4 => 130,
        5 => 160,
        6 => 200,
        _ => 240,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::economy::{CharEcon, YearRow};

    #[test]
    fn spans() {
        assert_eq!(span_secs("24h"), Some(86_400));
        assert_eq!(span_secs("7d"), Some(7 * 86_400));
        assert_eq!(span_secs("x"), None);
        assert_eq!(span_secs(""), None);
        assert_eq!(span_secs("0d"), None);
    }

    #[test]
    fn renders() {
        let r = EconReport {
            kinds: vec![KindRow { kind: "quest".into(), created: 120, destroyed: 0, rows: 4 }, KindRow { kind: "buy".into(), created: 0, destroyed: 100, rows: 2 }, KindRow { kind: "pvp".into(), created: 10, destroyed: 10, rows: 2 }],
            years: vec![YearRow { year: 1, created: 120, destroyed: 100, active_h: 2, start: 0 }],
        };
        let s = render("24h", &r);
        assert!(s.contains("created/destroyed 1.20"), "{s}");
        assert!(s.contains("(transfer)"));
        let p = PlayerEcon { characters: vec![CharEcon { name: "Ada".into(), id: 3, account: 1, year: 1, gold: 70, active_h: 2, kinds: r.kinds.clone(), today: None }] };
        assert!(render_player("Ada", &p).contains("purse 70 g"));
        assert!(render_player("Bob", &PlayerEcon::default()).contains("no character"));
    }

    /// rc155: a fresh Year 1's starting purse is not income (rc154: "Year 1 created/h 150").
    #[test]
    fn the_starting_purse_is_not_income() {
        let r = EconReport {
            kinds: vec![KindRow { kind: "start".into(), created: 150, destroyed: 0, rows: 1 }, KindRow { kind: "quest".into(), created: 15, destroyed: 0, rows: 1 }, KindRow { kind: "exchange_fee".into(), created: 0, destroyed: 3, rows: 2 }],
            years: vec![YearRow { year: 1, created: 15, destroyed: 3, active_h: 1, start: 150 }],
        };
        let created_h = |s: &str| s.lines().find(|l| l.trim_start().starts_with("1 ")).and_then(|l| l.split_whitespace().nth(2)).unwrap_or_default().to_owned();
        let s = render_with("24h", &r, true);
        assert_eq!(created_h(&s), "15", "{s}");
        assert!(s.contains("total created 15 g") && s.contains("created/destroyed 5.00") && s.contains("starting purses 150 g"), "{s}");
        // The escape: rc154's numbers.
        let old = render_with("24h", &r, false);
        assert_eq!(created_h(&old), "165", "{old}");
        assert!(old.contains("total created 165 g") && !old.contains("starting purses"), "{old}");
    }
}
