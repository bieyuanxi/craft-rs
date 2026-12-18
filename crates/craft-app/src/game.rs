//! 对局状态、场景初始化与模拟推进。

use std::collections::BTreeSet;
use std::time::Instant;

use bevy::prelude::*;

use craft_core::{TeamId, UnitId, Vec2};
use craft_nav::NavGrid;
use craft_sim::{
    Formation, Order, ProjectileSnapshot, SimConfig, SimEvent, SimWorld, Stance, UnitKind,
    UnitSnapshot,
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

/// 爆炸视觉特效实例（视觉层，不参与模拟确定性哈希）。
#[derive(Clone, Copy, Debug)]
pub struct ExplosionFx {
    pub pos: Vec3,
    pub radius: f32,
    pub age: f32,
    pub life: f32,
    pub seed: u32,
}

/// 同时活跃的爆炸特效上限：超限丢弃最旧效果，保证极端规模下开销有界。
pub const MAX_EXPLOSION_FX: usize = 256;

/// 爆炸特效持续时间（秒）。
pub const EXPLOSION_FX_LIFE: f32 = 0.8;

#[derive(Resource)]
pub struct GameState {
    pub world: VoxelWorld,
    pub sim: SimWorld,
    pub units: Vec<UnitSnapshot>,
    /// 上一模拟 tick 的单位快照，用于相邻 tick 间渲染插值（消除固定步进卡顿）。
    pub prev_units: Vec<UnitSnapshot>,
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
    /// 活跃爆炸特效（仅渲染使用，按真实时间衰减）。
    pub explosion_fx: Vec<ExplosionFx>,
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
        spawn_armies(&mut sim);
        let mut units = Vec::new();
        sim.units_snapshot(&mut units);
        let prev_units = units.clone();
        Self {
            world,
            sim,
            units,
            prev_units,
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
            explosion_fx: Vec::new(),
        }
    }

    /// 生成一次爆炸特效；超上限时丢弃最旧效果。
    fn spawn_explosion_fx(&mut self, pos: Vec3, radius: f32) {
        if self.explosion_fx.len() >= MAX_EXPLOSION_FX {
            self.explosion_fx.swap_remove(0);
        }
        let seed = self
            .explosion_count
            .wrapping_mul(0x9E37_79B9)
            ^ pos.x.to_bits().rotate_left(7)
            ^ pos.z.to_bits().rotate_left(13)
            ^ pos.y.to_bits().rotate_left(19);
        self.explosion_fx.push(ExplosionFx {
            pos,
            radius,
            age: 0.0,
            life: EXPLOSION_FX_LIFE,
            seed,
        });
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

    /// 推进一个固定模拟步，并处理爆炸对体素/导航的影响及胜负判定。
    pub fn step_tick(&mut self) {
        self.sim.tick(&self.world);
        self.tick_count += 1;
        let mut events = Vec::new();
        self.sim.drain_events(&mut events);
        let mut terrain_changed = false;
        for ev in &events {
            match ev {
                SimEvent::Explosion { pos, radius } => {
                    self.explosion_count += 1;
                    self.spawn_explosion_fx(*pos, *radius);
                    // 地形破坏半径小于战斗溅射半径，保证坑深可控、不破坏世界底板。
                    let carve_radius = (radius * 0.25).clamp(0.6, 1.2);
                    let removed = self.world.explode(*pos, carve_radius);
                    if !removed.is_empty() {
                        terrain_changed = true;
                    }
                }
                SimEvent::UnitDied { .. } => {
                    self.death_count += 1;
                }
                SimEvent::Impact { .. } => {}
            }
        }
        if terrain_changed {
            let nav = build_nav(&self.world);
            self.sim.set_nav_grid(nav);
        }
        if self.winner.is_none() {
            let blue_alive = self.sim.team_stats(PLAYER_TEAM).alive;
            let red_alive = self.sim.team_stats(ENEMY_TEAM).alive;
            if blue_alive == 0 && red_alive == 0 {
                self.winner = Some(PLAYER_TEAM);
            } else if red_alive == 0 {
                self.winner = Some(PLAYER_TEAM);
            } else if blue_alive == 0 {
                self.winner = Some(ENEMY_TEAM);
            }
        }
        // 交换缓冲复用内存：prev_units 保存上一 tick，units 写入当前 tick。
        std::mem::swap(&mut self.prev_units, &mut self.units);
        self.sim.units_snapshot(&mut self.units);
        self.sim.projectiles_snapshot(&mut self.projectiles);
        let sim = &self.sim;
        self.selection.retain(|id| sim.unit_position(*id).is_some());
    }
}

fn build_nav(world: &VoxelWorld) -> NavGrid {
    let heights = world.nav_heights(0, 0, MAP_SIZE, MAP_SIZE, 1, WORLD_HEIGHT as i32);
    // 与 craft-game 场景导航保持一致：允许跨越 ≤ 3 格高差，弹坑不割裂为孤立区域。
    NavGrid::from_surface_heights(
        MAP_SIZE,
        MAP_SIZE,
        1.0,
        Vec2::ZERO,
        3.0,
        heights,
    )
}

/// 在战场两侧生成蓝方（玩家）与红方（AI）军队，并下达分路进攻指令使演示对局自动进行。
fn spawn_armies(sim: &mut SimWorld) {
    struct SquadSpec {
        kind: UnitKind,
        team: TeamId,
        center: Vec2,
        count: usize,
        formation: Formation,
        goal: Vec2,
    }

    let mut specs = Vec::new();
    // 以战场中线 z=96 镜像布阵：每方约 2368 人（双方合计约 4700 单位），
    // 保留剑士主力方阵、弓手/抛射弓手散兵线、两翼骑兵与后方炮兵的标准会战结构。
    let mirror_z = |z: f32| MAP_SIZE as f32 - z;

    // 剑士：10 列 × 4 排近战方阵，每队 48 人（每方 1920）。
    for col in 0..10 {
        let x = 24.0 + col as f32 * 16.0;
        for row in 0..4 {
            let z = 58.0 + row as f32 * 8.0;
            specs.push(SquadSpec {
                kind: UnitKind::Swordsman,
                team: PLAYER_TEAM,
                center: Vec2::new(x, z),
                count: 48,
                formation: Formation::Square,
                goal: Vec2::new(x, mirror_z(z)),
            });
            specs.push(SquadSpec {
                kind: UnitKind::Swordsman,
                team: ENEMY_TEAM,
                center: Vec2::new(x, mirror_z(z)),
                count: 48,
                formation: Formation::Square,
                goal: Vec2::new(x, z),
            });
        }
    }

    // 弓手：5 个纵深散兵队，每队 48 人（每方 240），位于步兵线后方提供火力。
    for x in [32.0, 64.0, 96.0, 128.0, 160.0] {
        specs.push(SquadSpec {
            kind: UnitKind::Archer,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 47.0),
            count: 48,
            formation: Formation::Loose,
            goal: Vec2::new(x, 108.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Archer,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(47.0)),
            count: 48,
            formation: Formation::Loose,
            goal: Vec2::new(x, mirror_z(108.0)),
        });
    }

    // 抛射弓手：4 个高抛吊射队，每队 32 人（每方 128），部署在弓手后方越顶支援。
    for x in [44.0, 78.0, 114.0, 148.0] {
        specs.push(SquadSpec {
            kind: UnitKind::HighArcArcher,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 40.0),
            count: 32,
            formation: Formation::Loose,
            goal: Vec2::new(x, 104.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::HighArcArcher,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(40.0)),
            count: 32,
            formation: Formation::Loose,
            goal: Vec2::new(x, mirror_z(104.0)),
        });
    }

    // 骑兵：两翼各 32 骑（每方 64），负责侧翼包抄。
    for (x, gx) in [(18.0, 26.0), (174.0, 166.0)] {
        specs.push(SquadSpec {
            kind: UnitKind::Cavalry,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 84.0),
            count: 32,
            formation: Formation::Wedge,
            goal: Vec2::new(gx, 114.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Cavalry,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(84.0)),
            count: 32,
            formation: Formation::Wedge,
            goal: Vec2::new(gx, mirror_z(114.0)),
        });
    }

    // 炮兵：4 个炮兵队，每队 4 门（每方 16），布置在最后方。
    for x in [48.0, 80.0, 112.0, 144.0] {
        specs.push(SquadSpec {
            kind: UnitKind::Cannon,
            team: PLAYER_TEAM,
            center: Vec2::new(x, 32.0),
            count: 4,
            formation: Formation::Column,
            goal: Vec2::new(x, 94.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Cannon,
            team: ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(32.0)),
            count: 4,
            formation: Formation::Column,
            goal: Vec2::new(x, mirror_z(94.0)),
        });
    }

    for spec in specs {
        let squad = sim.spawn_squad(spec.kind, spec.team, spec.center, spec.count, spec.formation);
        sim.issue_squad_order(
            squad,
            Order::AttackMove {
                target: spec.goal,
            },
        );
    }
}

pub fn setup_battle(mut commands: Commands) {
    commands.insert_resource(GameState::build());
}

pub fn advance_simulation(time: Res<Time>, mut game: ResMut<GameState>) {
    let real_dt = time.delta_secs().min(0.1);
    // 爆炸特效按真实时间推进（不依赖固定模拟步），暂停/结束后仍自然消散。
    for fx in &mut game.explosion_fx {
        fx.age += real_dt;
    }
    game.explosion_fx
        .retain(|fx| fx.age < fx.life && fx.life > 0.0);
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
        while state.accumulator >= tick_dt && steps < max_steps && state.winner.is_none() {
            state.step_tick();
            state.accumulator -= tick_dt;
            steps += 1;
        }
        if state.accumulator > tick_dt * 4.0 {
            state.accumulator = tick_dt * 4.0;
        }
        if steps > 0 {
            state.last_sim_ms = start.elapsed().as_secs_f32() * 1000.0;
        }
    }
}

pub fn restart_battle(game: &mut GameState) {
    let generation = game.generation.wrapping_add(1);
    let mut fresh = GameState::build();
    fresh.generation = generation;
    *game = fresh;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 无头集成测试：真实体素 + 导航 + 模拟，验证演示对局能自行交战并分出胜负。
    #[test]
    fn headless_battle_engages_and_resolves() {
        let mut game = GameState::build();
        let mut max_projectiles = 0usize;
        let mut max_deaths = 0usize;
        let limit = 12_000u64;
        while game.tick_count < limit && game.winner.is_none() {
            game.step_tick();
            max_projectiles = max_projectiles.max(game.projectiles.len());
            max_deaths = max_deaths.max(game.death_count as usize);
        }
        let blue = game.sim.team_stats(PLAYER_TEAM);
        let red = game.sim.team_stats(ENEMY_TEAM);
        let tick_hz = game.sim.config().tick_hz.max(1) as u64;
        eprintln!(
            "battle resolved at tick {} ({}s): winner={:?}, blue={}/{} red={}/{}, deaths={}, max_projectiles={}, explosions={}",
            game.tick_count,
            game.tick_count / tick_hz,
            game.winner,
            blue.alive,
            blue.initial,
            red.alive,
            red.initial,
            game.death_count,
            max_projectiles,
            game.explosion_count
        );
        assert!(max_projectiles > 0, "no projectiles were ever fired");
        assert!(
            game.winner.is_some(),
            "battle did not resolve within {limit} ticks ({}s): blue={} red={}",
            limit / 20,
            blue.alive,
            red.alive
        );
        assert!(max_deaths > 50, "too few casualties: {max_deaths}");
    }
}
