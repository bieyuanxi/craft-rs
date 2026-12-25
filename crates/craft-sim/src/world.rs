use super::*;
use crate::tuning::*;
use crate::movement::{NavEdgeCheck, NAV_EDGE_NEIGHBORS, flow_points_along_edge};
use crate::util::is_valid_enemy_target;
use std::time::Instant;

/// 记录当前阶段耗时（毫秒）并重置计时起点；未开启阶段计时时为空操作。
fn mark_stage(clock: &mut Option<Instant>, out: &mut f32) {
    if let Some(start) = clock.as_mut() {
        *out = start.elapsed().as_secs_f32() * 1000.0;
        *start = Instant::now();
    }
}

/// 按单位 id 与武器类型派生独立随机流（不受其他单位增删/遍历顺序影响）。
pub(crate) fn derive_unit_rng(seed: u64, unit_id: u32, kind: UnitKind) -> Rng {
    let kind_salt = kind.def().rng_salt;
    let base = Rng::from_seed(seed);
    let stream = ((unit_id as u64) << 8) ^ kind_salt.wrapping_mul(0xD1B5_4A32_D192_ED03);
    base.fork(stream)
}

impl SimWorld {
    pub fn new(nav_grid: NavGrid, config: SimConfig) -> Self {
        Self::with_seed(nav_grid, config, DEFAULT_SIM_SEED)
    }

    /// 以指定随机种子构造世界（内部仅用于弹丸散布等模拟随机）。
    pub fn with_seed(nav_grid: NavGrid, config: SimConfig, seed: u64) -> Self {
        let acquire_grid = AcquireGrid::from_nav_grid(&nav_grid);
        let reach = NavReach::new(&nav_grid);
        let stage_pool = StagePool::new(config.parallel_workers);
        Self {
            nav_grid,
            reach,
            config,
            units: Vec::new(),
            squads: Vec::new(),
            teams: BTreeMap::new(),
            projectiles: Vec::new(),
            fire_patches: Vec::new(),
            fire_patch_seq: 0,
            burning_units: Vec::new(),
            burning_states: HashMap::new(),
            rose_states: HashMap::new(),
            horse_archer_states: HashMap::new(),
            avoid_targets: HashMap::new(),
            events: Vec::new(),
            flow_cache: FlowCacheMap::default(),
            flow_prefetch: FlowPrefetch::default(),
            spatial: SpatialHash::new(HASH_CELL_SIZE),
            acquire_grid,
            seed,
            alive_unit_count: 0,
            tick_index: 0,
            sep_accum: Vec::new(),
            sep_buffers: Vec::new(),
            sep_accum_dirty: Vec::new(),
            sep_active_bits: Vec::new(),
            sep_active_dense: Vec::new(),
            sep_knockback_dense: Vec::new(),
            stage_pool,
            move_shards: Vec::new(),
            move_inserted_cells: Vec::new(),
            movement_team_blocks: Vec::new(),
            movement_team_blocks_len: 0,
            sep_grid: SepGrid::new(),
            sep_units: Vec::new(),
            sep_max_radius: 0.0,
            sep_grid_valid: false,
            sep_query_slack: 0.0,
            solo_units: Vec::new(),
            scratch_ids: Vec::new(),
            flow_budget: FLOW_COMPUTE_BUDGET_PER_TICK,
            goal_cell_cache: None,
            battle_groups: Vec::new(),
            campaigns: BTreeMap::new(),
            ai_stats: AiStats::default(),
            stage_profiling: false,
            stage_samples: Vec::new(),
            combat_active_shards: Vec::new(),
            hot_units: UnitHotColumns::default(),
        }
    }

    /// 开启/关闭单步分阶段耗时采样；关闭时清空已累计样本。
    pub fn set_stage_profiling(&mut self, enabled: bool) {
        self.stage_profiling = enabled;
        if !enabled {
            self.stage_samples.clear();
        }
    }

    /// 返回已记录的分阶段耗时样本（仅在开启阶段计时后非空）。
    pub fn stage_samples(&self) -> &[StageDurations] {
        &self.stage_samples
    }

    pub fn config(&self) -> &SimConfig {
        &self.config
    }

    /// 本世界解析后的阶段并行物理 worker 数（仅影响调度，不影响模拟结果与 state_hash）。
    pub fn parallel_workers(&self) -> usize {
        self.stage_pool.workers()
    }

    /// 将单个单位的位置/阵营/存活热列同步到 `Unit` 当前值（测试直接改 Unit 后使用）。
    #[cfg(test)]
    pub(crate) fn sync_hot_unit(&mut self, idx: usize) {
        let u = &self.units[idx];
        self.hot_units.pos[idx] = Vec2::new(u.pos.x, u.pos.z);
        self.hot_units.team[idx] = u.team.0;
        self.hot_units.alive[idx] = u8::from(u.alive);
        self.hot_units.radius[idx] = u.kind.def().stats.radius.max(0.0);
        self.hot_units.knockback[idx] = u.knockback;
    }

    /// 调试构建下核对热列镜像与 `Unit` 一致，防止遗漏新增的位置/死亡写路径。
    #[cfg(debug_assertions)]
    pub(crate) fn debug_verify_hot_columns(&self) {
        assert_eq!(self.hot_units.len(), self.units.len());
        for (idx, u) in self.units.iter().enumerate() {
            assert_eq!(
                self.hot_units.pos[idx],
                Vec2::new(u.pos.x, u.pos.z),
                "hot pos mismatch at unit {idx}"
            );
            assert_eq!(self.hot_units.team[idx], u.team.0, "hot team mismatch at unit {idx}");
            assert_eq!(
                self.hot_units.alive[idx],
                u8::from(u.alive),
                "hot alive mismatch at unit {idx}"
            );
            assert_eq!(
                self.hot_units.radius[idx].to_bits(),
                u.kind.def().stats.radius.max(0.0).to_bits(),
                "hot radius mismatch at unit {idx}"
            );
            assert_eq!(
                self.hot_units.knockback[idx].x.to_bits(),
                u.knockback.x.to_bits(),
                "hot knockback.x mismatch at unit {idx}"
            );
            assert_eq!(
                self.hot_units.knockback[idx].y.to_bits(),
                u.knockback.y.to_bits(),
                "hot knockback.y mismatch at unit {idx}"
            );
        }
    }

    pub fn nav_grid(&self) -> &NavGrid {
        &self.nav_grid
    }

    /// 替换导航网格（体素地形变化后由应用层重建传入）；各小队流场缓存需失效。
    pub fn set_nav_grid(&mut self, grid: NavGrid) {
        self.nav_grid = grid;
        self.flow_cache.clear();
        self.invalidate_flow_prefetch();
        self.goal_cell_cache = None;
        self.spatial.clear();
        self.acquire_grid = AcquireGrid::from_nav_grid(&self.nav_grid);
        self.reach = NavReach::new(&self.nav_grid);
        let grid = &self.nav_grid;
        for idx in 0..self.units.len() {
            let unit = &mut self.units[idx];
            if unit.alive {
                let p = Vec2::new(unit.pos.x, unit.pos.z);
                // 无地表高度（不可行走/界外）时保留原 y，避免静默埋到 0。
                if let Some(h) = grid.surface_height_at_world(p)
                    && h.is_finite()
                {
                    unit.pos.y = h;
                }
                unit.stuck_ticks = 0;
                unit.has_avoid_targets = false;
                unit.momentum = Vec2::ZERO;
                unit.knockback = Vec2::ZERO;
                self.hot_units.set_knockback(idx, Vec2::ZERO);
                unit.stagger = 0.0;
                self.avoid_targets.remove(&(idx as u32));
            }
        }
    }

    /// 增量更新导航单元（体素破坏/搭建后的局部地形变化）。
    ///
    /// 仅当 `topology_changed` 为真（相邻单元可通行关系发生变化）时清空流场缓存并重算连通分量；
    /// 若只是浅坑等未改变通行关系的高度变化，既有流场路径仍可通过，可直接复用。
    pub fn patch_nav_cells(&mut self, updates: &[(i32, i32, Option<f32>)], topology_changed: bool) {
        if updates.is_empty() {
            return;
        }
        // 记录受影响区域（变化格 3×3 膨胀）内全部有向边的旧可通行性，用于精确判断
        // 哪些缓存流场依赖了失效边（包含变化格作为对角拐角参与的邻格对角边）。
        let mut old_edges: Vec<NavEdgeCheck> = Vec::new();
        if topology_changed {
            let mut region: Vec<(i32, i32)> = Vec::with_capacity(updates.len() * 9);
            for &(cx, cz, _) in updates {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        region.push((cx + dx, cz + dz));
                    }
                }
            }
            region.sort_unstable();
            region.dedup();
            old_edges.reserve(region.len() * 8);
            for &(ax, az) in &region {
                for &(dx, dz) in &NAV_EDGE_NEIGHBORS {
                    let from = (ax, az);
                    let to = (ax + dx, az + dz);
                    old_edges.push((from, to, self.nav_grid.can_step(from, to)));
                }
            }
        }
        let mut min_x = i32::MAX;
        let mut max_x = i32::MIN;
        let mut min_z = i32::MAX;
        let mut max_z = i32::MIN;
        for &(cx, cz, height) in updates {
            self.nav_grid.set_surface(cx, cz, height);
            min_x = min_x.min(cx);
            max_x = max_x.max(cx);
            min_z = min_z.min(cz);
            max_z = max_z.max(cz);
        }
        if topology_changed {
            self.invalidate_flow_prefetch();
            self.goal_cell_cache = None;
            let mut changed_edges: Vec<((i32, i32), (i32, i32))> = Vec::new();
            for &(a, b, old) in &old_edges {
                if old != self.nav_grid.can_step(a, b) {
                    changed_edges.push((a, b));
                }
            }
            self.reach = NavReach::new(&self.nav_grid);
            self.acquire_grid = AcquireGrid::from_nav_grid(&self.nav_grid);
            // 选择性失效：仅删除方向树使用了失效边的流场，未受影响的流场保持有效。
            // 新开通的边不会出现在旧方向树中：旧树路径仍然合法，只是可能非最优，
            // 需要按新拓扑产生最短路径时会在流场自然失效/重算后生效。
            self.flow_cache.retain(|_, field| {
                for &(a, b) in &changed_edges {
                    if flow_points_along_edge(field, a, b) || flow_points_along_edge(field, b, a) {
                        return false;
                    }
                }
                true
            });
        }
        self.spatial.clear();
        let cs = self.nav_grid.cell_size().max(1e-4);
        let origin = self.nav_grid.origin();
        let wx0 = origin.x + (min_x as f32 - 1.0) * cs;
        let wx1 = origin.x + (max_x as f32 + 2.0) * cs;
        let wz0 = origin.y + (min_z as f32 - 1.0) * cs;
        let wz1 = origin.y + (max_z as f32 + 2.0) * cs;
        let grid = &self.nav_grid;
        for idx in 0..self.units.len() {
            let unit = &mut self.units[idx];
            if !unit.alive {
                continue;
            }
            if unit.pos.x < wx0 || unit.pos.x > wx1 || unit.pos.z < wz0 || unit.pos.z > wz1 {
                continue;
            }
            let p = Vec2::new(unit.pos.x, unit.pos.z);
            if let Some(h) = grid.surface_height_at_world(p)
                && h.is_finite()
            {
                unit.pos.y = h;
            }
            unit.stuck_ticks = 0;
            unit.has_avoid_targets = false;
            unit.momentum = Vec2::ZERO;
            unit.knockback = Vec2::ZERO;
            self.hot_units.set_knockback(idx, Vec2::ZERO);
            unit.stagger = 0.0;
            self.avoid_targets.remove(&(idx as u32));
        }
    }

    /// 推进一个固定模拟步；`dt = 1 / config.tick_hz`。
    pub fn tick(&mut self, terrain: &dyn TerrainQuery) {
        let hz = self.config.tick_hz.max(1);
        let dt = 1.0 / hz as f32;
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let tick_index = self.tick_index;
        self.tick_index = self.tick_index.wrapping_add(1);
        self.flow_budget = FLOW_COMPUTE_BUDGET_PER_TICK;
        // LOD 配额随伤亡/增援周期性重平衡：释放伤亡小队名额并纳入运行时新单位。
        if tick_index > 0 && tick_index.is_multiple_of(LOD_REBALANCE_TICKS) {
            self.assign_simulation_lod();
        }

        let mut scratch = std::mem::take(&mut self.scratch_ids);
        self.sep_grid_valid = false;
        let profiling = self.stage_profiling;
        let mut clock = profiling.then(Instant::now);
        let mut stages = StageDurations::default();
        // 0. 分层 AI：阵营指挥官 → 战斗群 → 小队指令（错峰分帧）。
        self.update_hierarchy_ai(tick_index);
        // 1. 校正小队集火目标（无效/死亡/友军目标回到自动索敌）。
        self.validate_targets();
        // 指令更新后扫描流场候选并启动后台预取（staging 不影响模拟状态）。
        self.flow_prefetch_after_ai(tick_index);
        mark_stage(&mut clock, &mut stages.ai_ms);
        // 2. 重建粗粒度索敌索引并刷新到期的小队共享目标（O(N)）。
        self.rebuild_acquire_grid();
        self.refresh_squad_targets(terrain, tick_index, &mut scratch);
        mark_stage(&mut clock, &mut stages.acquire_ms);
        // 3. AI 决策与移动（不再增量维护碰撞空间哈希）。
        self.update_ai_and_movement(terrain, dt, tick_index, &mut scratch);
        self.flow_prefetch_after_movement(tick_index);
        mark_stage(&mut clock, &mut stages.movement_ms);
        // 4. 群体分离：使用稠密网格按无序对计算，不再依赖空间哈希。
        let mut sep_moved = false;
        if self.separation_active() {
            sep_moved = self.apply_separation(dt);
        }
        let post_sep_slack = if sep_moved {
            (SEP_MAX_SPEED + IMPACT_MAX_KNOCKBACK_SPEED) * dt + 1e-3
        } else {
            0.0
        };
        mark_stage(&mut clock, &mut stages.separation_ms);
        // 5. 结算近战/远程攻击（生成弹丸）。
        self.update_combat(terrain, dt, &mut scratch);
        mark_stage(&mut clock, &mut stages.combat_ms);
        // 6. 弹丸积分、碰撞与伤害结算：复用分离阶段网格，通过位移余量扩展单元查询范围，
        // 避免在弹丸存在时每 tick 按新位置整块重建扁平查询网格；未启用分离时退回空间哈希。
        self.sep_query_slack = 0.0;
        if !self.projectiles.is_empty() {
            if self.sep_grid_valid && !self.sep_units.is_empty() {
                self.sep_query_slack = post_sep_slack;
            } else {
                self.rebuild_spatial();
            }
            self.update_projectiles(terrain, dt, &mut scratch);
        }
        // 7. 火场生命周期与灼烧跳伤（独立于地形/导航，按真实 tick 推进）。
        self.update_fire(&mut scratch);
        self.sep_query_slack = 0.0;
        mark_stage(&mut clock, &mut stages.projectile_ms);
        if profiling {
            self.stage_samples.push(stages);
        }
        self.scratch_ids = scratch;
        #[cfg(debug_assertions)]
        self.debug_verify_hot_columns();
    }

    /// 在地面生成单个单位；`pos` 为世界 XZ。
    pub fn spawn_unit(&mut self, kind: UnitKind, team: TeamId, pos: Vec2) -> UnitId {
        self.spawn_unit_internal(kind, team, pos, None, Vec2::ZERO)
    }

    /// 按阵型生成一支小队；返回 SquadId。单位初始朝向 +Z。
    pub fn spawn_squad(
        &mut self,
        kind: UnitKind,
        team: TeamId,
        center: Vec2,
        count: usize,
        formation: Formation,
    ) -> SquadId {
        let stats = kind.default_stats();
        let spacing = stats.radius * 2.0 + 0.4;
        let (offsets, formation_radius) = formation_offsets(formation, count, spacing);
        let center = if center.is_finite() {
            center
        } else {
            Vec2::ZERO
        };
        let squad_id = SquadId(self.squads.len() as u32);
        self.squads.push(Squad {
            team,
            members: Vec::with_capacity(count),
            order: None,
            order_offset: Vec2::ZERO,
            reached_dest: false,
            formation,
            stance: Stance::Aggressive,
            formation_radius,
            radius: stats.radius,
            target: None,
            next_target_refresh: (squad_id.0 as u64) % SQUAD_ACQUIRE_STRIDE,
            initial_members: count as u32,
            morale: 1.0,
            routing: false,
            rout_target: center,
            rout_next_retarget: 0,
            last_damage_tick: 0,
            calm_ticks: 0,
            cleanup_target: None,
            cleanup_sweep: None,
            lod_stride: 1,
            manual_control: false,
        });
        for offset in offsets {
            let pos = center + offset;
            let id = self.spawn_unit_internal(kind, team, pos, Some(squad_id), offset);
            self.squads[squad_id.0 as usize].members.push(id);
        }
        squad_id
    }

    /// 对一组单位下达指令。
    ///
    /// 仅当某个小队的全部存活成员都被选中时才按整队下发指令（保留阵型与相对偏移并接管 AI）；
    /// 只选中小队部分成员时仅对选中单位下发单兵独立指令，不移动/打断同队其余成员。
    pub fn issue_order(&mut self, units: &[UnitId], order: Order) {
        let mut ids: Vec<UnitId> = Vec::new();
        for &uid in units {
            let Some(unit) = self.units.get(uid.0 as usize) else {
                continue;
            };
            if unit.alive {
                ids.push(uid);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return;
        }
        let mut squad_selected: BTreeMap<SquadId, Vec<UnitId>> = BTreeMap::new();
        let mut solo_ids: Vec<UnitId> = Vec::new();
        for uid in ids {
            if let Some(sid) = self.units[uid.0 as usize].squad {
                squad_selected.entry(sid).or_default().push(uid);
            } else {
                solo_ids.push(uid);
            }
        }
        let mut whole_squads: Vec<SquadId> = Vec::new();
        let mut individual_ids: Vec<UnitId> = Vec::new();
        for (sid, selected) in squad_selected {
            let alive_members = self.squads.get(sid.0 as usize).map_or(0, |sq| {
                sq.members
                    .iter()
                    .filter(|id| {
                        self.units
                            .get(id.0 as usize)
                            .is_some_and(|u| u.alive)
                    })
                    .count()
            });
            if alive_members > 0 && selected.len() == alive_members {
                whole_squads.push(sid);
            } else {
                individual_ids.extend(selected);
            }
        }
        individual_ids.sort_unstable();
        if !whole_squads.is_empty() {
            self.issue_squad_selection_orders(&whole_squads, &order, true);
        }
        for uid in individual_ids {
            self.apply_manual_unit_order(uid, &order);
        }
        for uid in solo_ids {
            self.apply_solo_order(uid, &order);
        }
    }

    /// 直接对整支小队下达指令；玩家指令会接管该小队，分层 AI 不再覆盖。
    pub fn issue_squad_order(&mut self, squad: SquadId, order: Order) {
        self.issue_squad_selection_orders(&[squad], &order, true);
    }

    /// 对一组小队下达同一指令：保留各小队当前相对站位作为目标偏移，
    /// 目标点仍是同一共享点（各小队仍共享同一流场目标单元）。
    pub fn issue_squad_group_order(&mut self, squads: &[SquadId], order: Order, manual: bool) {
        let mut ids = squads.to_vec();
        ids.sort_unstable();
        ids.dedup();
        self.issue_squad_selection_orders(&ids, &order, manual);
    }

    pub(crate) fn issue_squad_selection_orders(&mut self, squads: &[SquadId], order: &Order, manual: bool) {
        if squads.is_empty() {
            return;
        }
        // 计算各小队存活成员重心，再以其组重心为基准生成目标偏移。
        let mut centers: Vec<(SquadId, Vec2)> = Vec::with_capacity(squads.len());
        let mut sum = Vec2::ZERO;
        for &sid in squads {
            let Some(sq) = self.squads.get(sid.0 as usize) else {
                continue;
            };
            let mut c = Vec2::ZERO;
            let mut n = 0u32;
            for &mid in &sq.members {
                if let Some(u) = self.units.get(mid.0 as usize)
                    && u.alive
                {
                    c += Vec2::new(u.pos.x, u.pos.z);
                    n += 1;
                }
            }
            if n == 0 {
                continue;
            }
            c /= n as f32;
            centers.push((sid, c));
            sum += c;
        }
        if centers.is_empty() {
            return;
        }
        let single = centers.len() == 1;
        let group_center = sum / centers.len() as f32;
        for (sid, center) in centers {
            let offset = if single {
                Vec2::ZERO
            } else {
                center - group_center
            };
            self.apply_squad_order_with_offset(sid, order, offset);
            if manual {
                if let Some(sq) = self.squads.get_mut(sid.0 as usize) {
                    sq.manual_control = true;
                }
                self.clear_unit_overrides_for_squad_order(sid, order);
            }
        }
    }

    /// 整队玩家指令下发后清理对应成员的单兵覆盖：
    /// 行动指令清除单兵指令与姿态覆盖；姿态指令仅清除姿态覆盖并保留单兵行动指令；
    /// 阵型指令不影响单兵指令（单兵无独立队形）。
    fn clear_unit_overrides_for_squad_order(&mut self, squad: SquadId, order: &Order) {
        let Some(sq) = self.squads.get(squad.0 as usize) else {
            return;
        };
        let members = sq.members.clone();
        let clear_order = !matches!(order, Order::SetStance(_) | Order::SetFormation(_));
        let clear_stance = !matches!(order, Order::SetFormation(_));
        for uid in members {
            let Some(u) = self.units.get_mut(uid.0 as usize) else {
                continue;
            };
            if clear_order && u.manual_order {
                u.manual_order = false;
                u.order = None;
                u.charge_arrived = false;
            }
            if clear_stance {
                u.manual_stance = None;
            }
        }
    }

    /// 清除某小队全部成员的单兵独立控制，使其重新完全遵循小队指令（交还 AI 时使用）。
    pub(crate) fn clear_squad_manual_overrides(&mut self, squad: SquadId) {
        let Some(sq) = self.squads.get(squad.0 as usize) else {
            return;
        };
        let members = sq.members.clone();
        for uid in members {
            let idx = uid.0 as usize;
            let Some(u) = self.units.get_mut(idx) else {
                continue;
            };
            u.manual_order = false;
            u.order = None;
            u.manual_stance = None;
            u.charge_arrived = false;
            self.reset_skirmish_state(idx);
        }
    }

    pub fn squad_of(&self, unit: UnitId) -> Option<SquadId> {
        let u = self.units.get(unit.0 as usize)?;
        if !u.alive {
            return None;
        }
        u.squad
    }

    /// 索引与统计一致性自检（FR-TOOL-03 浸泡测试）：返回发现的问题列表，空表示通过。
    pub fn check_invariants(&self) -> Vec<String> {
        const MAX_ERRORS: usize = 64;
        let mut errors = Vec::new();
        let mut alive_units = 0usize;
        let mut team_alive: BTreeMap<TeamId, usize> = BTreeMap::new();
        for (idx, u) in self.units.iter().enumerate() {
            if !u.alive {
                continue;
            }
            alive_units += 1;
            *team_alive.entry(u.team).or_insert(0) += 1;
            if (!(u.pos.x.is_finite() && u.pos.y.is_finite() && u.pos.z.is_finite())
                || !u.yaw.is_finite())
                && errors.len() < MAX_ERRORS
            {
                errors.push(format!("单位 {idx} 状态非有限值: pos={:?} yaw={}", u.pos, u.yaw));
            }
            if (!(u.momentum.x.is_finite() && u.momentum.y.is_finite())
                || !(u.knockback.x.is_finite() && u.knockback.y.is_finite())
                || !u.stagger.is_finite()
                || !u.impact_cooldown.is_finite()
                || !self.rose_knight_state(idx).is_none_or(|s| {
                    s.spin_timer.is_finite()
                        && s.spin_cooldown.is_finite()
                        && s.heavy_cooldown.is_finite()
                })
                || !u.windup_timer.is_finite()
                || !u.windup_total.is_finite())
                && errors.len() < MAX_ERRORS
            {
                errors.push(format!(
                    "单位 {idx} 动量状态非有限值: p={:?} kb={:?} stagger={} cd={}",
                    u.momentum, u.knockback, u.stagger, u.impact_cooldown
                ));
            }
        }
        if alive_units != self.alive_unit_count && errors.len() < MAX_ERRORS {
            errors.push(format!(
                "alive_unit_count 不一致: 字段 {} vs 实际 {}",
                self.alive_unit_count, alive_units
            ));
        }
        for (&team, stats) in &self.teams {
            let actual = team_alive.get(&team).copied().unwrap_or(0);
            if stats.alive != actual && errors.len() < MAX_ERRORS {
                errors.push(format!(
                    "阵营 {:?} 存活统计不一致: 字段 {} vs 实际 {}",
                    team, stats.alive, actual
                ));
            }
            if stats.alive + stats.casualties != stats.initial && errors.len() < MAX_ERRORS {
                errors.push(format!(
                    "阵营 {:?} 初始/存活/伤亡不守恒: {} != {} + {}",
                    team, stats.initial, stats.alive, stats.casualties
                ));
            }
        }
        for (team, &actual) in &team_alive {
            if !self.teams.contains_key(team) && errors.len() < MAX_ERRORS {
                errors.push(format!("未知阵营 {:?} 仍有 {actual} 个存活单位", team));
            }
        }
        // 先按小队成员表建立归属映射，避免逐单位线性扫描成员表。
        let mut member_owner: Vec<Option<u32>> = vec![None; self.units.len()];
        let mut seen_members = vec![false; self.units.len()];
        for (si, sq) in self.squads.iter().enumerate() {
            for &mid in &sq.members {
                let idx = mid.0 as usize;
                if idx >= self.units.len() {
                    if errors.len() < MAX_ERRORS {
                        errors.push(format!("小队 {si} 引用越界单位 {mid:?}"));
                    }
                    continue;
                }
                if seen_members[idx] && errors.len() < MAX_ERRORS {
                    errors.push(format!("单位 {idx} 被多个小队重复引用"));
                }
                seen_members[idx] = true;
                member_owner[idx] = Some(si as u32);
                let unit = &self.units[idx];
                if unit.alive
                    && unit.squad != Some(SquadId(si as u32))
                    && errors.len() < MAX_ERRORS
                {
                    errors.push(format!("单位 {idx} 小队归属与小队 {si} 成员表不一致"));
                }
                if unit.alive && unit.team != sq.team && errors.len() < MAX_ERRORS {
                    errors.push(format!("小队 {si} 成员 {idx} 阵营不一致"));
                }
            }
        }
        for (idx, u) in self.units.iter().enumerate() {
            if u.alive && let Some(sid) = u.squad {
                let matches = member_owner[idx] == Some(sid.0)
                    && self
                        .squads
                        .get(sid.0 as usize)
                        .is_some_and(|sq| sq.team == u.team);
                if !matches && errors.len() < MAX_ERRORS {
                    errors.push(format!("单位 {idx} 小队引用 {sid:?} 与成员表不一致"));
                }
            }
        }
        for (pi, p) in self.projectiles.iter().enumerate() {
            if !p.alive {
                continue;
            }
            if (!(p.pos.x.is_finite() && p.pos.y.is_finite() && p.pos.z.is_finite())
                || !(p.velocity.x.is_finite()
                    && p.velocity.y.is_finite()
                    && p.velocity.z.is_finite()))
                && errors.len() < MAX_ERRORS
            {
                errors.push(format!("投射物 {pi} 状态非有限值"));
            }
        }
        if errors.len() >= MAX_ERRORS {
            errors.push("…（更多不一致项已省略）".into());
        }
        for (gi, g) in self.battle_groups.iter().enumerate() {
            if !(g.objective.x.is_finite() && g.objective.y.is_finite())
                && errors.len() < MAX_ERRORS
            {
                errors.push(format!("战斗群 {gi} 目标点非有限值"));
            }
            for &sid in &g.squads {
                match self.squads.get(sid.0 as usize) {
                    Some(sq) if sq.team == g.team => {}
                    Some(_) => {
                        if errors.len() < MAX_ERRORS {
                            errors.push(format!("战斗群 {gi} 引用阵营不一致的小队 {sid}"));
                        }
                    }
                    None => {
                        if errors.len() < MAX_ERRORS {
                            errors.push(format!("战斗群 {gi} 引用不存在的小队 {sid}"));
                        }
                    }
                }
            }
        }
        errors
    }

    // -----------------------------------------------------------------------
    // 生成与指令内部实现
    // -----------------------------------------------------------------------

    pub(crate) fn spawn_unit_internal(
        &mut self,
        kind: UnitKind,
        team: TeamId,
        pos: Vec2,
        squad: Option<SquadId>,
        slot_offset: Vec2,
    ) -> UnitId {
        let stats = kind.default_stats();
        let (pos, y) = self.resolve_spawn_position(pos);
        let id = UnitId(self.units.len() as u32);
        let rng = derive_unit_rng(self.seed, id.0, kind);
        let spawn_pos = Vec3::new(pos.x, y, pos.y);
        self.units.push(Unit {
            team,
            kind,
            pos: spawn_pos,
            yaw: 0.0,
            hp: stats.max_hp,
            state: UnitState::Idle,
            alive: true,
            squad,
            slot_offset,
            order: None,
            stance: Stance::Aggressive,
            target: None,
            attack_cooldown: 0.0,
            attack_phase: AttackPhase::Idle,
            windup_timer: 0.0,
            windup_total: 0.0,
            windup_target: None,
            windup_impact_seq: 0,
            impact_seq: 0,
            charge: 0.0,
            lod_stride: 1,
            lod_phase: 0,
            momentum: Vec2::ZERO,
            knockback: Vec2::ZERO,
            stagger: 0.0,
            impact_cooldown: 0.0,
            rng,
            stuck_ticks: 0,
            manual_order: false,
            manual_stance: None,
            manual_tracked: false,
            charge_arrived: false,
            has_avoid_targets: false,
        });
        self.hot_units.push(
            Vec2::new(spawn_pos.x, spawn_pos.z),
            team,
            true,
            stats.radius.max(0.0),
        );
        self.init_unit_capabilities(kind, id, pos);
        self.alive_unit_count += 1;
        if squad.is_none() {
            self.solo_units.push(id.0);
        }
        let entry = self.teams.entry(team).or_default();
        entry.initial += 1;
        entry.alive += 1;
        id
    }

    /// 将行动类指令的目标点夹到地图内部，避免玩家/场景给出界外目标导致单位贴边滑步。
    fn clamp_order_to_map(&self, order: &Order) -> Order {
        match order {
            Order::Move { target } => Order::Move {
                target: self.clamp_to_map(*target),
            },
            Order::AttackMove { target } => Order::AttackMove {
                target: self.clamp_to_map(*target),
            },
            Order::Charge { target } => Order::Charge {
                target: self.clamp_to_map(*target),
            },
            Order::Retreat { target } => Order::Retreat {
                target: self.clamp_to_map(*target),
            },
            other => *other,
        }
    }

    pub(crate) fn apply_squad_order_with_offset(&mut self, squad: SquadId, order: &Order, order_offset: Vec2) {
        let Some(idx) = self.squads.get(squad.0 as usize).map(|_| squad.0 as usize) else {
            return;
        };
        let order = self.clamp_order_to_map(order);
        match &order {
            Order::Move { .. } | Order::AttackMove { .. } | Order::Charge { .. } | Order::Retreat { .. } => {
                self.squads[idx].order_offset = if order_offset.is_finite() {
                    order_offset
                } else {
                    Vec2::ZERO
                };
                self.squads[idx].reached_dest = false;
            }
            Order::Hold | Order::Stop => {
                self.squads[idx].order_offset = Vec2::ZERO;
                self.squads[idx].reached_dest = false;
            }
            Order::AttackTarget { .. } | Order::SetFormation(_) | Order::SetStance(_) => {}
        }
        // 玩家/上级的行动类指令可接管正在溃逃的小队，并恢复基础士气避免立刻再度溃散；
        // 仅切换姿态/阵型不应廉价打断溃逃。
        let takes_control = !matches!(order, Order::SetStance(_) | Order::SetFormation(_));
        if takes_control
            && let Some(sq) = self.squads.get_mut(idx)
            && sq.routing
        {
            sq.routing = false;
            sq.calm_ticks = 0;
            if sq.morale < MORALE_RALLY_VALUE {
                sq.morale = MORALE_RALLY_VALUE;
            }
        }
        // 新指令重置弓骑兵骑射状态（风筝锚点/威胁缓存），避免沿用旧路线继续后撤。
        let member_ids = self.squads[idx].members.clone();
        for uid in member_ids {
            let member_idx = uid.0 as usize;
            if self.units.get(member_idx).is_some_and(|u| u.alive) {
                self.reset_skirmish_state(member_idx);
            }
        }
        match &order {
            Order::SetStance(stance) => {
                self.squads[idx].stance = *stance;
                self.reset_squad_target(idx);
            }
            Order::SetFormation(formation) => {
                self.squads[idx].formation = *formation;
                let radius = self.squads[idx].radius;
                let spacing = radius * 2.0 + 0.4;
                let alive_members: Vec<UnitId> = self.squads[idx]
                    .members
                    .iter()
                    .copied()
                    .filter(|id| {
                        self.units
                            .get(id.0 as usize)
                            .map(|u| u.alive)
                            .unwrap_or(false)
                    })
                    .collect();
                let (offsets, formation_radius) =
                    formation_offsets(*formation, alive_members.len(), spacing);
                for (uid, offset) in alive_members.into_iter().zip(offsets) {
                    if let Some(u) = self.units.get_mut(uid.0 as usize) {
                        u.slot_offset = offset;
                    }
                }
                self.squads[idx].formation_radius = formation_radius;
            }
            Order::Stop => {
                // 停止后原地待命（可原地反击），直到新指令；不自动追击。
                self.squads[idx].order = Some(Order::Stop);
                self.reset_squad_target(idx);
                let members = self.squads[idx].members.clone();
                for uid in members {
                    let member_idx = uid.0 as usize;
                    let cleared = {
                        let Some(u) = self.units.get_mut(member_idx) else {
                            continue;
                        };
                        if u.alive {
                            u.target = None;
                            u.state = UnitState::Idle;
                            u.stuck_ticks = 0;
                            u.charge_arrived = false;
                            true
                        } else {
                            false
                        }
                    };
                    if cleared {
                        self.clear_avoid_targets(member_idx);
                    }
                }
            }
            Order::Hold => {
                self.squads[idx].order = Some(Order::Hold);
                self.reset_squad_target(idx);
                let members = self.squads[idx].members.clone();
                for uid in members {
                    let member_idx = uid.0 as usize;
                    let cleared = {
                        let Some(u) = self.units.get_mut(member_idx) else {
                            continue;
                        };
                        if u.alive {
                            u.target = None;
                            u.state = UnitState::Idle;
                            u.stuck_ticks = 0;
                            u.charge_arrived = false;
                            true
                        } else {
                            false
                        }
                    };
                    if cleared {
                        self.clear_avoid_targets(member_idx);
                    }
                }
            }
            other => {
                self.squads[idx].order = Some(*other);
                self.reset_squad_target(idx);
                let members = self.squads[idx].members.clone();
                for uid in members {
                    let member_idx = uid.0 as usize;
                    let cleared = {
                        let Some(u) = self.units.get_mut(member_idx) else {
                            continue;
                        };
                        u.target = None;
                        u.stuck_ticks = 0;
                        u.charge_arrived = false;
                        true
                    };
                    if cleared {
                        self.clear_avoid_targets(member_idx);
                    }
                }
            }
        }
    }

    pub(crate) fn reset_squad_target(&mut self, idx: usize) {
        let Some(squad) = self.squads.get_mut(idx) else {
            return;
        };
        squad.target = None;
        squad.cleanup_target = None;
        squad.cleanup_sweep = None;
        squad.next_target_refresh = self.tick_index;
    }

    pub(crate) fn apply_solo_order(&mut self, uid: UnitId, order: &Order) {
        let order = self.clamp_order_to_map(order);
        let idx = uid.0 as usize;
        if !self.units.get(idx).is_some_and(|u| u.alive) {
            return;
        }
        self.reset_skirmish_state(idx);
        let mut clear_avoid = false;
        {
            let Some(unit) = self.units.get_mut(idx) else {
                return;
            };
            match &order {
                Order::SetStance(stance) => unit.stance = *stance,
                Order::SetFormation(_) => {}
                Order::Stop => {
                    unit.order = Some(Order::Stop);
                    unit.target = None;
                    unit.state = UnitState::Idle;
                    unit.stuck_ticks = 0;
                    unit.charge_arrived = false;
                    clear_avoid = true;
                }
                Order::Hold => {
                    unit.order = Some(Order::Hold);
                    unit.target = None;
                    unit.state = UnitState::Idle;
                    unit.stuck_ticks = 0;
                    unit.charge_arrived = false;
                    clear_avoid = true;
                }
                other => {
                    unit.order = Some(*other);
                    unit.target = None;
                    unit.stuck_ticks = 0;
                    unit.charge_arrived = false;
                    clear_avoid = true;
                }
            }
        }
        if clear_avoid {
            self.clear_avoid_targets(idx);
        }
    }

    /// 对小队中的单个/部分选中成员下发独立指令，不影响同队其余成员与 AI 控制。
    pub(crate) fn apply_manual_unit_order(&mut self, uid: UnitId, order: &Order) {
        let order = self.clamp_order_to_map(order);
        let idx = uid.0 as usize;
        if !self.units.get(idx).is_some_and(|u| u.alive) {
            return;
        }
        self.reset_skirmish_state(idx);
        let mut register = false;
        {
            let Some(unit) = self.units.get_mut(idx) else {
                return;
            };
            match &order {
                Order::SetStance(stance) => {
                    unit.manual_stance = Some(*stance);
                    unit.stance = *stance;
                    return;
                }
                Order::SetFormation(_) => {
                    // 单兵没有独立阵型：忽略，避免无意改动整队阵型或移动其他成员。
                    return;
                }
                Order::Stop | Order::Hold => {
                    unit.manual_order = true;
                    unit.order = Some(order);
                    unit.target = None;
                    unit.state = UnitState::Idle;
                    unit.stuck_ticks = 0;
                    unit.charge_arrived = false;
                }
                other => {
                    unit.manual_order = true;
                    unit.order = Some(*other);
                    unit.target = None;
                    unit.state = UnitState::Idle;
                    unit.stuck_ticks = 0;
                    unit.charge_arrived = false;
                }
            }
            if !unit.manual_tracked {
                unit.manual_tracked = true;
                register = true;
            }
        }
        // 能走到这里说明是 Stop/Hold/行动类指令：清理避让目标。
        self.clear_avoid_targets(idx);
        if register {
            self.solo_units.push(uid.0);
        }
    }

    pub(crate) fn validate_targets(&mut self) {
        for idx in 0..self.squads.len() {
            let invalid = match &self.squads[idx].order {
                Some(Order::AttackTarget { target }) => {
                    !is_valid_enemy_target(&self.units, self.squads[idx].team, *target)
                }
                _ => false,
            };
            if invalid {
                self.squads[idx].order = None;
            }
        }
        for i in 0..self.solo_units.len() {
            let idx = self.solo_units[i] as usize;
            let Some(u) = self.units.get(idx) else {
                continue;
            };
            if !u.alive {
                continue;
            }
            let team = u.team;
            let invalid = match &u.order {
                Some(Order::AttackTarget { target }) => {
                    !is_valid_enemy_target(&self.units, team, *target)
                }
                _ => false,
            };
            if invalid {
                self.units[idx].order = None;
            }
        }
    }

    // -----------------------------------------------------------------------
    // 空间哈希、流场与地形约束移动
    // -----------------------------------------------------------------------
}
