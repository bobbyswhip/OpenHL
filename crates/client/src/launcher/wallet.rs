//! The balance the launcher shows top-right and on Profile: one source for it
//! (docs/design/launcher.md "Balance").
//!
//! There is no real economy yet, so [`balance`] returns a clearly marked placeholder
//! ([`Balance::placeholder`] = true; the UI draws a "temp" tag next to it). The real economy plugs
//! in by implementing [`BalanceSource`] and returning it from [`source`]; nothing in the UI changes.

/// What the launcher shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Balance {
    /// Whole Galleons (HL's in-game currency name; amounts are ours).
    pub amount: u64,
    /// Not a real balance: shown with a "temp" tag.
    pub placeholder: bool,
}

impl Balance {
    /// `12,500`.
    pub fn amount_text(&self) -> String {
        let s = self.amount.to_string();
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        out
    }
}

/// A provider of the player's balance (the account on `server`, or offline when `None`).
pub trait BalanceSource {
    fn balance(&self, server: Option<&str>, account: Option<&str>) -> Balance;
}

/// Until the economy exists: a fixed, clearly marked value.
pub struct PlaceholderBalance;

/// The placeholder amount (one constant, so it is obvious and easy to remove).
pub const PLACEHOLDER_GALLEONS: u64 = 2_500;

impl BalanceSource for PlaceholderBalance {
    fn balance(&self, _server: Option<&str>, _account: Option<&str>) -> Balance {
        Balance { amount: PLACEHOLDER_GALLEONS, placeholder: true }
    }
}

/// The source in force.
pub fn source() -> &'static dyn BalanceSource {
    &PlaceholderBalance
}

/// The balance to show.
pub fn balance(server: Option<&str>, account: Option<&str>) -> Balance {
    source().balance(server, account)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_is_marked_and_formatted() {
        let b = balance(None, None);
        assert!(b.placeholder);
        assert_eq!(Balance { amount: 1234567, placeholder: false }.amount_text(), "1,234,567");
        assert_eq!(Balance { amount: 999, placeholder: false }.amount_text(), "999");
    }
}
