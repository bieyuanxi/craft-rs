//! Phase 2.9 指令/姿态/阵型类型与小队指令下发。
//!
//! - `SquadOrder` 覆盖主线 `Move/AttackMove/AttackTarget/Charge/Retreat/Hold/Stop/SetFormation/SetStance`；
//! - `Stance::HoldFire` 禁用自动索敌与攻击，`Defensive` 限制自动索敌半径且不主动追击，
//!   `Aggressive` 使用完整视野并允许追击；
//! - `Formation` 站位计算与主线同口径（X 横向、Z 纵深、确定性整数排布）；
//! - 玩家/API 下发行动类指令会取消溃逃并恢复基础士气（与主线一致），仅姿态/阵型指令不廉价打断溃逃。

use bevy_ecs::prelude::*;
use craft_core::{SquadId, UnitId, Vec2};
use craft_sim_api::UnitState;
use craft_sim_kernel::UnitKind;

use crate::acquire::MORALE_RALLY_VALUE;
use crate::components::{SimHealth, SimOrderState};
use crate::resources::{SimClock, SimNav, SimSquads};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stance {
    #[default]
    Aggressive,
    Defensive,
    HoldFire,
}

impl Stance {
    /// 按姿态计算自动索敌半径（与主线 `auto_acquire_radius` 同口径）。
    pub fn auto_acquire_radius(self, kind: UnitKind) -> f32 {
        let stats = kind.default_stats();
        match self {
            Self::HoldFire => 0.0,
            Self::Defensive => stats.attack_range.max(4.0).min(stats.vision_range),
            Self::Aggressive => stats.vision_range,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Formation {
    #[default]
    Line,
    Column,
    Square,
    Wedge,
    Loose,
}

/// 与主线 `formation_offsets` 同口径的确定性站位计算。
pub fn formation_offsets(formation: Formation, count: usize, spacing: f32) -> Vec<Vec2> {
    if count == 0 {
        return Vec::new();
    }
    let s = if spacing.is_finite() && spacing > 0.0 {
        spacing
    } else {
        1.1
    };
    let mut offsets = Vec::with_capacity(count);
    match formation {
        Formation::Line => {
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                offsets.push(Vec2::new((i as f32 - half) * s, 0.0));
            }
        }
        Formation::Column => {
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                offsets.push(Vec2::new(0.0, (i as f32 - half) * s));
            }
        }
        Formation::Square => {
            let cols = ((count as f32).sqrt().ceil() as usize).max(1);
            let rows = count.div_ceil(cols);
            let half_cols = (cols as f32 - 1.0) * 0.5;
            let half_rows = (rows as f32 - 1.0) * 0.5;
            for i in 0..count {
                let col = i % cols;
                let row = i / cols;
                let x = (col as f32 - half_cols) * s;
                let z = (row as f32 - half_rows) * s;
                offsets.push(Vec2::new(x, z));
            }
        }
        Formation::Wedge => {
            let mut rank = 0usize;
            'outer: while offsets.len() < count {
                for j in 0..=rank {
                    if offsets.len() >= count {
                        break 'outer;
                    }
                    let x = (j as f32 - rank as f32 * 0.5) * s;
                    let z = -(rank as f32) * s;
                    offsets.push(Vec2::new(x, z));
                }
                rank += 1;
            }
        }
        Formation::Loose => {
            let loose_s = s * 1.5;
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                let x = (i as f32 - half) * loose_s;
                let z = if i % 2 == 0 { -0.6 * s } else { 0.6 * s };
                offsets.push(Vec2::new(x, z));
            }
        }
    }
    offsets
}

/// 单位当前行为指令模式（与 `stance` 正交）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OrderMode {
    /// 无显式行动指令：按姿态待命/自动索敌。
    #[default]
    Auto,
    Hold,
    Stop,
    Move,
    AttackMove,
    AttackTarget,
    Charge,
    Retreat,
}

impl OrderMode {
    #[inline]
    pub fn is_movement_order(self) -> bool {
        matches!(
            self,
            Self::Move | Self::AttackMove | Self::Charge | Self::Retreat
        )
    }

    #[inline]
    pub fn is_attack_move(self) -> bool {
        matches!(self, Self::AttackMove)
    }

    #[inline]
    pub fn is_charge(self) -> bool {
        matches!(self, Self::Charge)
    }
}

/// 玩家/场景指令输入。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SquadOrder {
    Move { target: Vec2 },
    AttackMove { target: Vec2 },
    AttackTarget { target: UnitId },
    Charge { target: Vec2 },
    Retreat { target: Vec2 },
    Hold,
    Stop,
    SetFormation(Formation),
    SetStance(Stance),
}

impl SquadOrder {
    pub fn target(self) -> Option<Vec2> {
        match self {
            Self::Move { target }
            | Self::AttackMove { target }
            | Self::Charge { target }
            | Self::Retreat { target } => Some(target),
            _ => None,
        }
    }

    pub fn takes_control(self) -> bool {
        !matches!(self, Self::SetFormation(_) | Self::SetStance(_))
    }
}

fn clamp_order_target(world: &World, point: Vec2) -> Vec2 {
    if !point.is_finite() {
        return point;
    }
    let Some(nav) = world.get_resource::<SimNav>() else {
        return point;
    };
    let origin = nav.grid.origin();
    let width_m = nav.grid.width() as f32 * nav.grid.cell_size();
    let depth_m = nav.grid.depth() as f32 * nav.grid.cell_size();
    if width_m <= 0.0 || depth_m <= 0.0 {
        return point;
    }
    let margin = 2.0_f32.min(width_m * 0.5).min(depth_m * 0.5);
    Vec2::new(
        point
            .x
            .clamp(origin.x + margin, origin.x + width_m - margin),
        point
            .y
            .clamp(origin.y + margin, origin.y + depth_m - margin),
    )
}

pub(crate) fn apply_action_order_to_members(
    world: &mut World,
    first_dense: u32,
    member_count: u32,
    target: Option<Vec2>,
    order_mode: OrderMode,
    flow_slot: u16,
    stance: Stance,
) {
    let mut query = world.query_filtered::<(&SimHealth, &mut SimOrderState), ()>();
    let Ok(iter) = query.contiguous_iter_mut(world) else {
        return;
    };
    let mut base = 0usize;
    for (healths, mut orders) in iter {
        let orders = orders.bypass_change_detection();
        let len = orders.len();
        let table_end = base + len;
        let start = first_dense as usize;
        let end = start.saturating_add(member_count as usize);
        if end > base && start < table_end {
            let lo = start.max(base) - base;
            let hi = end.min(table_end) - base;
            for idx in lo..hi {
                if healths[idx].hp <= 0.0 {
                    continue;
                }
                orders[idx].order_target = target;
                orders[idx].flow_slot = flow_slot;
                orders[idx].order_mode = order_mode;
                orders[idx].stance = stance;
                orders[idx].target = None;
                orders[idx].state = UnitState::Idle;
            }
        }
        base = table_end;
    }
}

fn apply_stance_to_members(world: &mut World, first_dense: u32, member_count: u32, stance: Stance) {
    let mut query = world.query_filtered::<(&SimHealth, &mut SimOrderState), ()>();
    let Ok(iter) = query.contiguous_iter_mut(world) else {
        return;
    };
    let mut base = 0usize;
    for (healths, mut orders) in iter {
        let orders = orders.bypass_change_detection();
        let len = orders.len();
        let table_end = base + len;
        let start = first_dense as usize;
        let end = start.saturating_add(member_count as usize);
        if end > base && start < table_end {
            let lo = start.max(base) - base;
            let hi = end.min(table_end) - base;
            for idx in lo..hi {
                if healths[idx].hp <= 0.0 {
                    continue;
                }
                orders[idx].stance = stance;
                if orders[idx].state != UnitState::Routing {
                    orders[idx].target = None;
                    orders[idx].state = UnitState::Idle;
                }
            }
        }
        base = table_end;
    }
}

fn count_alive_members(world: &mut World, first_dense: u32, member_count: u32) -> usize {
    let mut query = world.query_filtered::<&SimHealth, ()>();
    let Ok(iter) = query.contiguous_iter(world) else {
        return 0;
    };
    let start = first_dense as usize;
    let end = start.saturating_add(member_count as usize);
    let mut base = 0usize;
    let mut alive = 0usize;
    for healths in iter {
        let table_end = base + healths.len();
        if end > base && start < table_end {
            let lo = start.max(base) - base;
            let hi = end.min(table_end) - base;
            for health in &healths[lo..hi] {
                if health.hp > 0.0 {
                    alive += 1;
                }
            }
        }
        base = table_end;
    }
    alive
}

fn apply_formation_to_members(
    world: &mut World,
    first_dense: u32,
    member_count: u32,
    formation: Formation,
    radius: f32,
) {
    let alive = count_alive_members(world, first_dense, member_count);
    if alive == 0 {
        return;
    }
    let spacing = if radius.is_finite() && radius > 0.0 {
        radius * 2.0 + 0.4
    } else {
        1.1
    };
    let offsets = formation_offsets(formation, alive, spacing);
    let mut cursor = 0usize;
    let mut query = world.query_filtered::<(&SimHealth, &mut SimOrderState), ()>();
    let Ok(iter) = query.contiguous_iter_mut(world) else {
        return;
    };
    let mut base = 0usize;
    for (healths, mut orders) in iter {
        let orders = orders.bypass_change_detection();
        let len = orders.len();
        let table_end = base + len;
        let start = first_dense as usize;
        let end = start.saturating_add(member_count as usize);
        if end > base && start < table_end {
            let lo = start.max(base) - base;
            let hi = end.min(table_end) - base;
            for idx in lo..hi {
                if healths[idx].hp <= 0.0 {
                    continue;
                }
                if let Some(offset) = offsets.get(cursor) {
                    orders[idx].slot_offset = *offset;
                    cursor += 1;
                }
            }
        }
        base = table_end;
    }
}

/// 对单个小队下达指令（玩家/API 入口；自动接管该小队，不再被 AI 覆盖）。
pub fn issue_squad_order(world: &mut World, squad_id: SquadId, order: SquadOrder) -> bool {
    if world
        .resource::<SimSquads>()
        .states
        .get(squad_id.0 as usize)
        .is_none()
    {
        return false;
    }
    let tick = world.resource::<SimClock>().tick;
    match order {
        SquadOrder::SetStance(stance) => {
            let (first_dense, member_count) = {
                let mut squads = world.resource_mut::<SimSquads>();
                let Some(state) = squads.states.get_mut(squad_id.0 as usize) else {
                    return false;
                };
                state.manual_control = true;
                state.stance = stance;
                state.target = None;
                state.cleanup_sweep = None;
                state.next_refresh = tick;
                (state.first_dense, state.member_count)
            };
            apply_stance_to_members(world, first_dense, member_count, stance);
        }
        SquadOrder::SetFormation(formation) => {
            let (first_dense, member_count, radius) = {
                let mut squads = world.resource_mut::<SimSquads>();
                let Some(state) = squads.states.get_mut(squad_id.0 as usize) else {
                    return false;
                };
                state.manual_control = true;
                state.formation = formation;
                (state.first_dense, state.member_count, state.radius)
            };
            apply_formation_to_members(world, first_dense, member_count, formation, radius);
        }
        SquadOrder::AttackTarget { target } => {
            let (first_dense, member_count, stance) = {
                let mut squads = world.resource_mut::<SimSquads>();
                let Some(state) = squads.states.get_mut(squad_id.0 as usize) else {
                    return false;
                };
                state.manual_control = true;
                state.order_mode = OrderMode::AttackTarget;
                state.attack_target = Some(target);
                state.order_target = None;
                state.flow_slot = u16::MAX;
                state.attack_move = false;
                state.reached_dest = false;
                state.cleanup_sweep = None;
                state.target = None;
                state.next_refresh = tick;
                if state.routing {
                    state.routing = false;
                    state.calm_ticks = 0;
                    state.morale = state.morale.max(MORALE_RALLY_VALUE);
                }
                (state.first_dense, state.member_count, state.stance)
            };
            apply_action_order_to_members(
                world,
                first_dense,
                member_count,
                None,
                OrderMode::AttackTarget,
                u16::MAX,
                stance,
            );
        }
        SquadOrder::Hold | SquadOrder::Stop => {
            let mode = if matches!(order, SquadOrder::Hold) {
                OrderMode::Hold
            } else {
                OrderMode::Stop
            };
            let (first_dense, member_count, stance) = {
                let mut squads = world.resource_mut::<SimSquads>();
                let Some(state) = squads.states.get_mut(squad_id.0 as usize) else {
                    return false;
                };
                state.manual_control = true;
                state.order_mode = mode;
                state.order_target = None;
                state.flow_slot = u16::MAX;
                state.attack_move = false;
                state.attack_target = None;
                state.reached_dest = false;
                state.cleanup_sweep = None;
                state.order_offset = Vec2::ZERO;
                state.target = None;
                state.next_refresh = tick;
                if state.routing {
                    state.routing = false;
                    state.calm_ticks = 0;
                    state.morale = state.morale.max(MORALE_RALLY_VALUE);
                }
                (state.first_dense, state.member_count, state.stance)
            };
            apply_action_order_to_members(
                world,
                first_dense,
                member_count,
                None,
                mode,
                u16::MAX,
                stance,
            );
        }
        SquadOrder::Move { target }
        | SquadOrder::AttackMove { target }
        | SquadOrder::Charge { target }
        | SquadOrder::Retreat { target } => {
            let mode = match order {
                SquadOrder::Move { .. } => OrderMode::Move,
                SquadOrder::AttackMove { .. } => OrderMode::AttackMove,
                SquadOrder::Charge { .. } => OrderMode::Charge,
                SquadOrder::Retreat { .. } => OrderMode::Retreat,
                _ => unreachable!(),
            };
            let target = clamp_order_target(world, target);
            let flow_slot = if matches!(mode, OrderMode::Retreat) {
                u16::MAX
            } else {
                world.resource_mut::<SimNav>().reserve_flow_slot(target)
            };
            let (first_dense, member_count, stance) = {
                let mut squads = world.resource_mut::<SimSquads>();
                let Some(state) = squads.states.get_mut(squad_id.0 as usize) else {
                    return false;
                };
                state.manual_control = true;
                state.order_mode = mode;
                state.order_target = Some(target);
                state.flow_slot = flow_slot;
                state.attack_move = mode.is_attack_move();
                state.attack_target = None;
                state.reached_dest = false;
                state.cleanup_sweep = None;
                state.order_offset = Vec2::ZERO;
                state.target = None;
                state.next_refresh = tick;
                if state.routing {
                    state.routing = false;
                    state.calm_ticks = 0;
                    state.morale = state.morale.max(MORALE_RALLY_VALUE);
                }
                (state.first_dense, state.member_count, state.stance)
            };
            apply_action_order_to_members(
                world,
                first_dense,
                member_count,
                Some(target),
                mode,
                flow_slot,
                stance,
            );
        }
    }
    true
}
