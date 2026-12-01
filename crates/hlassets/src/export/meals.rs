//! HL's food schedules (`TimeSourceSlotSetup` data assets,
//! `/Game/Environment/Hogwarts/Blueprints/ScheduledFood/DA_FoodSchedule_{NoPrep,Kitchen}`): slot
//! name → minute of the day, for `shared::ambient::meals` (docs/design/ambient-life.md "Meals").

use anyhow::{Context, Result};

use crate::{props::Value, provider::Provider, zen::Object};

pub const HALL: &str = "/Game/Environment/Hogwarts/Blueprints/ScheduledFood/DA_FoodSchedule_NoPrep";
pub const KITCHEN: &str = "/Game/Environment/Hogwarts/Blueprints/ScheduledFood/DA_FoodSchedule_Kitchen";

/// A 12-hour clock time (`Hour`, `Minute`, `EHourAmPm::AM|PM`) as minutes after midnight.
pub fn minutes_12h(hour: i64, minute: i64, pm: bool) -> u32 {
    let h = (hour.rem_euclid(12) + if pm { 12 } else { 0 }) as u32;
    h * 60 + minute.clamp(0, 59) as u32
}

/// The `SlotTimes` of a `TimeSourceSlotSetup` package: (slot name, minute of the day).
pub fn food_schedule(p: &Provider, path: &str) -> Result<Vec<(String, u32)>> {
    let h = p.header_by_path(path)?;
    let i = h.main_export().with_context(|| format!("{path}: no main export"))?;
    let o = Object::load(p, h, i)?;
    let slots = o.props.array("SlotTimes").with_context(|| format!("{path}: no SlotTimes"))?;
    let mut out = vec![];
    for s in slots {
        let Some(s) = s.as_struct() else { continue };
        let (Some(name), Some(t)) = (s.get("Name").and_then(Value::as_name), s.get("Time").and_then(Value::as_struct)) else { continue };
        let int = |k: &str| t.get(k).and_then(Value::as_i32).map(i64::from);
        let (Some(hour), Some(minute)) = (int("Hour"), int("Minute")) else { continue };
        let pm = t.get("AmPm").and_then(Value::as_name).is_some_and(|a| a.ends_with("PM"));
        out.push((name.to_owned(), minutes_12h(hour, minute, pm)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twelve_hour_clock() {
        assert_eq!(minutes_12h(5, 30, false), 330);
        assert_eq!(minutes_12h(11, 0, false), 660);
        assert_eq!(minutes_12h(12, 0, false), 0);
        assert_eq!(minutes_12h(12, 0, true), 720);
        assert_eq!(minutes_12h(3, 30, true), 930);
    }
}
