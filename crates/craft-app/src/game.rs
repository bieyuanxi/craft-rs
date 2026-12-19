//! 对局状态、场景初始化与模拟推进。

use std::collections::BTreeSet;
use std::time::Instant;

use bevy::prelude::*;

use craft_core::{TeamId, UnitId, Vec2};
use craft_game::scene::MORALE_COLLAPSE_ALIVE_RATIO;
use craft_game::{
    FormationConfig, OrderConfig, ReplayLog, SceneConfig, StanceConfig, VictoryConfig,
    load_scene, validate_scene,
};
use craft_nav::NavGrid;
use craft_sim::{
    CampaignOrders, Formation, GroupRole, Order, ProjectileSnapshot, SimConfig, SimEvent, SimWorld,
    SquadId, Stance, UnitKind, UnitSnapshot, default_group_role,
};
use craft_voxel::{BlockRegistry, VoxelWorld, WorldGenConfig};

pub const MAP_SIZE: usize = 192;
pub const WORLD_HEIGHT: usize = 48;
pub const PLAYER_TEAM: TeamId = TeamId(0);
pub const ENEMY_TEAM: TeamId = TeamId(1);

/// 8 邻域偏移（与 craft-game 场景导航增量同步一致）。
const NAV_NEIGHBORS: [(i32, i32); 8] = [
    (-1, 0),
    (1, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (1, -1),
    (-1, 1),
    (1, 1),
];

/// 启动时加载的 RON 场景与回放选项（缺省使用内嵌演示会战）。
#[derive(Resource, Default)]
pub struct StartupScene {
    pub scene: Option<std::path::PathBuf>,
    /// 启动时加载的回放日志路径。
    pub replay: Option<std::path::PathBuf>,
    /// 选区指令录制输出路径。
    pub record_replay: Option<std::path::PathBuf>,
}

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
    /// 当前地图边长（格，支持不同尺寸场景）。
    pub map_size: usize,
    /// 当前地图最大高度（格）。
    pub world_height: usize,
    /// 场景显示名（HUD 展示）。
    pub scene_name: String,
    /// 当前对局阵营列表（胜负判定用）。
    teams: Vec<TeamId>,
    /// 胜负规则（歼灭或士气崩溃）。
    victory: VictoryConfig,
    /// 由 RON 场景构建时保留配置，用于按 R 重开同一场景。
    scene_cfg: Option<SceneConfig>,
    /// 回放源：按 tick 在模拟步开始前应用指令。
    replay_log: Option<ReplayLog>,
    /// 回放游标：已处理的日志条目下标。
    replay_cursor: usize,
    /// 录制中的回放日志与输出路径。
    record_log: Option<ReplayLog>,
    record_path: Option<std::path::PathBuf>,
    /// 事件缓冲复用，避免大规模伤亡每 tick 分配。
    events_buf: Vec<SimEvent>,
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
        let nav = build_nav_sized(&world, MAP_SIZE, MAP_SIZE, WORLD_HEIGHT);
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
            map_size: MAP_SIZE,
            world_height: WORLD_HEIGHT,
            scene_name: "Built-in Demo".into(),
            teams: vec![PLAYER_TEAM, ENEMY_TEAM],
            victory: VictoryConfig::Annihilation,
            scene_cfg: None,
            replay_log: None,
            replay_cursor: 0,
            record_log: None,
            record_path: None,
            events_buf: Vec::new(),
        }
    }

    /// 由 RON 场景配置构建窗口对局（与无头 GameSession 共用同一套场景初始化语义）。
    pub fn from_scene_path(path: &std::path::Path) -> Result<Self, String> {
        let scene = load_scene(path).map_err(|e| e.to_string())?;
        validate_scene(&scene).map_err(|e| e.to_string())?;
        Self::from_scene(&scene)
    }

    pub fn from_scene(scene: &SceneConfig) -> Result<Self, String> {
        validate_scene(scene).map_err(|e| e.to_string())?;
        let map = &scene.map;
        let cfg = WorldGenConfig {
            seed: map.seed,
            size_x: map.size_x,
            size_z: map.size_z,
            max_height: map.max_height,
            base_height: map.base_height,
            hill_amplitude: map.hill_amplitude,
        };
        let mut world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
        world.mark_all_dirty();
        let nav = build_nav_sized(&world, map.size_x, map.size_z, map.max_height);
        let sim_cfg = SimConfig {
            tick_hz: scene.tick_hz,
            l0_quota: scene.lod.l0_quota,
            l1_quota: scene.lod.l1_quota,
            ..SimConfig::default()
        };
        let mut sim = SimWorld::with_seed(nav, sim_cfg, scene.seed);
        let mut pending_groups: Vec<(TeamId, GroupRole, Vec<SquadId>)> = Vec::new();
        let mut order_weight: std::collections::BTreeMap<u8, (Vec2, f32)> =
            std::collections::BTreeMap::new();
        for dep in &scene.deployments {
            let team = TeamId(dep.team);
            let kind = dep.kind.to_sim();
            let formation = dep.formation.to_sim();
            let order = dep.order.to_sim();
            let mut squads = Vec::new();
            for iz in 0..dep.squads_z {
                for ix in 0..dep.squads_x {
                    let center = Vec2::new(
                        dep.origin.0 + ix as f32 * dep.stride.0,
                        dep.origin.1 + iz as f32 * dep.stride.1,
                    );
                    let squad =
                        sim.spawn_squad(kind, team, center, dep.count as usize, formation);
                    if dep.stance != craft_game::StanceConfig::default() {
                        sim.issue_squad_order(
                            squad,
                            Order::SetStance(dep.stance.to_sim()),
                        );
                    }
                    sim.issue_squad_order(squad, order.clone());
                    squads.push(squad);
                }
            }
            let ai_managed = matches!(
                dep.order,
                OrderConfig::AttackMove(..) | OrderConfig::Charge(..) | OrderConfig::Move(..)
            );
            if ai_managed {
                if let Some(target) = order_target(&dep.order) {
                    let weight = squads.len() as f32;
                    let entry = order_weight.entry(dep.team).or_insert((Vec2::ZERO, 0.0));
                    entry.0 += target * weight;
                    entry.1 += weight;
                }
                pending_groups.push((team, default_group_role(kind), squads));
            }
        }
        for team_cfg in &scene.teams {
            let team = TeamId(team_cfg.id);
            let advance = order_weight
                .get(&team_cfg.id)
                .filter(|(_, w)| *w > 0.0)
                .map(|(sum, w)| *sum / *w)
                .unwrap_or(Vec2::ZERO);
            sim.set_campaign_orders(team, CampaignOrders::advance(advance));
        }
        for (team, role, squads) in pending_groups {
            sim.create_battle_group(team, role, squads);
        }
        sim.assign_simulation_lod();
        // 预热共享流场，避免首帧出现计算尖峰。
        for dep in &scene.deployments {
            if let Some(target) = order_target(&dep.order) {
                sim.precompute_flow_at(target);
            }
        }
        let mut units = Vec::new();
        sim.units_snapshot(&mut units);
        let prev_units = units.clone();
        let teams: Vec<TeamId> = scene.teams.iter().map(|t| TeamId(t.id)).collect();
        Ok(Self {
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
            map_size: map.size_x.max(map.size_z),
            world_height: map.max_height,
            scene_name: hud_scene_label(&scene.name),
            teams,
            victory: scene.victory.clone(),
            scene_cfg: Some(scene.clone()),
            replay_log: None,
            replay_cursor: 0,
            record_log: None,
            record_path: None,
            events_buf: Vec::new(),
        })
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
        let order_cfg = self.record_log.is_some().then(|| order_to_config(&order));
        self.sim.issue_order(&ids, order);
        if let Some(cfg) = order_cfg {
            let tick = self.tick_count;
            if let Some(log) = &mut self.record_log {
                let unit_ids: Vec<u32> = ids.iter().map(|id| id.0).collect();
                log.record_units(tick, PLAYER_TEAM.0, cfg, unit_ids);
            }
            if let Err(e) = self.flush_recording() {
                eprintln!("错误: {e}");
            }
        }
        if let (Some(kind), Some(pos)) = (marker_kind, pos) {
            self.marker = Some(CommandMarker {
                pos,
                kind,
                ttl: 1.2,
            });
        }
    }

    /// 加载回放日志：绑定场景时校验场景名/种子/摘要与指令范围；演示模式仅校验步频。
    pub fn load_replay(&mut self, path: &std::path::Path) -> Result<(), String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("无法读取回放日志 `{}`: {e}", path.display()))?;
        let log = ReplayLog::from_ron(&text)
            .map_err(|e| format!("回放日志 `{}` 无效: {e}", path.display()))?;
        match &self.scene_cfg {
            Some(scene) => log
                .validate(scene)
                .map_err(|e| format!("回放日志 `{}` 与场景不匹配: {e}", path.display()))?,
            None => {
                let hz = self.sim.config().tick_hz;
                if log.tick_hz != hz {
                    return Err(format!(
                        "回放日志 `{}` 步频 {}Hz 与当前演示 {}Hz 不一致",
                        path.display(),
                        log.tick_hz,
                        hz
                    ));
                }
            }
        }
        self.replay_log = Some(log);
        self.replay_cursor = 0;
        Ok(())
    }

    /// 开始将选区指令录制为 RON 回放日志并写入指定路径。
    pub fn start_recording(&mut self, path: std::path::PathBuf) -> Result<(), String> {
        let log = match &self.scene_cfg {
            Some(scene) => ReplayLog::new(scene),
            None => ReplayLog::new_basic(self.scene_name.clone(), 0, self.sim.config().tick_hz),
        };
        self.record_log = Some(log);
        self.record_path = Some(path);
        self.flush_recording()
    }

    /// 将录制中的回放日志写入文件（未录制时为空操作）。
    fn flush_recording(&mut self) -> Result<(), String> {
        let (Some(log), Some(path)) = (&self.record_log, &self.record_path) else {
            return Ok(());
        };
        let text = log
            .to_ron()
            .map_err(|e| format!("回放日志序列化失败: {e}"))?;
        std::fs::write(path, text)
            .map_err(|e| format!("无法写入回放日志 `{}`: {e}", path.display()))
    }

    /// 应用落在当前 tick 的回放指令；返回本次是否应用了任意条目。
    fn apply_replay_for_tick(&mut self) -> bool {
        if self.replay_log.is_none() {
            return false;
        }
        let mut applied = false;
        loop {
            let entry = {
                let Some(log) = &self.replay_log else {
                    return applied;
                };
                match log.entries.get(self.replay_cursor) {
                    Some(e) if e.tick <= self.tick_count => e.clone(),
                    _ => return applied,
                }
            };
            self.replay_cursor += 1;
            if entry.tick != self.tick_count {
                continue;
            }
            let team = TeamId(entry.team);
            let ids: Vec<UnitId> = if entry.unit_ids.is_empty() {
                self.units
                    .iter()
                    .filter(|u| u.team == team)
                    .map(|u| u.id)
                    .collect()
            } else {
                entry
                    .unit_ids
                    .iter()
                    .filter_map(|raw| {
                        let id = UnitId(*raw);
                        self.units
                            .iter()
                            .find(|u| u.id == id && u.team == team)
                            .map(|u| u.id)
                    })
                    .collect()
            };
            if ids.is_empty() {
                continue;
            }
            self.sim.issue_order(&ids, entry.order.to_sim());
            if let Some(log) = &mut self.record_log {
                log.record_units(entry.tick, entry.team, entry.order.clone(), entry.unit_ids);
            }
            applied = true;
        }
    }

    /// 推进一个固定模拟步，并处理爆炸对体素/导航的影响及胜负判定。
    pub fn step_tick(&mut self) {
        let replayed = self.apply_replay_for_tick();
        if replayed
            && self.record_path.is_some()
            && let Err(e) = self.flush_recording()
        {
            eprintln!("错误: {e}");
        }
        self.sim.tick(&self.world);
        self.tick_count += 1;
        let mut events = std::mem::take(&mut self.events_buf);
        self.sim.drain_events(&mut events);
        let mut removed_columns: Vec<(i32, i32)> = Vec::new();
        for ev in &events {
            match ev {
                SimEvent::Explosion { pos, radius } => {
                    self.explosion_count += 1;
                    self.spawn_explosion_fx(*pos, *radius);
                    // 地形破坏半径小于战斗溅射半径，保证坑深可控、不破坏世界底板。
                    let carve_radius = (radius * 0.25).clamp(0.6, 1.2);
                    for p in self.world.explode(*pos, carve_radius) {
                        removed_columns.push((p.x, p.z));
                    }
                }
                SimEvent::UnitDied { .. } => {
                    self.death_count += 1;
                }
                SimEvent::Impact { .. } => {}
            }
        }
        self.events_buf = events;
        if !removed_columns.is_empty() {
            // 增量同步受影响列到导航，避免大场景每次爆炸重建整张 512² 导航网格。
            self.apply_terrain_nav_updates(&mut removed_columns);
        }
        if self.winner.is_none() {
            self.update_victory();
        }
        // 交换缓冲复用内存：prev_units 保存上一 tick，units 写入当前 tick。
        std::mem::swap(&mut self.prev_units, &mut self.units);
        self.sim.units_snapshot(&mut self.units);
        self.sim.projectiles_snapshot(&mut self.projectiles);
        let sim = &self.sim;
        self.selection.retain(|id| sim.unit_position(*id).is_some());
    }

    /// 将爆炸破坏的列增量同步到导航网格（与 GameSession 语义一致）。
    fn apply_terrain_nav_updates(&mut self, removed_columns: &mut Vec<(i32, i32)>) {
        removed_columns.sort_unstable();
        removed_columns.dedup();
        let mut updates: Vec<(i32, i32, Option<f32>)> =
            Vec::with_capacity(removed_columns.len());
        let mut topology_changed = false;
        {
            let old_nav = self.sim.nav_grid();
            let mut new_nav = old_nav.clone();
            let max_y = self.world_height as i32;
            for &(x, z) in removed_columns.iter() {
                let Some((cx, cz)) =
                    old_nav.world_to_cell(Vec2::new(x as f32 + 0.5, z as f32 + 0.5))
                else {
                    continue;
                };
                let new_h = self.world.surface_top(x, z, max_y);
                if old_nav.height(cx, cz) != new_h {
                    new_nav.set_surface(cx, cz, new_h);
                    updates.push((cx, cz, new_h));
                }
            }
            if !updates.is_empty() {
                let mut region: Vec<(i32, i32)> = Vec::with_capacity(updates.len() * 9);
                for &(cx, cz, _) in &updates {
                    for dz in -1..=1 {
                        for dx in -1..=1 {
                            region.push((cx + dx, cz + dz));
                        }
                    }
                }
                region.sort_unstable();
                region.dedup();
                'outer: for &(ax, az) in &region {
                    for &(dx, dz) in &NAV_NEIGHBORS {
                        let bx = ax + dx;
                        let bz = az + dz;
                        if old_nav.can_step((ax, az), (bx, bz))
                            != new_nav.can_step((ax, az), (bx, bz))
                        {
                            topology_changed = true;
                            break 'outer;
                        }
                    }
                }
            }
        }
        if updates.is_empty() {
            return;
        }
        self.sim.patch_nav_cells(&updates, topology_changed);
    }

    /// 按当前胜负规则更新 winner（歼灭 / 士气崩溃）。
    fn update_victory(&mut self) {
        match self.victory {
            VictoryConfig::Annihilation => {
                let alive_teams: Vec<TeamId> = self
                    .teams
                    .iter()
                    .copied()
                    .filter(|t| self.sim.team_stats(*t).alive > 0)
                    .collect();
                if alive_teams.is_empty() {
                    self.winner = self.teams.first().copied();
                } else if alive_teams.len() == 1 {
                    self.winner = Some(alive_teams[0]);
                }
            }
            VictoryConfig::MoraleCollapse => {
                let mut standing: Vec<TeamId> = Vec::new();
                let mut surviving: Vec<TeamId> = Vec::new();
                let mut best: Option<(TeamId, f32)> = None;
                for &team in &self.teams {
                    let stats = self.sim.team_stats(team);
                    if stats.alive == 0 {
                        continue;
                    }
                    surviving.push(team);
                    let ratio = if stats.initial == 0 {
                        0.0
                    } else {
                        stats.alive as f32 / stats.initial as f32
                    };
                    if ratio > MORALE_COLLAPSE_ALIVE_RATIO {
                        standing.push(team);
                    }
                    if best.is_none_or(|(_, r)| ratio > r) {
                        best = Some((team, ratio));
                    }
                }
                if standing.len() == 1 {
                    self.winner = Some(standing[0]);
                } else if standing.is_empty() {
                    self.winner = match surviving.as_slice() {
                        [] => self.teams.first().copied(),
                        [only] => Some(*only),
                        _ => best.map(|(team, _)| team),
                    };
                }
            }
        }
    }
}

/// HUD 默认字体不含中文字形：取场景名的 ASCII 前缀（如 "Alpha 100k 阵线对抗" → "Alpha 100k"），
/// 纯中文名回退到 "Custom Scene"，避免界面出现缺字方块。
fn hud_scene_label(name: &str) -> String {
    let prefix: String = name.chars().take_while(|c| c.is_ascii()).collect();
    let prefix = prefix.trim();
    if prefix.is_empty() {
        "Custom Scene".into()
    } else {
        prefix.into()
    }
}

fn order_target(order: &OrderConfig) -> Option<Vec2> {
    match order {
        OrderConfig::Move(x, z)
        | OrderConfig::AttackMove(x, z)
        | OrderConfig::Charge(x, z)
        | OrderConfig::Retreat(x, z) => Some(Vec2::new(*x, *z)),
        _ => None,
    }
}

/// 模拟指令 → 可序列化回放指令（GUI 选区录制用）。
fn order_to_config(order: &Order) -> OrderConfig {
    match order {
        Order::Move { target } => OrderConfig::Move(target.x, target.y),
        Order::AttackMove { target } => OrderConfig::AttackMove(target.x, target.y),
        Order::AttackTarget { target } => OrderConfig::AttackTarget(target.0),
        Order::Charge { target } => OrderConfig::Charge(target.x, target.y),
        Order::Retreat { target } => OrderConfig::Retreat(target.x, target.y),
        Order::Hold => OrderConfig::Hold,
        Order::Stop => OrderConfig::Stop,
        Order::SetFormation(formation) => OrderConfig::SetFormation(match formation {
            Formation::Line => FormationConfig::Line,
            Formation::Column => FormationConfig::Column,
            Formation::Square => FormationConfig::Square,
            Formation::Wedge => FormationConfig::Wedge,
            Formation::Loose => FormationConfig::Loose,
        }),
        Order::SetStance(stance) => OrderConfig::SetStance(match stance {
            Stance::Aggressive => StanceConfig::Aggressive,
            Stance::Defensive => StanceConfig::Defensive,
            Stance::HoldFire => StanceConfig::HoldFire,
        }),
    }
}

fn build_nav_sized(
    world: &VoxelWorld,
    size_x: usize,
    size_z: usize,
    max_height: usize,
) -> NavGrid {
    let heights = world.nav_heights(0, 0, size_x, size_z, 1, max_height as i32);
    // 与 craft-game 场景导航保持一致：允许跨越 ≤ 3 格高差，弹坑不割裂为孤立区域。
    NavGrid::from_surface_heights(size_x, size_z, 1.0, Vec2::ZERO, 3.0, heights)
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

    // 按兵种/列与后排划分战斗群，保留各列推进车道并演示预备队：
    // 剑士第 0 排（最后方）为预备队，其余按列为主攻群；弓手/抛射弓手/炮兵按列编为火力支援群；
    // 骑兵按翼编为包抄群。
    struct DemoUnit {
        squad: SquadId,
        kind: UnitKind,
        team: TeamId,
        x: f32,
        reserve: bool,
        goal: Vec2,
    }
    let mut spawned = Vec::with_capacity(specs.len());
    for spec in specs {
        let squad = sim.spawn_squad(spec.kind, spec.team, spec.center, spec.count, spec.formation);
        // 保留既有初始目标；随后编组时由战斗群接管。
        sim.issue_squad_order(
            squad,
            Order::AttackMove {
                target: spec.goal,
            },
        );
        let back_row_z = if spec.team == PLAYER_TEAM { 58.0 } else { mirror_z(58.0) };
        let reserve = spec.kind == UnitKind::Swordsman
            && (spec.center.y - back_row_z).abs() < 0.5;
        spawned.push(DemoUnit {
            squad,
            kind: spec.kind,
            team: spec.team,
            x: spec.center.x,
            reserve,
            goal: spec.goal,
        });
    }
    // 阵营推进目标：各小队初始目标加权平均。
    for (team_id, fallback) in [(0u8, Vec2::new(96.0, 108.0)), (1u8, Vec2::new(96.0, 84.0))] {
        let team = TeamId(team_id);
        let mut sum = Vec2::ZERO;
        let mut count = 0.0f32;
        for u in &spawned {
            if u.team == team && !u.reserve {
                sum += u.goal;
                count += 1.0;
            }
        }
        let advance = if count > 0.0 { sum / count } else { fallback };
        sim.set_campaign_orders(team, CampaignOrders::advance(advance));
    }
    // 分组键：(阵营, 角色编号, 列坐标, 是否预备队)。
    let kind_tag = |k: UnitKind| -> u8 {
        match k {
            UnitKind::Swordsman => 0,
            UnitKind::Archer => 1,
            UnitKind::Cavalry => 2,
            UnitKind::Cannon => 3,
            UnitKind::HighArcArcher => 4,
        }
    };
    let mut groups: std::collections::BTreeMap<(u8, u8, i32, bool), (TeamId, GroupRole, Vec<SquadId>)> =
        std::collections::BTreeMap::new();
    for u in spawned {
        let (role, x_key) = if u.reserve {
            (GroupRole::Reserve, 0i32)
        } else {
            (default_group_role(u.kind), (u.x * 10.0).round() as i32)
        };
        let key = (u.team.0, kind_tag(u.kind), x_key, u.reserve);
        groups
            .entry(key)
            .or_insert((u.team, role, Vec::new()))
            .2
            .push(u.squad);
    }
    for (_, (team, role, squads)) in groups {
        sim.create_battle_group(team, role, squads);
    }
}

pub fn setup_battle(mut commands: Commands, startup: Res<StartupScene>) {
    let mut state = match &startup.scene {
        Some(path) => match GameState::from_scene_path(path) {
            Ok(state) => state,
            Err(e) => {
                eprintln!("错误: 加载场景 `{}` 失败: {e}", path.display());
                std::process::exit(1);
            }
        },
        None => GameState::build(),
    };
    if let Some(path) = &startup.replay
        && let Err(e) = state.load_replay(path)
    {
        eprintln!("错误: {e}");
        std::process::exit(1);
    }
    if let Some(path) = &startup.record_replay
        && let Err(e) = state.start_recording(path.clone())
    {
        eprintln!("错误: {e}");
        std::process::exit(1);
    }
    commands.insert_resource(state);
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
    let mut fresh = match &game.scene_cfg {
        Some(scene) => match GameState::from_scene(scene) {
            Ok(state) => state,
            Err(_) => GameState::build(),
        },
        None => GameState::build(),
    };
    fresh.generation = generation;
    // 重开时保留回放源从头应用；录制日志按同一输出路径重置，避免 tick 回退后序列非法。
    fresh.replay_log = game.replay_log.take();
    fresh.replay_cursor = 0;
    if let Some(path) = game.record_path.take() {
        fresh.record_log = Some(match &fresh.scene_cfg {
            Some(scene) => ReplayLog::new(scene),
            None => ReplayLog::new_basic(fresh.scene_name.clone(), 0, fresh.sim.config().tick_hz),
        });
        fresh.record_path = Some(path);
        if let Err(e) = fresh.flush_recording() {
            eprintln!("错误: {e}");
        }
    }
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

    #[test]
    fn loads_scene_with_dynamic_map_size_and_restarts_same_scene() {
        let ron = r#"SceneConfig(
            name: "小场景测试",
            seed: 11,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Archer, formation: Loose, count: 4, squads_x: 1, squads_z: 1, origin: (42.0, 42.0), stride: (6.0, 6.0), order: AttackMove(20.0, 20.0)),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut game = GameState::from_scene(&scene).expect("测试场景应可构建");
        assert_eq!(game.map_size, 64);
        assert_eq!(game.world_height, 24);
        assert_eq!(game.scene_name, "Custom Scene");
        assert_eq!(game.sim.unit_count(), 8);
        game.step_tick();
        assert_eq!(game.tick_count, 1);
        assert_eq!(game.units.len(), 8);
        restart_battle(&mut game);
        assert_eq!(game.map_size, 64);
        assert_eq!(game.tick_count, 0);
        assert_eq!(game.sim.unit_count(), 8);
        assert_eq!(game.generation, 1);
        assert!(GameState::from_scene_path(std::path::Path::new("/nonexistent.ron")).is_err());
    }

    #[test]
    fn records_selection_orders_and_replays_identically() {
        let ron = r#"SceneConfig(
            name: "选区回放测试",
            seed: 11,
            tick_hz: 32,
            map: MapConfig(seed: 7, size_x: 64, size_z: 64, max_height: 24, base_height: 8.0, hill_amplitude: 1.0),
            teams: [
                TeamConfig(id: 0, name: "A", color: (0.2, 0.4, 0.9)),
                TeamConfig(id: 1, name: "B", color: (0.9, 0.2, 0.2)),
            ],
            lod: LodConfig(l0_quota: 100, l1_quota: 100),
            victory: Annihilation,
            deployments: [
                DeploymentConfig(team: 0, kind: Swordsman, formation: Line, count: 4, squads_x: 1, squads_z: 1, origin: (20.0, 20.0), stride: (6.0, 6.0), order: AttackMove(40.0, 44.0)),
                DeploymentConfig(team: 1, kind: Archer, formation: Loose, count: 4, squads_x: 1, squads_z: 1, origin: (42.0, 42.0), stride: (6.0, 6.0), order: AttackMove(20.0, 20.0)),
            ],
        )"#;
        let scene = craft_game::parse_scene(ron).expect("测试场景应可解析");
        let mut live = GameState::from_scene(&scene).expect("测试场景应可构建");
        let record_path = std::env::temp_dir().join(format!(
            "craft-rs-selection-replay-{}.ron",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&record_path);
        live.start_recording(record_path.clone()).expect("开始录制");
        let selected: Vec<UnitId> = live
            .units
            .iter()
            .filter(|u| u.team == PLAYER_TEAM)
            .take(2)
            .map(|u| u.id)
            .collect();
        live.selection = selected.iter().copied().collect();
        live.issue_to_selected(Order::Hold, None, None);
        for _ in 0..40 {
            live.step_tick();
        }
        let text = std::fs::read_to_string(&record_path).expect("录制文件已落盘");
        let log = ReplayLog::from_ron(&text).expect("录制日志可解析");
        log.validate(&scene).expect("录制日志与场景匹配");
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.entries[0].tick, 0);
        assert_eq!(log.entries[0].order, OrderConfig::Hold);
        let mut expected_ids: Vec<u32> = selected.iter().map(|id| id.0).collect();
        expected_ids.sort_unstable();
        assert_eq!(log.entries[0].unit_ids, expected_ids);

        let mut replay = GameState::from_scene(&scene).expect("回放场景应可构建");
        replay.load_replay(&record_path).expect("加载回放");
        for _ in 0..40 {
            replay.step_tick();
        }
        assert_eq!(replay.tick_count, live.tick_count);
        assert_eq!(replay.death_count, live.death_count);
        assert_eq!(replay.units, live.units, "选区回放应与实时运行一致");

        let _ = std::fs::remove_file(&record_path);
    }
}
