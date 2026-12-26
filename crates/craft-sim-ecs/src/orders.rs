//! Phase 2.9 指令/姿态/阵型类型与小队指令下发。
//!
//! - `SquadOrder` 覆盖主线 `Move/AttackMove/AttackTarget/Charge/Retreat/Hold/Stop/SetFormation/SetStance`；
//! - `Stance::HoldFire` 禁用自动索敌与攻击，`Defensive` 限制自动索敌半径且不主动追击，
//!   `Aggressive` 使用完整视野并允许追击；
//! - `Formation` 站位计算与主线同口径（X 横向、Z 纵深、确定性整数排布）；
//! - 玩家/API 下发行动类指令会取消溃逃并恢复基础士气（与主线一致），仅姿态/阵型指令不廉价打断溃逃。

use std::collections::BTreeMap;

use bevy_ecs::prelude::*;
use craft_core::{SquadId, UnitId, Vec2};
use craft_sim_api::UnitState;
use craft_sim_kernel::UnitKind;

use crate::acquire::MORALE_RALLY_VALUE;
use crate::components::{ManualAttackTarget, SimHealth, SimOrderState};
use crate::resources::{SimClock, SimIndex, SimNav, SimSquads};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stance {
    #[default]
    Aggressive,
    Defensive,
    HoldFire,
}

impl Stance {
    pub fn tag(self) -> u8 {
        match self {
            Self::Aggressive => 0,
            Self::Defensive => 1,
            Self::HoldFire => 2,
        }
    }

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

impl Formation {
    pub fn tag(self) -> u8 {
        match self {
            Self::Line => 0,
            Self::Column => 1,
            Self::Square => 2,
            Self::Wedge => 3,
            Self::Loose => 4,
        }
    }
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
    pub fn tag(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Hold => 1,
            Self::Stop => 2,
            Self::Move => 3,
            Self::AttackMove => 4,
            Self::AttackTarget => 5,
            Self::Charge => 6,
            Self::Retreat => 7,
        }
    }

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
                orders[idx].manual_order = false;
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
                world
                    .resource_mut::<SimNav>()
                    .reserve_flow_slot(target, tick)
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

#[derive(Clone, Copy)]
enum IndividualAction {
    Move {
        target: Vec2,
        flow_slot: u16,
        mode: OrderMode,
    },
    AttackTarget(UnitId),
    Hold(OrderMode),
    Stance(Stance),
    Formation,
}

fn prepare_individual_action(world: &mut World, order: SquadOrder, tick: u64) -> IndividualAction {
    match order {
        SquadOrder::SetStance(stance) => IndividualAction::Stance(stance),
        SquadOrder::SetFormation(_) => IndividualAction::Formation,
        SquadOrder::AttackTarget { target } => IndividualAction::AttackTarget(target),
        SquadOrder::Hold | SquadOrder::Stop => {
            let mode = if matches!(order, SquadOrder::Hold) {
                OrderMode::Hold
            } else {
                OrderMode::Stop
            };
            IndividualAction::Hold(mode)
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
                world
                    .resource_mut::<SimNav>()
                    .reserve_flow_slot(target, tick)
            };
            IndividualAction::Move {
                target,
                flow_slot,
                mode,
            }
        }
    }
}

fn apply_individual_action(world: &mut World, unit_id: UnitId, action: IndividualAction) -> bool {
    let Some(entity) = world.resource::<SimIndex>().get(unit_id) else {
        return false;
    };
    if !world
        .get::<SimHealth>(entity)
        .is_some_and(|health| health.hp > 0.0)
    {
        return false;
    }
    match action {
        IndividualAction::Formation => {
            // 单兵没有独立阵型：保留小队阵型，避免误改其他成员槽位。
            true
        }
        IndividualAction::Stance(stance) => {
            if let Some(mut order) = world.get_mut::<SimOrderState>(entity) {
                order.stance = stance;
                if order.state != UnitState::Routing {
                    order.target = None;
                    order.state = UnitState::Idle;
                }
                true
            } else {
                false
            }
        }
        IndividualAction::AttackTarget(target) => {
            {
                let Some(mut order) = world.get_mut::<SimOrderState>(entity) else {
                    return false;
                };
                order.manual_order = true;
                order.order_mode = OrderMode::AttackTarget;
                order.target = Some(target);
                order.order_target = None;
                order.flow_slot = u16::MAX;
                order.state = UnitState::Idle;
            }
            world
                .entity_mut(entity)
                .insert(ManualAttackTarget { target });
            true
        }
        IndividualAction::Hold(mode) => {
            {
                let Some(mut order) = world.get_mut::<SimOrderState>(entity) else {
                    return false;
                };
                order.manual_order = true;
                order.order_mode = mode;
                order.target = None;
                order.order_target = None;
                order.flow_slot = u16::MAX;
                order.state = UnitState::Idle;
            }
            world.entity_mut(entity).remove::<ManualAttackTarget>();
            true
        }
        IndividualAction::Move {
            target,
            flow_slot,
            mode,
        } => {
            let slot_total = {
                let Some(order) = world.get::<SimOrderState>(entity).copied() else {
                    return false;
                };
                let squad_offset = order
                    .squad
                    .and_then(|sid| {
                        world
                            .resource::<SimSquads>()
                            .states
                            .get(sid.0 as usize)
                            .map(|sq| sq.order_offset)
                    })
                    .unwrap_or(Vec2::ZERO);
                squad_offset + order.slot_offset
            };
            let adjusted_target = target - slot_total;
            {
                let Some(mut order) = world.get_mut::<SimOrderState>(entity) else {
                    return false;
                };
                order.manual_order = true;
                order.order_mode = mode;
                order.order_target = Some(adjusted_target);
                order.flow_slot = flow_slot;
                order.target = None;
                order.state = UnitState::Idle;
            }
            world.entity_mut(entity).remove::<ManualAttackTarget>();
            true
        }
    }
}

/// 对选中单位下达指令：整队存活成员全部选中时按整队指令生效（保留阵型并接管 AI）；
/// 仅部分选中或独立单位时写为单兵覆盖（`manual_order=true`），不移动同队其余成员。
pub fn issue_order(world: &mut World, units: &[UnitId], order: SquadOrder) -> usize {
    let mut ids = Vec::with_capacity(units.len());
    {
        let index = world.resource::<SimIndex>();
        for &uid in units {
            let Some(entity) = index.get(uid) else {
                continue;
            };
            let alive = world
                .get::<SimHealth>(entity)
                .is_some_and(|health| health.hp > 0.0);
            if alive && world.get::<SimOrderState>(entity).is_some() {
                ids.push(uid);
            }
        }
    }
    ids.sort_unstable_by_key(|uid| uid.0);
    ids.dedup();
    if ids.is_empty() {
        return 0;
    }
    let mut groups: BTreeMap<Option<SquadId>, Vec<UnitId>> = BTreeMap::new();
    {
        let index = world.resource::<SimIndex>();
        for &uid in &ids {
            let squad = index
                .get(uid)
                .and_then(|entity| world.get::<SimOrderState>(entity))
                .and_then(|order| order.squad);
            groups.entry(squad).or_default().push(uid);
        }
    }
    let tick = world.resource::<SimClock>().tick;
    let mut applied = 0usize;
    for (squad, selected) in groups {
        if let Some(sid) = squad {
            let members = {
                let squads = world.resource::<SimSquads>();
                squads
                    .states
                    .get(sid.0 as usize)
                    .map(|state| (state.first_dense, state.member_count))
            };
            if let Some((first_dense, member_count)) = members {
                let alive = count_alive_members(world, first_dense, member_count);
                if alive > 0 && selected.len() == alive {
                    if issue_squad_order(world, sid, order) {
                        applied += selected.len();
                    }
                    continue;
                }
            }
        }
        let action = prepare_individual_action(world, order, tick);
        for uid in selected {
            if apply_individual_action(world, uid, action) {
                applied += 1;
            }
        }
    }
    applied
}
