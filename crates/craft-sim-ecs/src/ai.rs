//! Phase 2.5 分层 AI 元数据与玩家接管接口。
//!
//! 当前 ECS v3 保留生产的三层结构数据与行为调用边界：
//! - 阵营层：`SimAiState::team_advance` 记录各阵营推进目标（按部署块目标加权平均）；
//! - 战斗群层：`SimBattleGroup` 记录部署块角色/目标/初始站位偏移/小队列表；
//! - 小队层：Acquire 的到达判定 + 64m 清剿 + 地图中心集结/溃逃（`acquire.rs`）；
//! - 玩家接管：`issue_squad_manual_order` 显式设置小队目标并置 `manual_control`，
//!   Acquire 跳过该小队的 AI 清剿/集结重规划（仍保留自动索敌与士气溃逃）。

use std::collections::BTreeMap;

use bevy_ecs::prelude::*;
use craft_core::{SquadId, TeamId, Vec2};
use craft_sim_api::UnitState;
use craft_sim_kernel::{GroupRole, UnitKind};

use crate::components::{SimHealth, SimOrderState};
use crate::resources::{SimClock, SimSquads};

/// 一个部署块对应的战斗群（用于 AI 层级观察与后续动态目标重算）。
#[derive(Clone, Debug)]
pub struct SimBattleGroup {
    pub team: TeamId,
    pub role: GroupRole,
    pub squads: Vec<SquadId>,
    pub objective: Vec2,
    pub home: Vec2,
    pub offsets: Vec<Vec2>,
    pub next_decision_tick: u64,
    pub committed: bool,
    pub hold_until: u64,
}

#[derive(Resource, Default, Debug)]
pub struct SimAiState {
    pub groups: Vec<SimBattleGroup>,
    pub team_advance: BTreeMap<TeamId, Vec2>,
    pub decisions: u32,
    pub orders_issued: u32,
}

/// 与主线 `default_group_role` 同口径的兵种 -> 战斗群角色映射（简化版）。
pub fn role_for_kind(kind: UnitKind) -> GroupRole {
    match kind {
        UnitKind::Cavalry => GroupRole::Flank,
        UnitKind::Archer
        | UnitKind::Cannon
        | UnitKind::HighArcArcher
        | UnitKind::HorseArcher
        | UnitKind::FirePotThrower => GroupRole::RangedSupport,
        UnitKind::Spearman => GroupRole::Defend,
        UnitKind::Swordsman | UnitKind::RoseKnight => GroupRole::Assault,
    }
}

/// 玩家手动接管一个小队：显式设置移动目标（`None` 原地待命），并禁用 AI 清剿/集结重规划。
///
/// 说明：自定义目标未预计算共享流场时 `flow_slot=u16::MAX`，Movement 自动回退直线+滑动转向；
/// 自动索敌（vision 内最近敌人）与士气溃逃仍保留。
pub fn issue_squad_manual_order(
    world: &mut World,
    squad_id: SquadId,
    target: Option<Vec2>,
) -> bool {
    let tick = world.resource::<SimClock>().tick;
    let (first_dense, member_count) = {
        let mut squads = world.resource_mut::<SimSquads>();
        let Some(state) = squads.states.get_mut(squad_id.0 as usize) else {
            return false;
        };
        state.manual_control = true;
        state.order_target = target.filter(|p| p.is_finite());
        state.flow_slot = u16::MAX;
        state.cleanup_sweep = None;
        state.reached_dest = false;
        state.attack_move = false;
        state.routing = false;
        state.target = None;
        state.next_refresh = tick;
        (state.first_dense, state.member_count)
    };
    let mut query = world.query_filtered::<(&SimHealth, &mut SimOrderState), ()>();
    let Ok(iter) = query.contiguous_iter_mut(world) else {
        return true;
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
                orders[idx].order_target = target.filter(|p| p.is_finite());
                orders[idx].flow_slot = u16::MAX;
                orders[idx].target = None;
                orders[idx].manual_order = true;
                if orders[idx].state != UnitState::Routing {
                    orders[idx].state = UnitState::Idle;
                }
            }
        }
        base = table_end;
    }
    true
}
