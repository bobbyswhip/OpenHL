//! HL's scheduled food (docs/design/ambient-life.md "Meals"): which `SUB_Meal_<meal>_<place>`
//! levels should be streamed now — the Great Hall's breakfast / lunch / dinner / dessert tables
//! and the kitchens' preparation and meals — from HL's own slot tables and the game clock (the
//! server's, online), so every client shows the same food at the same moment.
//!
//! [`ActiveMealLevels`] is the contract with world streaming: a region keyed by a meal level's
//! name (lowercase, e.g. `sub_meal_breakfast_greathall`) streams only while it is listed here.

use bevy::prelude::*;
use shared::ambient::meals;

/// The meal levels to show now (HL level names, e.g. `SUB_Meal_Dinner_GreatHall`).
#[derive(Resource, Default, Debug, Clone, PartialEq, Eq)]
pub struct ActiveMealLevels(pub Vec<String>);

impl ActiveMealLevels {
    /// Whether a region / level key (any case) is a meal level, and if so whether it is active.
    /// `None`: not a meal level (stream it as usual).
    pub fn allows(&self, key: &str) -> Option<bool> {
        let k = key.to_ascii_lowercase();
        k.starts_with("sub_meal_").then(|| self.0.iter().any(|l| l.eq_ignore_ascii_case(&k)))
    }
}

/// HL's slot tables (read once from the install, else its build-20773316 values).
#[derive(Resource)]
struct MealTables {
    hall: Vec<(String, u32)>,
    kitchen: Vec<(String, u32)>,
}

pub struct MealsPlugin;

impl Plugin for MealsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ActiveMealLevels>().add_systems(Update, update_meals);
    }
}

fn load_tables() -> MealTables {
    let defaults = || MealTables {
        hall: meals::HALL_DEFAULT.iter().map(|(n, m)| ((*n).to_owned(), *m)).collect(),
        kitchen: meals::KITCHEN_DEFAULT.iter().map(|(n, m)| ((*n).to_owned(), *m)).collect(),
    };
    let Some(p) = crate::world::direct::provider().map_or_else(|| crate::world::direct::shared_provider().ok(), Some) else { return defaults() };
    let read = |path: &str| hlassets::export::meals::food_schedule(&p, path).map_err(|e| warn!("meals: {path}: {e:#}")).ok().filter(|v| !v.is_empty());
    let d = defaults();
    let t = MealTables { hall: read(hlassets::export::meals::HALL).unwrap_or(d.hall), kitchen: read(hlassets::export::meals::KITCHEN).unwrap_or(d.kitchen) };
    info!("meals: HL food schedules: hall {:?}, kitchens {:?}", t.hall, t.kitchen);
    t
}

fn update_meals(
    mut commands: Commands,
    real: Res<Time<Real>>,
    mut next: Local<f32>,
    tables: Option<Res<MealTables>>,
    clock: Option<Res<crate::daynight::GameTime>>,
    mut active: ResMut<ActiveMealLevels>,
) {
    let now = real.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(tables) = tables else {
        commands.insert_resource(load_tables());
        return;
    };
    let Some(clock) = clock else { return };
    let minute = clock.minutes().rem_euclid(1440.0) as u32;
    let want = ActiveMealLevels(meals::hall_level(&tables.hall, minute).into_iter().chain(meals::kitchen_level(&tables.kitchen, minute)).collect());
    if *active != want {
        info!("meals: {:02}:{:02} -> {:?}", minute / 60, minute % 60, want.0);
        *active = want;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_only_listed_meal_levels() {
        let a = ActiveMealLevels(vec!["SUB_Meal_Lunch_GreatHall".into()]);
        assert_eq!(a.allows("sub_meal_lunch_greathall"), Some(true));
        assert_eq!(a.allows("SUB_Meal_Dinner_GreatHall"), Some(false));
        assert_eq!(a.allows("hw_greathall"), None);
    }
}
