use bevy_app::prelude::*;
use bevy_ecs::prelude::*;

use crate::components::{Firearm, Flying};
use crate::resources::SimClock;
use crate::schedule::{SimSet, SimTick};

/// Extension point demo: flying-unit system only runs on entities with `Flying`.
pub struct FlightPlugin;

pub fn update_flight(mut query: Query<&mut Flying>, clock: Res<SimClock>) {
    let dt = 1.0 / 32.0f32;
    for mut flight in &mut query {
        // Deterministic placeholder flight dynamics; future FlightPlugin will own real rules.
        let _ = clock.tick;
        flight.altitude = (flight.altitude + dt).max(0.0);
    }
}

impl Plugin for FlightPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(SimTick, update_flight.in_set(SimSet::Movement));
    }
}

/// Extension point demo: firearm timers only update entities with `Firearm`.
pub struct FirearmPlugin;

pub fn update_firearm(mut query: Query<&mut Firearm>) {
    for mut gun in &mut query {
        if gun.reload_timer > 0.0 {
            gun.reload_timer = (gun.reload_timer - 1.0 / 32.0).max(0.0);
        }
    }
}

impl Plugin for FirearmPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(SimTick, update_firearm.in_set(SimSet::Combat));
    }
}
