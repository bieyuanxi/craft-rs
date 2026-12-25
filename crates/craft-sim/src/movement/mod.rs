mod acquire;
mod flow;
mod flow_prefetch;
mod parallel;
mod skirmish;
mod squad;
mod steer;

use super::*;
use crate::tuning::*;
use crate::util::*;
use acquire::AcquireCtx;
pub(crate) use flow::{
    FlowCacheMap, NAV_EDGE_NEIGHBORS, NavEdgeCheck, NavReach, flow_points_along_edge,
};
pub(crate) use flow_prefetch::FlowPrefetch;
pub(crate) use parallel::MoveShardOut;
use skirmish::KiteCommand;
use steer::{MomentumStep, SteerOutcome};

/// 单位移动决策所需字段的借用后快照，避免按位置维护巨型元组。
struct MoveUnitCtx {
    order: Option<Order>,
    stance: Stance,
    formation_radius: f32,
    routing: bool,
    rout_target: Vec2,
    order_offset: Vec2,
    reached_dest: bool,
    slot: Vec2,
    team: TeamId,
    stats: UnitStats,
    cur_target: Option<UnitId>,
    attack_cooldown: f32,
    charge: f32,
    stagger: f32,
    impact_cooldown: f32,
    kind: UnitKind,
    solo_control: bool,
    charge_arrived: bool,
    weapon_mode: WeaponMode,
}

impl SimWorld {
    pub(crate) fn update_ai_and_movement(
        &mut self,
        terrain: &dyn TerrainQuery,
        dt: f32,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) {
        let unit_total = self.units.len();
        if unit_total < MOVEMENT_PARALLEL_MIN_UNITS {
            self.update_ai_and_movement_serial(0..unit_total, terrain, dt, tick_index, scratch);
            return;
        }
        self.ensure_movement_team_blocks();
        // 所有连续阵营块都小于并行阈值时，直接走单次完整串行循环，避免小块场景拆分调用开销。
        let has_parallel_block = self
            .movement_team_blocks
            .iter()
            .any(|&(start, end)| end - start >= MOVEMENT_PARALLEL_MIN_UNITS);
        if !has_parallel_block {
            self.update_ai_and_movement_serial(0..unit_total, terrain, dt, tick_index, scratch);
            return;
        }
        // 串行移动语义只对更小 UnitId 的敌方单位有位置读取依赖；
        // 连续同阵营单位块内互不读取位置，可并行，块间按 id 顺序串行可见。
        for i in 0..self.movement_team_blocks.len() {
            let (start, end) = self.movement_team_blocks[i];
            if end - start < MOVEMENT_PARALLEL_MIN_UNITS {
                self.update_ai_and_movement_serial(start..end, terrain, dt, tick_index, scratch);
            } else {
                self.update_ai_and_movement_parallel(start..end, terrain, dt, tick_index, scratch);
            }
        }
    }

    /// 缓存按 UnitId 连续的阵营分段（兵种/阵营创建后不再变化，单位数量变化时重建）。
    fn ensure_movement_team_blocks(&mut self) {
        let unit_total = self.units.len();
        if self.movement_team_blocks_len == unit_total {
            return;
        }
        self.movement_team_blocks.clear();
        let mut start = 0usize;
        while start < unit_total {
            let team = self.units[start].team;
            let mut end = start + 1;
            while end < unit_total && self.units[end].team == team {
                end += 1;
            }
            self.movement_team_blocks.push((start, end));
            start = end;
        }
        self.movement_team_blocks_len = unit_total;
    }

    fn update_ai_and_movement_serial(
        &mut self,
        range: std::ops::Range<usize>,
        terrain: &dyn TerrainQuery,
        dt: f32,
        tick_index: u64,
        scratch: &mut Vec<u32>,
    ) {
        let momentum_steps = [
            MomentumStep::for_dt(dt),
            MomentumStep::for_dt(dt * 2.0),
            MomentumStep::for_dt(dt * 4.0),
        ];
        for idx in range {
            if !self.units[idx].alive {
                continue;
            }
            // 模拟 LOD：L1/L2 小队按 SquadId 哈希相位错峰降频更新，移动步长按 dt 倍乘补偿；
            // 攻击冷却在 update_combat 中每 tick 统一递减，避免 LOD 量化攻击间隔。
            let stride = self.units[idx].lod_stride.max(1) as u64;
            let phase = self.units[idx].lod_phase as u64;
            if stride > 1 && tick_index % stride != phase {
                continue;
            }
            let dt = dt * stride as f32;
            let momentum_step = momentum_steps[((stride as usize).saturating_sub(1)).min(2)];
            let start_pos = self.hot_units.pos[idx];
            let start_xz = Vec2::new(start_pos.x, start_pos.z);
            if self.escape_unwalkable(idx, dt) {
                self.update_unit_momentum(idx, start_xz, momentum_step);
                self.units[idx].state = UnitState::Moving;
                self.units[idx].charge = 0.0;
                continue;
            }
            // 旋转大剑期间原地施放：不移动、不转向，仅保留动量/失调衰减。
            if self.spin_timer(idx) > 0.0 {
                self.update_unit_momentum(idx, start_xz, momentum_step);
                self.units[idx].state = UnitState::Attacking;
                self.units[idx].charge = 0.0;
                continue;
            }

            let MoveUnitCtx {
                order,
                stance,
                formation_radius,
                routing,
                rout_target,
                order_offset,
                reached_dest,
                slot,
                team,
                mut stats,
                cur_target,
                attack_cooldown,
                charge,
                stagger,
                impact_cooldown,
                kind,
                solo_control,
                charge_arrived,
                weapon_mode,
            } = {
                let u = &self.units[idx];
                let squad = u.squad.and_then(|sid| self.squads.get(sid.0 as usize));
                let stance = u.effective_stance(&self.squads);
                let solo_control = u.uses_solo_order();
                let (order, formation_radius, routing, rout_target, order_offset, reached_dest) =
                    if solo_control {
                        // 独立单位或单兵独立指令：忽略小队阵型/偏移/溃逃状态，按自身指令行动。
                        (self.unit_orders[idx], 0.0, false, Vec2::ZERO, Vec2::ZERO, false)
                    } else if let Some(sq) = squad {
                        (
                            sq.order,
                            sq.formation_radius,
                            sq.routing,
                            sq.rout_target,
                            sq.order_offset,
                            sq.reached_dest,
                        )
                    } else {
                        (self.unit_orders[idx], 0.0, false, Vec2::ZERO, Vec2::ZERO, false)
                    };
                let slot = if u.manual_order {
                    Vec2::ZERO
                } else {
                    self.unit_slot_offsets[idx]
                };
                MoveUnitCtx {
                    order,
                    stance,
                    formation_radius,
                    routing,
                    rout_target,
                    order_offset,
                    reached_dest,
                    slot,
                    team: u.team,
                    stats: u.stats(),
                    cur_target: u.target,
                    attack_cooldown: u.attack_cooldown,
                    charge: u.charge,
                    stagger: u.stagger,
                    impact_cooldown: u.impact_cooldown,
                    kind: u.kind,
                    solo_control,
                    charge_arrived: u.charge_arrived,
                    weapon_mode: self.weapon_mode(idx),
                }
            };
            let skirmisher = kind.def().skirmisher;
            let shock_cavalry = kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY);
            let active = kind.active_weapon(weapon_mode);
            let weapon_range = active.range;
            let weapon_is_ranged = active.is_ranged;
            let cur_pos = start_pos;
            // 动量系统：碰撞失调降低移速（所有兵种通用）；骑兵冲锋再叠加移速加成。
            if stagger > 0.0 {
                stats.speed *= (1.0 - STAGGER_SPEED_SLOW * stagger.clamp(0.0, 1.0)).max(0.2);
            }
            if !routing && shock_cavalry {
                stats.speed *= 1.0 + CAVALRY_CHARGE_SPEED_BONUS * charge.clamp(0.0, 1.0);
            }
            // 压入接触：高冲锋骑兵或冲锋指令下的近战单位不提前停在攻击距离外，
            // 而是保持冲势直到身体接触，由动量碰撞结算冲撞伤害、击退与减速。
            let pressing = !weapon_is_ranged
                && skirmisher.is_none()
                && stagger < PRESS_STAGGER_LIMIT
                && impact_cooldown <= 0.0
                && ((!charge_arrived
                    && order
                        .as_ref()
                        .is_some_and(|o| matches!(o, Order::Charge { .. })))
                    || (shock_cavalry && charge >= PRESS_CHARGE_MIN));
            let pos2 = start_xz;
            // 单位相对共享指令目标的总偏移 = 小队编组偏移 + 小队内阵型槽位。
            let slot_total = order_offset + slot;
            if routing {
                // 溃逃：只向撤离点移动，不索敌、不执行原进攻指令。
                // 溃逃按撤离方向直线移动（受阻时滑步），不申请流场：
                // 每支溃逃小队撤离点不同，若逐个建流场会持续触发整图计算尖峰。
                let outcome = self.steer_unit(
                    idx,
                    rout_target,
                    None,
                    0.0,
                    stats.speed * ROUT_SPEED_MULT,
                    dt,
                );
                let _ = self.resolve_order_steer(idx, outcome, rout_target);
                self.update_unit_momentum(idx, start_xz, momentum_step);
                let u = &mut self.units[idx];
                u.target = None;
                u.state = UnitState::Routing;
                u.charge = 0.0;
                continue;
            }
            // 以该单位的“活跃更新序号”计算索敌/LOS 刷新相位：stride=1 时等价于原 tick_index 节奏，
            // stride>1 时按活跃 tick 轮转，避免与 tick 周期混叠导致部分单位永不刷新。
            let active_tick = tick_index / stride;
            let refresh = active_tick
                .wrapping_add(idx as u64)
                .is_multiple_of(ACQUIRE_STRIDE);
            let auto_radius = auto_acquire_radius(stats, stance);
            let mut new_target: Option<UnitId> = None;
            let mut moved = false;

            // 骑射风筝：仅弓模式、非 HoldFire、且指令允许自动后撤时生效；
            // Move/Retreat/Hold/Stop/Charge 保持原指令行为，不被风筝覆盖。
            let kite_command = match (&order, skirmisher, weapon_mode, stance) {
                (None, Some(sk), WeaponMode::Bow, st) if st != Stance::HoldFire => {
                    self.update_skirmish_decision(idx, active_tick, sk, scratch)
                }
                (Some(Order::AttackMove { .. }), Some(sk), WeaponMode::Bow, st)
                    if st != Stance::HoldFire =>
                {
                    self.update_skirmish_decision(idx, active_tick, sk, scratch)
                }
                (Some(Order::AttackTarget { .. }), Some(sk), WeaponMode::Bow, st)
                    if st != Stance::HoldFire =>
                {
                    self.update_skirmish_decision(idx, active_tick, sk, scratch)
                }
                _ => KiteCommand::None,
            };
            if kite_command != KiteCommand::None {
                // 后撤/停步时仍保持自动索敌（移动中可开火，回马箭依赖该目标）。
                new_target = match &order {
                    Some(Order::AttackTarget { target: tid })
                        if is_valid_enemy_target(&self.units, team, *tid) =>
                    {
                        Some(*tid)
                    }
                    _ => self.acquire_auto(
                        AcquireCtx {
                            terrain,
                            idx,
                            cur_target,
                            refresh,
                            radius: auto_radius,
                            tick_index,
                            active_tick,
                        },
                        scratch,
                    ),
                };
                if let KiteCommand::Retreat(away) = kite_command {
                    let retreat_speed = stats.speed;
                    let dest = self
                        .clamp_to_map(pos2 + away * (skirmisher.map_or(8.0, |s| s.kite_stop) + 2.0));
                    let outcome = self.steer_unit(idx, dest, None, 0.0, retreat_speed, dt);
                    match outcome {
                        SteerOutcome::Moved => moved = true,
                        SteerOutcome::Arrived => {}
                        SteerOutcome::Blocked | SteerOutcome::Unreachable => {
                            if self.units[idx].stuck_ticks >= SKIRMISH_STUCK_LIMIT
                                || outcome == SteerOutcome::Unreachable
                            {
                                self.units[idx].stuck_ticks = 0;
                                if let Some(state) = self.horse_archer_state_mut(idx) {
                                    state.kite_blocked = true;
                                    state.kite_retreating = false;
                                }
                            }
                        }
                    }
                }
            } else {
                match &order {
                    Some(Order::Hold) | Some(Order::Stop) => {
                        if stance != Stance::HoldFire {
                            new_target = self.acquire_auto(
                                AcquireCtx {
                                    terrain,
                                    idx,
                                    cur_target,
                                    refresh,
                                    radius: auto_radius,
                                    tick_index,
                                    active_tick,
                                },
                                scratch,
                            );
                        }
                    }
                    Some(Order::Move { target: dest }) => {
                        if stance != Stance::HoldFire {
                            new_target = self.acquire_auto(
                                AcquireCtx {
                                    terrain,
                                    idx,
                                    cur_target,
                                    refresh,
                                    radius: auto_radius,
                                    tick_index,
                                    active_tick,
                                },
                                scratch,
                            );
                        }
                        let dest_slot = *dest + slot_total;
                        let outcome = self.steer_formation(
                            idx,
                            dest_slot,
                            Some(*dest),
                            formation_radius,
                            slot_total,
                            stats.speed,
                            dt,
                        );
                        moved |= self.resolve_order_steer(idx, outcome, *dest);
                    }
                    Some(Order::AttackMove { target: dest }) => {
                        // 行军阶段（尚未抵达目标阵位、也不在清剿阶段）：
                        // 保持阵型槽位推进，仅攻击自身射程内的敌人；不能因为小队共享目标在视野内
                        // 就让全体成员脱离阵型追向同一个敌人坐标，否则整队会挤成一条长队/团块。
                        let dest_slot = *dest + slot_total;
                        let at_dest = (((pos2 - slot_total) - *dest).length()) <= DIRECT_NEAR;
                        let still_marching = if solo_control {
                            !at_dest
                        } else {
                            !reached_dest
                        };
                        let in_cleanup = self.cleanup_sweep_for(idx).is_some()
                            || self.cleanup_target_for(idx, tick_index).is_some();
                        if stance == Stance::Aggressive && still_marching && !in_cleanup {
                            let enemy = self.acquire_auto(
                                AcquireCtx {
                                    terrain,
                                    idx,
                                    cur_target,
                                    refresh,
                                    radius: weapon_range,
                                    tick_index,
                                    active_tick,
                                },
                                scratch,
                            );
                            let mut can_hit = false;
                            if let Some(enemy) = enemy {
                                let epos3 = self.hot_units.pos[enemy.0 as usize];
                                let epos = Vec2::new(epos3.x, epos3.z);
                                let dist = (epos - pos2).length();
                                can_hit = !pressing
                                    && dist <= weapon_range
                                    && attack_los_clear(terrain, &stats, active, cur_pos, epos3);
                                new_target = Some(enemy);
                            }
                            if !can_hit {
                                let outcome = self.steer_formation(
                                    idx,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    stats.speed,
                                    dt,
                                );
                                moved |= self.resolve_order_steer(idx, outcome, *dest);
                            }
                        } else if stance == Stance::HoldFire {
                            let outcome = self.steer_formation(
                                idx,
                                dest_slot,
                                Some(*dest),
                                formation_radius,
                                slot_total,
                                stats.speed,
                                dt,
                            );
                            moved |= self.resolve_order_steer(idx, outcome, *dest);
                        } else {
                            let (enemy, from_cleanup) = match self.acquire_auto(
                                AcquireCtx {
                                    terrain,
                                    idx,
                                    cur_target,
                                    refresh,
                                    radius: auto_radius,
                                    tick_index,
                                    active_tick,
                                },
                                scratch,
                            ) {
                                Some(enemy) => (Some(enemy), false),
                                None if stance == Stance::Aggressive => {
                                    (self.cleanup_target_for(idx, tick_index), true)
                                }
                                None => (None, false),
                            };
                            if let Some(enemy) = enemy {
                                let epos3 = self.hot_units.pos[enemy.0 as usize];
                                let epos = Vec2::new(epos3.x, epos3.z);
                                let dist = (epos - pos2).length();
                                let can_hit = !(pressing && stance == Stance::Aggressive)
                                    && dist <= weapon_range
                                    && attack_los_clear(terrain, &stats, active, cur_pos, epos3);
                                if can_hit {
                                    new_target = Some(enemy);
                                } else if stance == Stance::Aggressive {
                                    // 清剿目标用纯直线追击（受阻滑步），不申请整图流场：
                                    // 追移动目标若持续建流场会不断重算并挤占其他单位流场预算。
                                    let outcome = if from_cleanup {
                                        self.steer_unit(idx, epos, None, 0.0, stats.speed, dt)
                                    } else {
                                        self.steer_pursuit(idx, epos, Some(epos), 0.0, stats.speed, dt)
                                    };
                                    let res = self
                                        .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                    moved |= res.moved;
                                    if res.abandoned {
                                        new_target = None;
                                        // 敌人不可达/卡死：恢复向原行军目标推进。
                                        let dest_slot = *dest + slot_total;
                                        let o2 = self.steer_formation(
                                            idx,
                                            dest_slot,
                                            Some(*dest),
                                            formation_radius,
                                            slot_total,
                                            stats.speed,
                                            dt,
                                        );
                                        moved |= self.resolve_order_steer(idx, o2, *dest);
                                    } else {
                                        new_target = Some(enemy);
                                    }
                                } else {
                                    // Defensive：射程外或无法攻击时继续朝目标行军。
                                    new_target = Some(enemy);
                                    let dest_slot = *dest + slot_total;
                                    let outcome = self.steer_formation(
                                        idx,
                                        dest_slot,
                                        Some(*dest),
                                        formation_radius,
                                        slot_total,
                                        stats.speed,
                                        dt,
                                    );
                                    moved |= self.resolve_order_steer(idx, outcome, *dest);
                                }
                            } else if let Some(point) = self.cleanup_sweep_for(idx) {
                                // 附近无可达敌人：向集结点（地图中心）靠拢，促成残兵再接触。
                                // 直线+滑步移动，不建流场（集结点固定且开阔，避免流场缓存抖动）。
                                let outcome = self.steer_unit(idx, point, None, 0.0, stats.speed, dt);
                                moved |= self.resolve_order_steer(idx, outcome, point);
                            } else {
                                let outcome = self.steer_formation(
                                    idx,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    stats.speed,
                                    dt,
                                );
                                moved |= self.resolve_order_steer(idx, outcome, *dest);
                            }
                        }
                    }
                    Some(Order::AttackTarget { target: tid }) => {
                        if is_valid_enemy_target(&self.units, team, *tid) {
                            new_target = Some(*tid);
                            let tpos3 = self.hot_units.pos[tid.0 as usize];
                            let tpos = Vec2::new(tpos3.x, tpos3.z);
                            let dist = (tpos - pos2).length();
                            let can_hit = !pressing
                                && dist <= weapon_range
                                && attack_los_clear(terrain, &stats, active, cur_pos, tpos3);
                            if !can_hit {
                                let outcome =
                                    self.steer_pursuit(idx, tpos, Some(tpos), 0.0, stats.speed, dt);
                                match outcome {
                                    SteerOutcome::Moved => moved = true,
                                    SteerOutcome::Unreachable => {
                                        // 停止并记录状态，等待地形/目标变化后重试。
                                        self.units[idx].stuck_ticks = 0;
                                    }
                                    SteerOutcome::Blocked => {
                                        if self.units[idx].stuck_ticks >= STUCK_LIMIT {
                                            self.replan_flow_target(tpos);
                                            self.units[idx].stuck_ticks = 0;
                                        }
                                    }
                                    SteerOutcome::Arrived => {}
                                }
                            }
                        } else if stance != Stance::HoldFire {
                            new_target = self.acquire_auto(
                                AcquireCtx {
                                    terrain,
                                    idx,
                                    cur_target,
                                    refresh,
                                    radius: auto_radius,
                                    tick_index,
                                    active_tick,
                                },
                                scratch,
                            );
                        }
                    }
                    Some(Order::Charge { target: dest }) => {
                        // 弓骑兵 Charge 语义为放弃自动风筝、以基础全速压上，不享受骑兵冲锋加成。
                        let charge_speed = if skirmisher.is_some() {
                            stats.speed
                        } else {
                            stats.speed * CHARGE_SPEED_MULT
                        };
                        let dest_slot = *dest + slot_total;
                        // 抵达标记必须持久化：若每 tick 用瞬时距离重建 `at_dest`，单位在抵达点附近
                        // 追击敌人离开 0.5m 后又会返回阵位，随后再追击，形成高频左右抽搐。
                        let mut arrived = charge_arrived;
                        if !arrived && ((pos2 - slot_total) - *dest).length() <= CHARGE_ARRIVE_RADIUS {
                            arrived = true;
                            self.units[idx].charge_arrived = true;
                        }
                        if stance == Stance::HoldFire {
                            if !arrived {
                                let outcome = self.steer_formation(
                                    idx,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    charge_speed,
                                    dt,
                                );
                                moved |= self.resolve_order_steer(idx, outcome, *dest);
                            }
                        } else {
                            let enemy = self.acquire_auto(
                                AcquireCtx {
                                    terrain,
                                    idx,
                                    cur_target,
                                    refresh,
                                    radius: stats.vision_range,
                                    tick_index,
                                    active_tick,
                                },
                                scratch,
                            );
                            if let Some(enemy) = enemy {
                                let epos3 = self.hot_units.pos[enemy.0 as usize];
                                let epos = Vec2::new(epos3.x, epos3.z);
                                let dist = (epos - pos2).length();
                                let line_clear =
                                    attack_los_clear(terrain, &stats, active, cur_pos, epos3);
                                let can_hit = !pressing && dist <= weapon_range && line_clear;
                                let hold_attack = !pressing
                                    && cur_target == Some(enemy)
                                    && attack_cooldown > 0.0
                                    && dist <= weapon_range + ATTACK_HOLD_MARGIN
                                    && line_clear;
                                // 弓骑兵 Charge 语义为全速压上：射程内也不停步，边压边射。
                                let keep_pressing = skirmisher.is_some();
                                if (can_hit || hold_attack) && !keep_pressing {
                                    new_target = Some(enemy);
                                } else if arrived && !keep_pressing {
                                    // 已抵达冲锋目标：持续追击附近敌人，不再因离开抵达圈而折返。
                                    let outcome = self.steer_pursuit(
                                        idx,
                                        epos,
                                        Some(epos),
                                        0.0,
                                        charge_speed,
                                        dt,
                                    );
                                    let res = self
                                        .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                    moved |= res.moved;
                                    new_target = if res.abandoned { None } else { Some(enemy) };
                                } else {
                                    // 冲锋途中按阵型/楔形整体推进，避免所有成员追向同一敌人坐标挤成细长队。
                                    new_target = Some(enemy);
                                    let outcome = self.steer_formation(
                                        idx,
                                        dest_slot,
                                        Some(*dest),
                                        formation_radius,
                                        slot_total,
                                        charge_speed,
                                        dt,
                                    );
                                    moved |= self.resolve_order_steer(idx, outcome, *dest);
                                }
                            } else if !arrived {
                                let outcome = self.steer_formation(
                                    idx,
                                    dest_slot,
                                    Some(*dest),
                                    formation_radius,
                                    slot_total,
                                    charge_speed,
                                    dt,
                                );
                                moved |= self.resolve_order_steer(idx, outcome, *dest);
                            }
                        }
                    }
                    Some(Order::Retreat { target: dest }) => {
                        // 弓骑兵在强制撤退途中仍可对射程内自动索敌目标开火（不改变路线）。
                        new_target = if skirmisher.is_some() && stance != Stance::HoldFire {
                            self.acquire_auto(
                                AcquireCtx {
                                    terrain,
                                    idx,
                                    cur_target,
                                    refresh,
                                    radius: auto_radius,
                                    tick_index,
                                    active_tick,
                                },
                                scratch,
                            )
                        } else {
                            None
                        };
                        let dest_slot = *dest + slot_total;
                        let outcome = self.steer_formation(
                            idx,
                            dest_slot,
                            Some(*dest),
                            formation_radius,
                            slot_total,
                            stats.speed,
                            dt,
                        );
                        moved |= self.resolve_order_steer(idx, outcome, *dest);
                    }
                    // None 或防御性残留的 SetFormation/SetStance：待命/自动索敌。
                    _ => {
                        if stance != Stance::HoldFire {
                            let enemy = self.acquire_auto(
                                AcquireCtx {
                                    terrain,
                                    idx,
                                    cur_target,
                                    refresh,
                                    radius: auto_radius,
                                    tick_index,
                                    active_tick,
                                },
                                scratch,
                            );
                            new_target = enemy;
                            if let Some(enemy) = enemy
                                && stance == Stance::Aggressive
                            {
                                let epos3 = self.hot_units.pos[enemy.0 as usize];
                                let epos = Vec2::new(epos3.x, epos3.z);
                                let dist = (epos - pos2).length();
                                let can_hit = !pressing
                                    && dist <= weapon_range
                                    && attack_los_clear(terrain, &stats, active, cur_pos, epos3);
                                // 当前武器射程判定（Sword 模式为 2.0m）：2.0–3.0m 滞回区间内仍继续贴近，
                                // 避免停在原地打不到；拉开到 3.0m 后战斗阶段会切回弓并按骑射规则行动。
                                if !can_hit {
                                    let outcome =
                                        self.steer_pursuit(idx, epos, Some(epos), 0.0, stats.speed, dt);
                                    let res = self
                                        .resolve_target_steer(idx, outcome, epos, enemy, tick_index);
                                    moved |= res.moved;
                                    if res.abandoned {
                                        new_target = None;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let u = &mut self.units[idx];
            u.target = new_target;
            u.state = if moved {
                UnitState::Moving
            } else {
                UnitState::Idle
            };
            // 骑兵冲锋值同时驱动冲锋移速/伤害加成；长矛兵只借用该值表现平端长矛冲锋姿态。
            if u.kind.def().can_charge {
                if moved {
                    u.charge = (u.charge + dt / CAVALRY_CHARGE_BUILD_TIME).min(1.0);
                } else {
                    u.charge = (u.charge - dt / CAVALRY_CHARGE_DECAY_TIME).max(0.0);
                }
            } else {
                u.charge = 0.0;
            }
            self.update_unit_momentum(idx, start_xz, momentum_step);
        }
    }
}
