use super::super::*;
use crate::tuning::*;
use crate::util::*;

/// 汇总附近敌人的最近距离与远离合力方向（用于溃逃选向）。
pub(crate) fn nearby_enemies_summary(
    units: &[Unit],
    hot_pos: &[Vec3],
    candidates: &[u32],
    team: TeamId,
    pos: Vec2,
) -> (Option<(UnitId, f32)>, Vec2) {
    let mut best: Option<(f32, u32)> = None;
    let mut repulse = Vec2::ZERO;
    for &uid in candidates {
        let Some(u) = units.get(uid as usize) else {
            continue;
        };
        let upos = hot_pos[uid as usize];
        if !u.alive || u.team == team || !upos.is_finite() {
            continue;
        }
        let dx = pos.x - upos.x;
        let dz = pos.y - upos.z;
        let d2 = dx * dx + dz * dz;
        if !d2.is_finite() {
            continue;
        }
        let better = match best {
            None => true,
            Some((bd, bid)) => d2 < bd || (d2 == bd && uid < bid),
        };
        if better {
            best = Some((d2, uid));
        }
        let dist = d2.sqrt();
        if dist > 1e-4 {
            repulse += Vec2::new(dx / dist, dz / dist) / (dist + 1.0);
        }
    }
    let nearest = best.map(|(d2, uid)| (UnitId(uid), d2.sqrt()));
    (nearest, repulse)
}

impl SimWorld {
    /// 清理小队成员的当前目标（进入溃逃/重整时调用）。
    pub(crate) fn clear_squad_member_targets(&mut self, sid: usize) {
        let Some(sq) = self.squads.get(sid) else {
            return;
        };
        let members = sq.members.clone();
        for uid in members {
            if let Some(u) = self.units.get_mut(uid.0 as usize) {
                u.target = None;
            }
        }
    }

    /// 小队从溃逃中重整：恢复士气并重新开始索敌。
    pub(crate) fn rally_squad(&mut self, sid: usize) {
        let members = {
            let Some(sq) = self.squads.get_mut(sid) else {
                return;
            };
            sq.routing = false;
            sq.calm_ticks = 0;
            sq.morale = sq.morale.max(MORALE_RALLY_VALUE);
            sq.target = None;
            sq.cleanup_target = None;
            sq.cleanup_sweep = None;
            sq.next_target_refresh = self.tick_index;
            sq.members.clone()
        };
        for uid in members {
            let idx = uid.0 as usize;
            let cleared = {
                let Some(u) = self.units.get_mut(idx) else {
                    continue;
                };
                if u.alive {
                    u.target = None;
                    u.stuck_ticks = 0;
                    true
                } else {
                    false
                }
            };
            if cleared {
                self.clear_avoid_targets(idx);
            }
        }
    }

    /// 将坐标夹到导航地图内部（留 2m 边距），用于溃逃目标。
    #[inline]
    pub(crate) fn clamp_to_map(&self, p: Vec2) -> Vec2 {
        self.clamp_to_map_with_margin(p, 2.0)
    }

    /// 将点夹到地图内，按 `margin` 内缩（用于指令目标 2m 安全边距 / 阵型槽位按单位半径夹紧）。
    #[inline]
    pub(crate) fn clamp_to_map_with_margin(&self, p: Vec2, margin: f32) -> Vec2 {
        if !p.is_finite() {
            return p;
        }
        let cell = self.nav_grid.cell_size();
        let w = self.nav_grid.width() as f32 * cell;
        let d = self.nav_grid.depth() as f32 * cell;
        if !cell.is_finite()
            || cell <= 0.0
            || !w.is_finite()
            || !d.is_finite()
            || w <= 0.0
            || d <= 0.0
        {
            return p;
        }
        let o = self.nav_grid.origin();
        let margin = margin.max(0.0);
        let mx = (w * 0.5).min(margin);
        let mz = (d * 0.5).min(margin);
        Vec2::new(
            p.x.clamp(o.x + mx, o.x + w - mx),
            p.y.clamp(o.y + mz, o.y + d - mz),
        )
    }

    /// 更新各小队的士气崩溃/溃逃/重整状态（每 tick 在共享索敌前执行）。
    pub(crate) fn update_squad_rout(&mut self, tick_index: u64, scratch: &mut Vec<u32>) {
        let squad_total = self.squads.len();
        for sid in 0..squad_total {
            let leader_idx = {
                let Some(sq) = self.squads.get(sid) else {
                    continue;
                };
                sq.members.iter().copied().find_map(|id| {
                    self.units
                        .get(id.0 as usize)
                        .filter(|u| u.alive && !u.manual_order)
                        .map(|_| id.0 as usize)
                })
            };
            let Some(leader_idx) = leader_idx else {
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.target = None;
                    sq.cleanup_target = None;
                    sq.cleanup_sweep = None;
                    sq.routing = false;
                    sq.calm_ticks = 0;
                }
                continue;
            };
            let (team, leader_pos, stats) = {
                let u = &self.units[leader_idx];
                (u.team, self.hot_units.pos[leader_idx], u.stats())
            };
            let leader_pos2 = Vec2::new(leader_pos.x, leader_pos.z);
            let (routing, due, initial, morale) = {
                let sq = &self.squads[sid];
                (
                    sq.routing,
                    tick_index >= sq.next_target_refresh,
                    sq.initial_members,
                    sq.morale,
                )
            };

            if routing {
                if !due {
                    continue;
                }
                // 只在局部威胁范围内统计敌人：避免每支溃逃小队全局扫描 10 万级敌群。
                let scan_radius = stats.vision_range.max(24.0) * 1.5;
                self.acquire_grid
                    .collect_enemies(team, leader_pos2, scan_radius, scratch);
                let (nearest, repulse) =
                    nearby_enemies_summary(&self.units, &self.hot_units.pos, scratch, team, leader_pos2);
                let (retarget_due, last_damage) = {
                    let sq = &self.squads[sid];
                    (tick_index >= sq.rout_next_retarget, sq.last_damage_tick)
                };
                let since_damage = tick_index.saturating_sub(last_damage);
                let next_calm = if since_damage >= u64::from(ROUT_CALM_TICKS) {
                    ROUT_CALM_TICKS
                } else {
                    0
                };
                if retarget_due {
                    if let Some(sq) = self.squads.get_mut(sid) {
                        sq.rout_next_retarget = tick_index.saturating_add(ROUT_RETARGET_TICKS);
                    }
                    // 远离附近敌群的整体合力方向（被包围时退化为远离最近敌人）。
                    let flee_dir = if repulse.length_squared() > 0.04 {
                        Some(repulse.normalize())
                    } else {
                        nearest.and_then(|(enemy_id, _)| {
                            let epos = self.hot_units.pos[enemy_id.0 as usize];
                            let d = leader_pos2 - Vec2::new(epos.x, epos.z);
                            let len = d.length();
                            (len.is_finite() && len > 1e-4).then(|| d / len)
                        })
                    };
                    if let Some(dir) = flee_dir {
                        let existing = self.squads[sid].rout_target;
                        let to_target = existing - leader_pos2;
                        let target_len = to_target.length();
                        // 滞回：新方向与当前撤离方向大角度冲突时保留原方向，避免敌群中折返；
                        // 但若原目标正朝向最近敌人（威胁换侧/被包围），立即改向。
                        let toward_nearest = nearest
                            .map(|(enemy_id, _)| {
                                let epos = self.hot_units.pos[enemy_id.0 as usize];
                                let to_enemy = Vec2::new(epos.x, epos.z) - leader_pos2;
                                to_target.dot(to_enemy) > 0.0
                            })
                            .unwrap_or(false);
                        let keep_direction = target_len > 4.0
                            && to_target.dot(dir) < 0.2 * target_len
                            && !toward_nearest;
                        if !keep_direction {
                            let target = self.clamp_to_map(leader_pos2 + dir * ROUT_FLEE_DISTANCE);
                            if let Some(sq) = self.squads.get_mut(sid) {
                                sq.rout_target = target;
                            }
                        }
                    }
                }
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.calm_ticks = next_calm;
                    sq.next_target_refresh = tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);
                }
                if next_calm >= ROUT_CALM_TICKS {
                    self.rally_squad(sid);
                }
                continue;
            }

            if initial >= MIN_ROUT_SQUAD_SIZE && morale <= MORALE_ROUT_THRESHOLD {
                // 士气崩溃：向远离附近敌群的方向撤离，不再执行进攻指令。
                let scan_radius = stats.vision_range.max(24.0) * 1.5;
                self.acquire_grid
                    .collect_enemies(team, leader_pos2, scan_radius, scratch);
                let (nearest, repulse) =
                    nearby_enemies_summary(&self.units, &self.hot_units.pos, scratch, team, leader_pos2);
                let flee_dir = if repulse.length_squared() > 0.04 {
                    Some(repulse.normalize())
                } else {
                    nearest.and_then(|(enemy_id, _)| {
                        let epos = self.hot_units.pos[enemy_id.0 as usize];
                        let d = leader_pos2 - Vec2::new(epos.x, epos.z);
                        let len = d.length();
                        (len.is_finite() && len > 1e-4).then(|| d / len)
                    })
                };
                let rout_target = match flee_dir {
                    Some(dir) => self.clamp_to_map(leader_pos2 + dir * ROUT_FLEE_DISTANCE),
                    None => leader_pos2,
                };
                self.clear_squad_member_targets(sid);
                if let Some(sq) = self.squads.get_mut(sid) {
                    sq.routing = true;
                    sq.rout_target = rout_target;
                    sq.rout_next_retarget = tick_index.saturating_add(ROUT_RETARGET_TICKS);
                    sq.calm_ticks = 0;
                    sq.target = None;
                    sq.cleanup_target = None;
                    sq.cleanup_sweep = None;
                    sq.next_target_refresh = tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);
                }
            }
        }
    }

    /// 刷新到期或失效的小队共享目标（每 tick 在单位决策前执行一次）。
    pub(crate) fn refresh_squad_targets(
        &mut self,
        terrain: &dyn TerrainQuery,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) {
        self.update_squad_rout(tick_index, scratch);
        let squad_total = self.squads.len();
        for sid in 0..squad_total {
            let stance = self.squads[sid].stance;
            if stance == Stance::HoldFire {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            }
            if self.squads[sid].routing {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            }
            let leader = self.squads[sid].members.iter().copied().find(|id| {
                self.units
                    .get(id.0 as usize)
                    .map(|u| u.alive && !u.manual_order)
                    .unwrap_or(false)
            });
            let Some(leader_id) = leader else {
                self.squads[sid].target = None;
                self.squads[sid].cleanup_target = None;
                self.squads[sid].cleanup_sweep = None;
                continue;
            };
            let leader_idx = leader_id.0 as usize;
            let stats = self.units[leader_idx].stats();
            let (leader_team, leader_pos2) = {
                let u = &self.units[leader_idx];
                let pos = self.hot_units.pos[leader_idx];
                (u.team, Vec2::new(pos.x, pos.z))
            };
            let order = self.squads[sid].order;
            let order_offset = self.squads[sid].order_offset;
            // 玩家接管的小队只执行常规攻击移动（视野内索敌），不套用 AI 的清剿/向地图中心集结，
            // 否则到达点击区域后会自行离开目标点（不同兵种速度不同时表现为部分编队跑偏）。
            let manual_control = self.squads[sid].manual_control;
            let attack_move_dest = match &order {
                Some(Order::AttackMove { target }) => Some(*target),
                _ => None,
            };
            let is_charge = matches!(order, Some(Order::Charge { .. }));
            let radius = if is_charge {
                stats.vision_range
            } else {
                auto_acquire_radius(stats, stance)
            };
            let due = tick_index >= self.squads[sid].next_target_refresh;
            let cached = self.squads[sid].target;
            let cached_ok = match cached {
                Some(t) => self.quick_target_usable(leader_idx, t, radius, tick_index),
                None => false,
            };
            if !due {
                if cached.is_some() && !cached_ok {
                    // 目标失效/超视野/被避开：清空并尽快重索（最多 3 tick 错峰延迟）。
                    self.squads[sid].target = None;
                    let stagger = sid as u64 % 4;
                    self.squads[sid].next_target_refresh = tick_index.saturating_add(stagger);
                }
                continue;
            }
            let cur = if cached_ok { cached } else { None };
            let target =
                self.acquire_for_origin(leader_idx, cur, radius, terrain, tick_index, scratch);
            self.squads[sid].target = target;
            self.squads[sid].next_target_refresh = tick_index.saturating_add(SQUAD_ACQUIRE_STRIDE);

            // 到达攻击移动目标点后若常规视野内没有敌人，转为清剿：
            // 1) 附近存在导航可达敌人（忽略 LOS）时直接追近；
            // 2) 附近无可达敌人且视野内也没有被墙隔开的敌人时，向地图中心集结，
            //    让双方残兵重新接触，避免远距离追逐移动目标导致永久僵持；
            // 3) 视野内存在被墙/断崖隔开的敌人时保持原驻守语义。
            let leader_slot = self.unit_slot_offsets[leader_idx];
            let leader_anchor = leader_pos2 - order_offset - leader_slot;
            let near_dest = attack_move_dest
                .is_some_and(|dest| (leader_anchor - dest).length() <= DIRECT_NEAR + 1.0);
            if near_dest {
                self.squads[sid].reached_dest = true;
            }
            let prior_sweep = self.squads[sid].cleanup_sweep;
            let mut cleanup = None;
            // 一旦进入清剿集结状态就保留集结点，直到新指令/溃逃/姿态切换，
            // 避免击杀目标后因远离原 dest 又折返、到达后再往中心跑的往复。
            let mut sweep = if manual_control { None } else { prior_sweep };
            if attack_move_dest.is_none() || stance != Stance::Aggressive {
                sweep = None;
            }
            if !manual_control
                && target.is_none()
                && stance == Stance::Aggressive
                && attack_move_dest.is_some()
            {
                let prev_cleanup = self.squads[sid].cleanup_target;
                let existing = prev_cleanup.filter(|&t| {
                    is_valid_enemy_target(&self.units, leader_team, t)
                        && !avoid_unreachable(
                            self.avoid_targets_for(leader_idx),
                            t,
                            tick_index,
                        )
                        && {
                            let cpos3 = self.hot_units.pos[t.0 as usize];
                            let cpos = Vec2::new(cpos3.x, cpos3.z);
                            (cpos - leader_pos2).length() <= CLEANUP_LEASH_RADIUS
                        }
                });
                if existing.is_some() {
                    cleanup = existing;
                } else {
                    // 用小队目标中心判定到达（成员槽位可能因伤亡/位移偏离自身槽位）。
                    let was_sweeping = prior_sweep.is_some();
                    if near_dest || was_sweeping {
                        let avoid = self.avoid_targets_for(leader_idx);
                        let exclude_until = tick_index.saturating_add(LOS_AVOID_TICKS);
                        if let Some(leader_cell) = self.nav_grid.world_to_cell(leader_pos2) {
                            let nav = &self.nav_grid;
                            let reach = &self.reach;
                            cleanup = self
                                .acquire_grid
                                .nearest_enemy(
                                    leader_team,
                                    leader_pos2,
                                    CLEANUP_ENGAGE_RADIUS,
                                    Some((avoid, exclude_until)),
                                    |_, p| {
                                        nav.world_to_cell(p)
                                            .map(|cell| reach.same_component(leader_cell, cell))
                                            .unwrap_or(false)
                                    },
                                )
                                .map(|(id, _)| UnitId(id));
                        }
                        if cleanup.is_none() {
                            let auto_radius = auto_acquire_radius(stats, stance);
                            self.acquire_grid.collect_enemies(
                                leader_team,
                                leader_pos2,
                                auto_radius,
                                scratch,
                            );
                            let has_close_blocked = scratch.iter().any(|&uid| {
                                self.units
                                    .get(uid as usize)
                                    .map(|u| u.alive && u.team != leader_team)
                                    .unwrap_or(false)
                            });
                            if !has_close_blocked {
                                sweep = Some(self.map_center());
                            }
                        }
                    }
                }
            }
            self.squads[sid].cleanup_target = cleanup;
            self.squads[sid].cleanup_sweep = sweep;
        }
    }

    /// 导航地图中心点（清剿集结点）。
    #[inline]
    pub(crate) fn map_center(&self) -> Vec2 {
        let cell = self.nav_grid.cell_size();
        let w = self.nav_grid.width() as f32 * cell;
        let d = self.nav_grid.depth() as f32 * cell;
        if !cell.is_finite()
            || cell <= 0.0
            || !w.is_finite()
            || !d.is_finite()
            || w <= 0.0
            || d <= 0.0
        {
            return Vec2::ZERO;
        }
        let o = self.nav_grid.origin();
        self.clamp_to_map(Vec2::new(o.x + w * 0.5, o.y + d * 0.5))
    }

    /// 小队当前的清剿集结点（无则返回 None）。
    #[inline]
    pub(crate) fn cleanup_sweep_for(&self, idx: usize) -> Option<Vec2> {
        let u = self.units.get(idx)?;
        if !u.alive || u.manual_order {
            return None;
        }
        let sid = u.squad?;
        let sq = self.squads.get(sid.0 as usize)?;
        if !matches!(sq.order, Some(Order::AttackMove { .. }))
            || sq.stance != Stance::Aggressive
            || sq.routing
            || sq.manual_control
        {
            return None;
        }
        sq.cleanup_sweep
    }

    /// 成员是否可执行小队登记的清剿目标（已到达目标后由小队统一登记，成员直接执行）。
    #[inline]
    pub(crate) fn cleanup_target_for(&self, idx: usize, tick_index: u64) -> Option<UnitId> {
        let u = self.units.get(idx)?;
        if !u.alive || u.manual_order {
            return None;
        }
        let sid = u.squad?;
        let sq = self.squads.get(sid.0 as usize)?;
        if !matches!(sq.order, Some(Order::AttackMove { .. }))
            || sq.stance != Stance::Aggressive
            || sq.routing
            || sq.manual_control
        {
            return None;
        }
        let target = sq.cleanup_target?;
        if !is_valid_enemy_target(&self.units, u.team, target) {
            return None;
        }
        // 清剿目标允许忽略普通 LOS 避让继续靠近，但真正不可达时放弃该成员。
        if avoid_unreachable(self.avoid_targets_for(idx), target, tick_index) {
            return None;
        }
        Some(target)
    }
}
