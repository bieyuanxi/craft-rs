//! 对局状态、场景初始化与模拟推进。

use std::collections::BTreeSet;
use std::time::Instant;

use bevy::prelude::*;

use craft_core::{TeamId, UnitId, Vec2};
use craft_nav::NavGrid;
use craft_sim::{
    Formation, Order, ProjectileSnapshot, SimConfig, SimEvent, SimWorld, SquadId, Stance,
    UnitKind, UnitSnapshot,
};
use craft_voxel::{BlockRegistry, VoxelWorld, WorldGenConfig};

pub const MAP_SIZE: usize = 192;
pub const WORLD_HEIGHT: usize = 48;
pub const PLAYER_TEAM: TeamId = TeamId(0);
pub const ENEMY_TEAM: TeamId = TeamId(1);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MarkerKind {
    Move,
    Attack,
    Charge,
    Retreat,
}

#[derive(Clone, Copy, Debug)]
pub struct CommandMarker {
    pub pos: Vec2,
    pub kind: MarkerKind,
    pub ttl: f32,
}

#[derive(Resource)]
pub struct GameState {
    pub world: VoxelWorld,
    pub sim: SimWorld,
    pub units: Vec<UnitSnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub selection: BTreeSet<UnitId>,
    pub accumulator: f32,
    pub paused: bool,
    pub speed: f32,
    pub winner: Option<TeamId>,
    pub tick_count: u64,
    pub last_sim_ms: f32,
    pub current_formation: Formation,
    pub current_stance: Stance,
    pub marker: Option<CommandMarker>,
    pub explosion_count: u32,
    pub death_count: u32,
    pub generation: u32,
}

impl GameState {
    fn build() -> Self {
        let cfg = WorldGenConfig {
            seed: 0xC0FFEE,
            size_x: MAP_SIZE,
            size_z: MAP_SIZE,
            max_height: WORLD_HEIGHT,
            base_height: 10.0,
            hill_amplitude: 3.0,
        };
        let mut world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
        world.mark_all_dirty();
        let nav = build_nav(&world);
        let mut sim = SimWorld::new(nav, SimConfig::default());
        let red_squads = spawn_armies(&mut sim);
        let red_goal = Vec2::new(96.0, 84.0);
        for squad in red_squads {
            sim.issue_squad_order(squad, Order::AttackMove { target: red_goal });
        }
        let mut units = Vec::new();
        sim.units_snapshot(&mut units);
        Self {
            world,
            sim,
            units,
            projectiles: Vec::new(),
            selection: BTreeSet::new(),
            accumulator: 0.0,
            paused: false,
            speed: 1.0,
            winner: None,
            tick_count: 0,
            last_sim_ms: 0.0,
            current_formation: Formation::Line,
            current_stance: Stance::Aggressive,
            marker: None,
            explosion_count: 0,
            death_count: 0,
            generation: 0,
        }
    }

    pub fn issue_to_selected(&mut self, order: Order, marker_kind: Option<MarkerKind>, pos: Option<Vec2>) {
        if self.selection.is_empty() {
            return;
        }
        let ids: Vec<UnitId> = self.selection.iter().copied().collect();
        self.sim.issue_order(&ids, order);
        if let (Some(kind), Some(pos)) = (marker_kind, pos) {
            self.marker = Some(CommandMarker {
                pos,
                kind,
                ttl: 1.2,
            });
        }
    }
}

fn build_nav(world: &VoxelWorld) -> NavGrid {
    let heights = world.nav_heights(0, 0, MAP_SIZE, MAP_SIZE, 1, WORLD_HEIGHT as i32);
    NavGrid::from_surface_heights(
        MAP_SIZE,
        MAP_SIZE,
        1.0,
        Vec2::ZERO,
        1.0,
        heights,
    )
}

/// 在战场两侧生成蓝方（玩家）与红方（AI）军队，返回红方小队列表。
fn spawn_armies(sim: &mut SimWorld) -> Vec<SquadId> {
    let mut red = Vec::new();

    // 蓝方（南侧，z 较小），面向 +Z。
    let blue_swords: &[(f32, f32, usize, Formation)] = &[
        (40.0, 74.0, 32, Formation::Line),
        (96.0, 74.0, 32, Formation::Line),
        (152.0, 74.0, 32, Formation::Line),
        (62.0, 64.0, 32, Formation::Line),
        (130.0, 64.0, 32, Formation::Line),
    ];
    for &(x, z, n, f) in blue_swords {
        sim.spawn_squad(UnitKind::Swordsman, PLAYER_TEAM, Vec2::new(x, z), n, f);
    }
    for x in [40.0, 96.0, 152.0] {
        sim.spawn_squad(UnitKind::Archer, PLAYER_TEAM, Vec2::new(x, 52.0), 20, Formation::Loose);
    }
    for (x, z) in [(18.0, 84.0), (174.0, 84.0)] {
        sim.spawn_squad(UnitKind::Cavalry, PLAYER_TEAM, Vec2::new(x, z), 14, Formation::Wedge);
    }
    for x in [76.0, 116.0] {
        sim.spawn_squad(UnitKind::Cannon, PLAYER_TEAM, Vec2::new(x, 44.0), 2, Formation::Column);
    }

    // 红方（北侧，z 较大），面向 -Z。
    let red_swords: &[(f32, f32, usize, Formation)] = &[
        (40.0, 118.0, 32, Formation::Line),
        (96.0, 118.0, 32, Formation::Line),
        (152.0, 118.0, 32, Formation::Line),
        (62.0, 128.0, 32, Formation::Line),
        (130.0, 128.0, 32, Formation::Line),
    ];
    for &(x, z, n, f) in red_swords {
        red.push(sim.spawn_squad(UnitKind::Swordsman, ENEMY_TEAM, Vec2::new(x, z), n, f));
    }
    for x in [40.0, 96.0, 152.0] {
        red.push(sim.spawn_squad(
            UnitKind::Archer,
            ENEMY_TEAM,
            Vec2::new(x, 140.0),
            20,
            Formation::Loose,
        ));
    }
    for (x, z) in [(18.0, 108.0), (174.0, 108.0)] {
        red.push(sim.spawn_squad(
            UnitKind::Cavalry,
            ENEMY_TEAM,
            Vec2::new(x, z),
            14,
            Formation::Wedge,
        ));
    }
    for x in [76.0, 116.0] {
        red.push(sim.spawn_squad(
            UnitKind::Cannon,
            ENEMY_TEAM,
            Vec2::new(x, 148.0),
            2,
            Formation::Column,
        ));
    }

    red
}

pub fn setup_battle(mut commands: Commands) {
    commands.insert_resource(GameState::build());
}

pub fn advance_simulation(time: Res<Time>, mut game: ResMut<GameState>) {
    let real_dt = time.delta_secs().min(0.1);
    if let Some(marker) = &mut game.marker {
        marker.ttl -= real_dt;
        if marker.ttl <= 0.0 {
            game.marker = None;
        }
    }

    if !game.paused && game.winner.is_none() {
        let state = &mut *game;
        let tick_dt = 1.0 / state.sim.config().tick_hz.max(1) as f32;
        state.accumulator += real_dt * state.speed;
        let max_steps = 12;
        let start = Instant::now();
        let mut steps = 0u32;
        let mut events = Vec::new();
        while state.accumulator >= tick_dt && steps < max_steps {
            state.sim.tick(&state.world);
            state.accumulator -= tick_dt;
            state.tick_count += 1;
            steps += 1;
        }
        if state.accumulator > tick_dt * 4.0 {
            state.accumulator = tick_dt * 4.0;
        }
        if steps > 0 {
            state.last_sim_ms = start.elapsed().as_secs_f32() * 1000.0;
            state.sim.drain_events(&mut events);
            let mut terrain_changed = false;
            for ev in &events {
                match ev {
                    SimEvent::Explosion { pos, radius } => {
                        state.explosion_count += 1;
                        let removed = state.world.explode(*pos, *radius);
                        if !removed.is_empty() {
                            terrain_changed = true;
                        }
                    }
                    SimEvent::UnitDied { .. } => {
                        state.death_count += 1;
                    }
                    SimEvent::Impact { .. } => {}
                }
            }
            if terrain_changed {
                let nav = build_nav(&state.world);
                state.sim.set_nav_grid(nav);
            }
        }
    }

    {
        let state = &mut *game;
        state.sim.units_snapshot(&mut state.units);
        state.sim.projectiles_snapshot(&mut state.projectiles);
        let sim = &state.sim;
        state.selection.retain(|id| sim.unit_position(*id).is_some());
    }

    if game.winner.is_none() && game.tick_count > 0 {
        let blue_alive = game.sim.team_stats(PLAYER_TEAM).alive;
        let red_alive = game.sim.team_stats(ENEMY_TEAM).alive;
        if blue_alive == 0 && red_alive == 0 {
            game.winner = Some(PLAYER_TEAM);
        } else if red_alive == 0 {
            game.winner = Some(PLAYER_TEAM);
        } else if blue_alive == 0 {
            game.winner = Some(ENEMY_TEAM);
        }
    }
}

pub fn restart_battle(game: &mut GameState) {
    let generation = game.generation.wrapping_add(1);
    let mut fresh = GameState::build();
    fresh.generation = generation;
    *game = fresh;
}
