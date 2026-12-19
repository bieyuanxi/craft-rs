//! 权威对局会话：场景 → 体素世界/导航/模拟构建，推进、事件处理、胜负与确定性哈希。

use craft_core::{TeamId, Vec2};
use craft_nav::NavGrid;
use craft_sim::{
    CampaignOrders, GroupRole, Order, ProjectileKind, SimConfig, SimEvent, SimWorld, SquadId,
    SimSnapshot, TeamStats, UnitId, UnitKind, UnitState, default_group_role,
};
use craft_voxel::{BlockRegistry, VoxelWorld, WorldGenConfig};

use crate::scene::{OrderConfig, SceneConfig, SceneError, VictoryConfig, validate_scene};

/// 一个场景的对局运行时（无窗口/无渲染依赖，窗口与无头模式共用）。
pub struct GameSession {
    scene_name: String,
    seed: u64,
    tick_hz: u32,
    world: VoxelWorld,
    sim: SimWorld,
    world_height: usize,
    teams: Vec<TeamId>,
    victory: VictoryConfig,
    winner: Option<TeamId>,
    tick_count: u64,
    deaths: u32,
    explosions: u32,
    nav_updates: u32,
    nav_topology_changes: u32,
    events_buf: Vec<SimEvent>,
    /// 浸泡测试模式：胜负判定后仍继续推进模拟（默认结束后停止）。
    continue_after_winner: bool,
}

/// 8 邻域偏移，用于检测地形高度变化是否改变可通行关系。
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

impl GameSession {
    /// 校验场景并构建完整对局（体素世界 + 导航 + 模拟 + 初始部署与指令）。
    pub fn from_scene(scene: &SceneConfig) -> Result<Self, SceneError> {
        validate_scene(scene)?;
        let map = &scene.map;
        let world_cfg = WorldGenConfig {
            seed: map.seed,
            size_x: map.size_x,
            size_z: map.size_z,
            max_height: map.max_height,
            base_height: map.base_height,
            hill_amplitude: map.hill_amplitude,
        };
        let mut world = VoxelWorld::generate(BlockRegistry::default_blocks(), &world_cfg);
        world.mark_all_dirty();
        let nav = build_nav(&world, map.size_x, map.size_z, map.max_height);
        let sim_cfg = SimConfig {
            tick_hz: scene.tick_hz,
            l0_quota: scene.lod.l0_quota,
            l1_quota: scene.lod.l1_quota,
            ..SimConfig::default()
        };
        let mut sim = SimWorld::with_seed(nav, sim_cfg, scene.seed);

        // 每个部署块编为一个战斗群；按部署目标生成阵营战役推进目标。
        struct PendingGroup {
            team: TeamId,
            role: GroupRole,
            squads: Vec<SquadId>,
        }
        let mut pending_groups: Vec<PendingGroup> = Vec::new();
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
                    let squad = sim.spawn_squad(kind, team, center, dep.count as usize, formation);
                    if dep.stance != crate::scene::StanceConfig::default() {
                        sim.issue_squad_order(squad, Order::SetStance(dep.stance.to_sim()));
                    }
                    squads.push(squad);
                }
            }
            // 同部署块共享同一指令目标点（共享流场缓存），各小队按初始站位偏移保持阵列。
            sim.issue_squad_group_order(&squads, order.clone(), true);
            // 场景显式坚守/停止/撤退指令保持人工接管语义，不编入进攻性 AI 战斗群。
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
                pending_groups.push(PendingGroup {
                    team,
                    role: default_group_role(kind),
                    squads,
                });
            }
        }
        // 阵营指挥官：主推进目标取各部署目标按小队数加权平均；先设战役目标再编战斗群。
        for team_cfg in &scene.teams {
            let team = TeamId(team_cfg.id);
            let advance = order_weight
                .get(&team_cfg.id)
                .filter(|(_, w)| *w > 0.0)
                .map(|(sum, w)| *sum / *w)
                .unwrap_or(Vec2::ZERO);
            sim.set_campaign_orders(team, CampaignOrders::advance(advance));
        }
        for pg in pending_groups {
            sim.create_battle_group(pg.team, pg.role, pg.squads);
        }

        sim.assign_simulation_lod();
        // 预热初始指令目标的共享流场：把整图流场计算移出模拟步，避免首个 tick 尖峰。
        for dep in &scene.deployments {
            if let Some(target) = order_target(&dep.order) {
                sim.precompute_flow_at(target);
            }
        }

        let teams: Vec<TeamId> = scene.teams.iter().map(|t| TeamId(t.id)).collect();
        let mut session = Self {
            scene_name: scene.name.clone(),
            seed: scene.seed,
            tick_hz: scene.tick_hz,
            world,
            sim,
            world_height: map.max_height,
            teams,
            victory: scene.victory.clone(),
            winner: None,
            tick_count: 0,
            deaths: 0,
            explosions: 0,
            nav_updates: 0,
            nav_topology_changes: 0,
            events_buf: Vec::new(),
            continue_after_winner: false,
        };
        session.update_victory();
        Ok(session)
    }

    pub fn scene_name(&self) -> &str {
        &self.scene_name
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn tick_hz(&self) -> u32 {
        self.tick_hz
    }

    pub fn world(&self) -> &VoxelWorld {
        &self.world
    }

    pub fn sim(&self) -> &SimWorld {
        &self.sim
    }

    pub fn teams(&self) -> &[TeamId] {
        &self.teams
    }

    pub fn winner(&self) -> Option<TeamId> {
        self.winner
    }

    pub fn tick_count(&self) -> u64 {
        self.tick_count
    }

    pub fn deaths(&self) -> u32 {
        self.deaths
    }

    pub fn explosions(&self) -> u32 {
        self.explosions
    }

    pub fn nav_updates(&self) -> u32 {
        self.nav_updates
    }

    pub fn nav_topology_changes(&self) -> u32 {
        self.nav_topology_changes
    }

    pub fn team_stats(&self, team: TeamId) -> TeamStats {
        self.sim.team_stats(team)
    }

    /// 设置胜负判定后是否继续推进（默认 false：结束后模拟停止，供浸泡/压力测试开关）。
    pub fn set_continue_after_winner(&mut self, flag: bool) {
        self.continue_after_winner = flag;
    }

    /// 对指定阵营的全部存活单位下达一条指令（回放/外部驱动与窗口模式共用）。
    pub fn apply_order(&mut self, team: u8, order: &OrderConfig) -> Result<(), SceneError> {
        let team_id = TeamId(team);
        if !self.teams.contains(&team_id) {
            return Err(SceneError::new(
                "order.team",
                format!("指令引用未声明阵营 id {team}"),
            ));
        }
        let mut units = Vec::new();
        self.sim.units_snapshot(&mut units);
        let ids: Vec<_> = units
            .iter()
            .filter(|u| u.team == team_id)
            .map(|u| u.id)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        self.sim.issue_order(&ids, order.to_sim());
        Ok(())
    }

    /// 对指定阵营的选区单位下达指令（`unit_ids` 为全局 `UnitId.0`；空切片表示整队指令）。
    ///
    /// 已阵亡/不存在的选中单位会被跳过；选区单位属于其他阵营时报错（回放日志与场景不一致）。
    pub fn apply_order_to_units(
        &mut self,
        team: u8,
        order: &OrderConfig,
        unit_ids: &[u32],
    ) -> Result<(), SceneError> {
        let team_id = TeamId(team);
        if !self.teams.contains(&team_id) {
            return Err(SceneError::new(
                "order.team",
                format!("指令引用未声明阵营 id {team}"),
            ));
        }
        if unit_ids.is_empty() {
            return self.apply_order(team, order);
        }
        let mut units = Vec::new();
        self.sim.units_snapshot(&mut units);
        let owners: std::collections::BTreeMap<UnitId, TeamId> =
            units.iter().map(|u| (u.id, u.team)).collect();
        let mut ids = Vec::with_capacity(unit_ids.len());
        for &raw in unit_ids {
            let id = UnitId(raw);
            let Some(&owner) = owners.get(&id) else {
                continue;
            };
            if owner != team_id {
                return Err(SceneError::new(
                    "order.unit_ids",
                    format!(
                        "回放指令选区单位 {raw} 属于阵营 {}，与指令阵营 {team} 不一致",
                        owner.0
                    ),
                ));
            }
            ids.push(id);
        }
        if ids.is_empty() {
            return Ok(());
        }
        self.sim.issue_order(&ids, order.to_sim());
        Ok(())
    }

    /// 应用回放日志中落在当前 tick 的全部指令；返回本次应用的条数。
    pub fn apply_replay_tick(&mut self, log: &crate::replay::ReplayLog) -> Result<usize, SceneError> {
        let tick = self.tick_count;
        let mut applied = 0usize;
        for entry in &log.entries {
            if entry.tick == tick {
                self.apply_order_to_units(entry.team, &entry.order, &entry.unit_ids)?;
                applied += 1;
            }
        }
        Ok(applied)
    }

    /// 会话级一致性自检：模拟索引/统计不变量 + 空间索引 + 快照计数一致性。
    pub fn check_invariants(&mut self) -> Vec<String> {
        let mut errors = self.sim.check_invariants();
        errors.extend(self.sim.verify_spatial_indices());
        let mut units = Vec::new();
        self.sim.units_snapshot(&mut units);
        if units.len() != self.sim.unit_count() {
            errors.push(format!(
                "单位快照数量 {} 与存活计数 {} 不一致",
                units.len(),
                self.sim.unit_count()
            ));
        }
        let kinds: usize = self.sim.alive_kind_counts().iter().sum();
        if kinds != units.len() {
            errors.push(format!(
                "兵种统计合计 {kinds} 与存活快照 {} 不一致",
                units.len()
            ));
        }
        // alive_state_counts 末槽为 Dead 且恒为 0，仅统计前 4 个存活状态。
        let states: usize = self.sim.alive_state_counts()[..4].iter().sum();
        if states != units.len() {
            errors.push(format!(
                "状态统计合计 {states} 与存活快照 {} 不一致",
                units.len()
            ));
        }
        let mut projectiles = Vec::new();
        self.sim.projectiles_snapshot(&mut projectiles);
        if projectiles.len() != self.sim.projectile_count() {
            errors.push(format!(
                "投射物快照 {} 与活跃计数 {} 不一致",
                projectiles.len(),
                self.sim.projectile_count()
            ));
        }
        if errors.len() > 16 {
            errors.truncate(16);
            errors.push("…（更多不一致项已省略）".into());
        }
        errors
    }

    /// 推进一个固定模拟步；处理爆炸对体素/导航的影响与胜负判定。结束后不再推进。
    pub fn step(&mut self) {
        if self.winner.is_some() && !self.continue_after_winner {
            return;
        }
        self.sim.tick(&self.world);
        self.tick_count += 1;

        let mut events = std::mem::take(&mut self.events_buf);
        self.sim.drain_events(&mut events);
        let mut removed_columns: Vec<(i32, i32)> = Vec::new();
        for ev in &events {
            match ev {
                SimEvent::Explosion { pos, radius } => {
                    self.explosions += 1;
                    // 地形破坏半径小于战斗溅射半径，保证坑深可控、不破坏世界底板（与 M1 一致）。
                    let carve_radius = (radius * 0.25).clamp(0.6, 1.2);
                    for p in self.world.explode(*pos, carve_radius) {
                        removed_columns.push((p.x, p.z));
                    }
                }
                SimEvent::UnitDied { .. } => self.deaths += 1,
                SimEvent::Impact { .. } | SimEvent::Shot { .. } => {}
            }
        }
        if !removed_columns.is_empty() {
            self.apply_terrain_nav_updates(&mut removed_columns);
        }
        self.update_victory();
        self.events_buf = events;
    }

    /// 连续推进至指定 tick 上限或对局结束；返回实际执行的步数。
    pub fn run_until(&mut self, max_ticks: u64) -> u64 {
        let mut ran = 0;
        while ran < max_ticks && (self.winner.is_none() || self.continue_after_winner) {
            self.step();
            ran += 1;
        }
        ran
    }

    /// 将爆炸破坏的列增量同步到导航网格：仅重采样受影响列，
    /// 并检测是否改变相邻单元的可通行关系（决定流场缓存是否需要失效）。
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
                let Some((cx, cz)) = old_nav.world_to_cell(Vec2::new(x as f32 + 0.5, z as f32 + 0.5))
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
                // 受高度变化影响的边不仅包括与变化格相邻的边，也包括变化格作为对角拐角
                // 参与的邻格对角边；取变化格 3×3 膨胀区域内的全部双向 `can_step` 对比。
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
        self.nav_updates += 1;
        if topology_changed {
            self.nav_topology_changes += 1;
        }
    }

    /// 确定性状态哈希（FNV-1a 64）：覆盖步数、阵营统计、体素变化计数、
    /// 全部存活单位与活跃投射物，用于固定种子回归（AS-08）。
    pub fn state_hash(&self) -> u64 {
        let mut h = StateHasher::new();
        h.write_u64(self.tick_count);
        h.write_u64(self.seed);
        h.write_u64(u64::from(self.deaths));
        h.write_u64(u64::from(self.explosions));
        h.write_u64(self.world.solid_count() as u64);
        for team in &self.teams {
            let stats = self.sim.team_stats(*team);
            h.write_u8(team.0);
            h.write_u64(stats.initial as u64);
            h.write_u64(stats.alive as u64);
            h.write_u64(stats.casualties as u64);
        }
        let mut units: Vec<SimSnapshot> = Vec::new();
        self.sim.units_snapshot(&mut units);
        h.write_u64(units.len() as u64);
        for u in &units {
            h.write_u32(u.id.0);
            h.write_u8(u.team.0);
            h.write_u8(kind_tag(u.kind));
            h.write_f32(u.pos.x);
            h.write_f32(u.pos.y);
            h.write_f32(u.pos.z);
            h.write_f32(u.yaw);
            h.write_f32(u.hp_ratio);
            h.write_f32(u.morale);
            h.write_u8(state_tag(u.state));
        }
        let mut projectiles = Vec::new();
        self.sim.projectiles_snapshot(&mut projectiles);
        h.write_u64(projectiles.len() as u64);
        for p in &projectiles {
            h.write_u8(projectile_tag(p.kind));
            h.write_u8(p.team.0);
            h.write_f32(p.pos.x);
            h.write_f32(p.pos.y);
            h.write_f32(p.pos.z);
            h.write_f32(p.velocity.x);
            h.write_f32(p.velocity.y);
            h.write_f32(p.velocity.z);
        }
        h.finish()
    }

    fn update_victory(&mut self) {
        if self.winner.is_some() {
            return;
        }
        match self.victory {
            VictoryConfig::Annihilation => {
                let alive_teams: Vec<TeamId> = self
                    .teams
                    .iter()
                    .copied()
                    .filter(|t| self.sim.team_stats(*t).alive > 0)
                    .collect();
                if alive_teams.is_empty() {
                    // 同归于尽判首个阵营胜，与 M1 语义保持一致。
                    self.winner = self.teams.first().copied();
                } else if alive_teams.len() == 1 {
                    self.winner = Some(alive_teams[0]);
                }
            }
            VictoryConfig::MoraleCollapse => {
                // 一方兵力崩溃即结束；双方同时崩溃时比较存活比例（同比例判首个阵营）。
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
                    if ratio > crate::scene::MORALE_COLLAPSE_ALIVE_RATIO {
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

fn order_target(order: &OrderConfig) -> Option<Vec2> {
    match order {
        OrderConfig::Move(x, z)
        | OrderConfig::AttackMove(x, z)
        | OrderConfig::Charge(x, z)
        | OrderConfig::Retreat(x, z) => Some(Vec2::new(*x, *z)),
        _ => None,
    }
}

/// 由体素世界生成导航网格（1 m 列；场景地图允许跨越 ≤ 3 格高差以保持山丘/弹坑连通）。
pub fn build_nav(world: &VoxelWorld, size_x: usize, size_z: usize, max_height: usize) -> NavGrid {
    let heights = world.nav_heights(0, 0, size_x, size_z, 1, max_height as i32);
    // 场景地图允许跨越最高 3 格的高度差：山丘起伏与爆炸弹坑壁不会形成孤立不可达区域，
    // 避免残兵掉入小坑后与主战场永久割裂（既有单测地图使用各自 max_step，不受影响）。
    NavGrid::from_surface_heights(size_x, size_z, 1.0, Vec2::ZERO, 3.0, heights)
}

fn kind_tag(kind: UnitKind) -> u8 {
    match kind {
        UnitKind::Swordsman => 0,
        UnitKind::Archer => 1,
        UnitKind::Cavalry => 2,
        UnitKind::Cannon => 3,
        UnitKind::HighArcArcher => 4,
        UnitKind::Spearman => 5,
    }
}

fn state_tag(state: UnitState) -> u8 {
    match state {
        UnitState::Idle => 0,
        UnitState::Moving => 1,
        UnitState::Attacking => 2,
        UnitState::Routing => 3,
        UnitState::Dead => 4,
    }
}

fn projectile_tag(kind: ProjectileKind) -> u8 {
    match kind {
        ProjectileKind::Arrow => 0,
        ProjectileKind::Bullet => 1,
        ProjectileKind::Cannonball => 2,
        ProjectileKind::Shell => 3,
        ProjectileKind::LongArrow => 4,
    }
}

/// FNV-1a 64 位增量哈希器（无堆分配，逐字段写入）。
struct StateHasher(u64);

impl StateHasher {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.write_bytes(&[v]);
    }

    fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    fn write_f32(&mut self, v: f32) {
        // 规范化 -0.0 与 NaN，避免同平台位模式噪声影响回归哈希。
        let bits = if v == 0.0 {
            0u32
        } else if v.is_nan() {
            f32::NAN.to_bits()
        } else {
            v.to_bits()
        };
        self.write_u32(bits);
    }

    fn finish(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{
        DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, TeamConfig,
        UnitKindConfig, parse_scene,
    };

    fn small_scene() -> SceneConfig {
        let ron = r#"
SceneConfig(
    name: "session 测试",
    seed: 2024,
    tick_hz: 32,
    map: MapConfig(
        seed: 11,
        size_x: 64,
        size_z: 64,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 2.0,
    ),
    teams: [
        TeamConfig(id: 0, name: "蓝方", color: (0.2, 0.4, 0.9)),
        TeamConfig(id: 1, name: "红方", color: (0.9, 0.2, 0.2)),
    ],
    deployments: [
        DeploymentConfig(
            team: 0,
            kind: Swordsman,
            formation: Square,
            count: 8,
            squads_x: 1,
            squads_z: 1,
            origin: (28.0, 28.0),
            stride: (8.0, 8.0),
            order: AttackMove(28.0, 40.0),
        ),
        DeploymentConfig(
            team: 1,
            kind: Swordsman,
            formation: Square,
            count: 4,
            squads_x: 1,
            squads_z: 1,
            origin: (28.0, 40.0),
            stride: (8.0, 8.0),
            order: Hold,
        ),
    ],
)
"#;
        parse_scene(ron).expect("scene parses")
    }

    #[test]
    fn builds_session_and_resolves_melee_quickly() {
        let scene = small_scene();
        let mut session = GameSession::from_scene(&scene).expect("session builds");
        assert_eq!(session.tick_hz(), 32);
        assert_eq!(session.seed(), 2024);
        assert_eq!(session.teams(), &[TeamId(0), TeamId(1)]);
        assert_eq!(session.team_stats(TeamId(0)).initial, 8);
        assert_eq!(session.team_stats(TeamId(1)).initial, 4);
        assert_eq!(session.tick_count(), 0);
        assert_eq!(session.winner(), None);

        let ran = session.run_until(4000);
        assert!(ran > 0 && ran <= 4000);
        let winner = session.winner().expect("battle resolves");
        assert_eq!(winner, TeamId(0), "8 swordsmen should defeat 4");
        assert_eq!(session.deaths(), 4);
        assert_eq!(session.team_stats(TeamId(1)).alive, 0);
        assert!(session.team_stats(TeamId(0)).alive > 0);
        let ticks_after_win = session.tick_count();
        let hash_after_win = session.state_hash();
        // 胜负已定后模拟必须停止。
        session.step();
        assert_eq!(session.tick_count(), ticks_after_win);
        assert_eq!(session.state_hash(), hash_after_win);
    }

    #[test]
    fn fixed_seed_runs_are_deterministic_and_seed_sensitive() {
        let scene = small_scene();
        let mut a = GameSession::from_scene(&scene).expect("build a");
        let mut b = GameSession::from_scene(&scene).expect("build b");
        assert_eq!(a.state_hash(), b.state_hash());
        for _ in 0..100 {
            a.step();
            b.step();
        }
        assert_eq!(a.tick_count(), 100);
        assert_eq!(a.state_hash(), b.state_hash());

        let mut other = scene.clone();
        other.seed = 999;
        let mut c = GameSession::from_scene(&other).expect("build c");
        for _ in 0..100 {
            c.step();
        }
        assert_ne!(a.state_hash(), c.state_hash());
    }

    #[test]
    fn deployment_group_orders_preserve_array_spacing() {
        let mut scene = small_scene();
        let dep = &mut scene.deployments[0];
        dep.squads_x = 2;
        dep.squads_z = 1;
        dep.origin = (22.0, 20.0);
        dep.stride = (10.0, 10.0);
        dep.order = OrderConfig::AttackMove(27.0, 35.0);
        // 红方保持远离，避免在检查阵列前进入视野交战。
        scene.deployments[1].origin = (50.0, 56.0);
        scene.deployments[1].order = OrderConfig::Hold;
        let mut session = GameSession::from_scene(&scene).expect("session builds");
        for _ in 0..120 {
            session.step();
        }
        let centroid = |session: &GameSession, sq: SquadId| -> Vec2 {
            let ids = session.sim.squad_members(sq);
            let mut sum = Vec2::ZERO;
            let mut n = 0u32;
            for id in ids {
                if let Some(p) = session.sim.unit_position(id) {
                    sum += Vec2::new(p.x, p.z);
                    n += 1;
                }
            }
            if n > 0 { sum / n as f32 } else { Vec2::ZERO }
        };
        let left = centroid(&session, SquadId(0));
        let right = centroid(&session, SquadId(1));
        assert!(
            (left.x - 22.0).abs() < 1.0 && (right.x - 32.0).abs() < 1.0,
            "同部署小队应向各自偏移目标推进并保持横向间距: left={left:?}, right={right:?}"
        );
        assert!(
            (right.x - left.x - 10.0).abs() < 1.2,
            "部署阵列横向间距不应坍缩: left={left:?}, right={right:?}"
        );
        assert!(left.y > 28.0 && right.y > 28.0, "全阵应同步推进: {left:?} {right:?}");
    }

    #[test]
    fn replay_orders_apply_and_continue_after_winner_steps() {
        let scene = small_scene();
        let mut base = GameSession::from_scene(&scene).expect("build base");
        let mut replay = GameSession::from_scene(&scene).expect("build replay");
        let mut log = crate::replay::ReplayLog::new(&scene);
        log.record(1, 0, OrderConfig::Hold);
        log.validate(&scene).expect("valid replay log");
        for _ in 0..20 {
            base.step();
            let applied = replay.apply_replay_tick(&log).expect("apply replay tick");
            if replay.tick_count() == 1 {
                assert_eq!(applied, 1);
            }
            replay.step();
        }
        assert_ne!(base.state_hash(), replay.state_hash());
        assert!(replay.apply_order(9, &OrderConfig::Hold).is_err());

        // 默认胜负后停止；浸泡模式显式开启后继续推进。
        let mut session = GameSession::from_scene(&scene).expect("build session");
        session.run_until(4000);
        assert!(session.winner().is_some());
        let ticks_at_win = session.tick_count();
        session.step();
        assert_eq!(session.tick_count(), ticks_at_win);
        session.set_continue_after_winner(true);
        session.step();
        assert_eq!(session.tick_count(), ticks_at_win + 1);
        assert!(session.check_invariants().is_empty());
    }

    #[test]
    fn selection_replay_matches_live_order_and_skips_dead_units() {
        let scene = small_scene();
        let mut base = GameSession::from_scene(&scene).expect("build base");
        let mut replay = GameSession::from_scene(&scene).expect("build replay");
        let mut live = GameSession::from_scene(&scene).expect("build live");
        let mut snapshot = Vec::new();
        live.sim.units_snapshot(&mut snapshot);
        let blue_ids: Vec<u32> = snapshot
            .iter()
            .filter(|u| u.team == TeamId(0))
            .take(2)
            .map(|u| u.id.0)
            .collect();
        assert_eq!(blue_ids.len(), 2);
        let mut log = crate::replay::ReplayLog::new(&scene);
        log.record_units(1, 0, OrderConfig::Hold, blue_ids.clone());
        log.validate(&scene).expect("valid replay log");

        for _ in 0..20 {
            base.step();
            let applied = replay.apply_replay_tick(&log).expect("apply replay tick");
            if replay.tick_count() == 1 {
                assert_eq!(applied, 1);
            }
            replay.step();
            if live.tick_count() == 1 {
                let ids: Vec<UnitId> = blue_ids.iter().map(|raw| UnitId(*raw)).collect();
                live.sim.issue_order(&ids, Order::Hold);
            }
            live.step();
        }
        assert_eq!(
            replay.state_hash(),
            live.state_hash(),
            "选区回放结果必须与实时指令一致"
        );
        assert_ne!(
            base.state_hash(),
            replay.state_hash(),
            "仅选区单位应被指令影响"
        );

        // 已阵亡/不存在的选区单位跳过应用，不影响整体哈希。
        let mut skip = GameSession::from_scene(&scene).expect("build skip");
        let mut skip_log = crate::replay::ReplayLog::new(&scene);
        skip_log.record_units(1, 0, OrderConfig::Hold, vec![9999]);
        let mut base2 = GameSession::from_scene(&scene).expect("build base2");
        for _ in 0..10 {
            base2.step();
            skip.apply_replay_tick(&skip_log).expect("skip missing unit");
            skip.step();
        }
        assert_eq!(skip.state_hash(), base2.state_hash());

        // 选区单位属于其他阵营时必须报错。
        let red_id = snapshot
            .iter()
            .find(|u| u.team == TeamId(1))
            .map(|u| u.id.0)
            .expect("red unit exists");
        let mut bad = crate::replay::ReplayLog::new(&scene);
        bad.record_units(1, 0, OrderConfig::Hold, vec![red_id]);
        let mut wrong = GameSession::from_scene(&scene).expect("build wrong");
        wrong.step();
        let err = wrong.apply_replay_tick(&bad).unwrap_err().to_string();
        assert!(err.contains("选区单位"), "err={err}");
    }

    #[test]
    fn session_rejects_invalid_scene() {
        let mut scene = small_scene();
        scene.deployments[0].team = 7;
        let err = match GameSession::from_scene(&scene) {
            Ok(_) => panic!("非法场景不应构建成功"),
            Err(e) => e,
        };
        assert_eq!(err.field.as_deref(), Some("deployments[0].team"));
    }

    #[test]
    fn scene_defaults_and_types_are_configurable() {
        let scene = SceneConfig {
            name: "..".into(),
            seed: 1,
            tick_hz: 10,
            map: MapConfig {
                seed: 2,
                size_x: 32,
                size_z: 32,
                max_height: 24,
                base_height: 6.0,
                hill_amplitude: 1.0,
            },
            teams: vec![
                TeamConfig {
                    id: 3,
                    name: "甲".into(),
                    color: (1.0, 0.0, 0.0),
                },
                TeamConfig {
                    id: 4,
                    name: "乙".into(),
                    color: (0.0, 0.0, 1.0),
                },
            ],
            lod: LodConfig::default(),
            victory: VictoryConfig::Annihilation,
            deployments: vec![
                DeploymentConfig {
                    team: 3,
                    kind: UnitKindConfig::Swordsman,
                    formation: FormationConfig::Column,
                    count: 2,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (8.0, 8.0),
                    stride: (1.0, 1.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Defensive,
                },
                DeploymentConfig {
                    team: 4,
                    kind: UnitKindConfig::Archer,
                    formation: FormationConfig::Loose,
                    count: 2,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (24.0, 24.0),
                    stride: (1.0, 1.0),
                    order: OrderConfig::SetStance(crate::scene::StanceConfig::HoldFire),
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let session = GameSession::from_scene(&scene).expect("non-zero team ids work");
        assert_eq!(session.team_stats(TeamId(3)).initial, 2);
        assert_eq!(session.team_stats(TeamId(4)).initial, 2);
        assert_eq!(session.teams(), &[TeamId(3), TeamId(4)]);
    }

    #[test]
    fn morale_collapse_victory_triggers_before_annihilation() {
        let ron = r#"
SceneConfig(
    name: "士气崩溃胜利",
    seed: 77,
    tick_hz: 32,
    map: MapConfig(
        seed: 5,
        size_x: 64,
        size_z: 64,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 1.0,
    ),
    teams: [
        TeamConfig(id: 0, name: "蓝方", color: (0.2, 0.4, 0.9)),
        TeamConfig(id: 1, name: "红方", color: (0.9, 0.2, 0.2)),
    ],
    victory: MoraleCollapse,
    deployments: [
        DeploymentConfig(
            team: 0,
            kind: Swordsman,
            formation: Square,
            count: 64,
            squads_x: 1,
            squads_z: 1,
            origin: (24.0, 26.0),
            stride: (8.0, 8.0),
            order: AttackMove(24.0, 40.0),
        ),
        DeploymentConfig(
            team: 1,
            kind: Swordsman,
            formation: Square,
            count: 12,
            squads_x: 1,
            squads_z: 1,
            origin: (24.0, 40.0),
            stride: (8.0, 8.0),
            order: Hold,
        ),
    ],
)
"#;
        let scene = parse_scene(ron).expect("scene parses");
        let mut session = GameSession::from_scene(&scene).expect("session builds");
        session.run_until(4000);
        assert_eq!(session.winner(), Some(TeamId(0)));
        let red_alive = session.team_stats(TeamId(1)).alive;
        assert!(
            red_alive > 0,
            "morale collapse should resolve before the last enemy dies"
        );
        assert!(
            red_alive as f32 / 12.0 <= crate::scene::MORALE_COLLAPSE_ALIVE_RATIO,
            "collapsed side ratio below threshold, alive={red_alive}"
        );
    }
}
