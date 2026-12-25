//! Phase 2.5/2.6 分层 AI：阵营战役目标 → 战斗群目标 → 小队指令，以及玩家接管接口。
//!
//! - 阵营层：每 32 tick 错峰评估敌方分布，计算主攻/支援/包抄目标（支持显式集火区/包抄目标）；
//! - 战斗群层：按角色（Assault/RangedSupport/Flank/Reserve/Defend）把战役目标转换为带
//!   本群车道偏移的攻击移动/坚守目标，仅目标变化超过阈值时才下发指令；
//! - 小队层：Acquire 的到达判定 + 64m 清剿 + 地图中心集结/溃逃；
//! - 玩家接管：`issue_squad_manual_order` 设置 `manual_control`，AI 跳过该小队；
//!   未接管小队由 AI 下发目标后 `flow_slot=u16::MAX`（Movement 回退直线+NavGrid 滑动转向）。

use std::collections::BTreeMap;
use std::time::Instant;

use bevy_ecs::prelude::*;
use craft_core::{SquadId, TeamId, Vec2};
use craft_sim_api::UnitState;
use craft_sim_kernel::{GroupRole, UnitKind};

use crate::acquire::EcsAcquireGrid;
use crate::components::{SimHealth, SimOrderState};
use crate::resources::{SimClock, SimNav, SimSquads, StageTimings};

pub(crate) const AI_DECISION_INTERVAL: u64 = 32;
const RESERVE_HOLD_TICKS: u64 = 480;
const RESERVE_COMMIT_ALIVE_RATIO: f32 = 0.55;
const FOCUS_AREA_RADIUS: f32 = 48.0;
const SUPPORT_STANDOFF: f32 = 18.0;
const FLANK_OFFSET: f32 = 28.0;
const FLANK_MIDLINE_BAND: f32 = 8.0;
const DEFEND_ARRIVE_RADIUS: f32 = 8.0;
const ORDER_TARGET_EPS: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SimGroupOrder {
    Hold,
    AttackMove(Vec2),
}

impl SimGroupOrder {
    fn close(self, other: Self) -> bool {
        match (self, other) {
            (Self::Hold, Self::Hold) => true,
            (Self::AttackMove(a), Self::AttackMove(b)) => {
                (a - b).length_squared() <= ORDER_TARGET_EPS * ORDER_TARGET_EPS
            }
            _ => false,
        }
    }
}

/// 一个部署块对应的战斗群。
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
    pub last_order: Option<SimGroupOrder>,
}

/// 阵营指挥官运行时状态（战役目标 + 动态计算出的主攻/支援/包抄目标）。
#[derive(Clone, Debug)]
pub struct SimCampaignState {
    pub advance_to: Vec2,
    pub start_centroid: Vec2,
    pub axis_dir: Vec2,
    pub axis_perp: Vec2,
    pub assault_objective: Vec2,
    pub support_objective: Vec2,
    pub flank_objective: Vec2,
    pub flank_side: f32,
    pub focus_active: bool,
    pub focus_area: Option<Vec2>,
    pub flank_target: Option<Vec2>,
    pub reserve_point: Option<Vec2>,
    pub defend_point: Option<Vec2>,
    pub next_decision_tick: u64,
}

impl SimCampaignState {
    pub fn new(advance_to: Vec2, start_centroid: Vec2, next_decision_tick: u64) -> Self {
        let mut dir = advance_to - start_centroid;
        if dir.length_squared() <= 1e-4 {
            dir = Vec2::new(0.0, 1.0);
        } else {
            dir = dir.normalize();
        }
        let perp = Vec2::new(-dir.y, dir.x);
        Self {
            advance_to,
            start_centroid,
            axis_dir: dir,
            axis_perp: perp,
            assault_objective: advance_to,
            support_objective: advance_to - dir * SUPPORT_STANDOFF,
            flank_objective: advance_to + perp * FLANK_OFFSET,
            flank_side: 1.0,
            focus_active: false,
            focus_area: None,
            flank_target: None,
            reserve_point: None,
            defend_point: None,
            next_decision_tick,
        }
    }
}

#[derive(Resource, Default, Debug)]
pub struct SimAiState {
    pub groups: Vec<SimBattleGroup>,
    pub campaigns: BTreeMap<TeamId, SimCampaignState>,
    pub decisions: u32,
    pub orders_issued: u32,
}

/// 与主线兵种目录同口径的战斗群角色映射。
pub fn role_for_kind(kind: UnitKind) -> GroupRole {
    kind.def().group_role
}

/// 玩家手动接管一个小队：显式设置移动目标并禁用 AI 清剿/集结与周期重规划。
pub fn issue_squad_manual_order(
    world: &mut World,
    squad_id: SquadId,
    target: Option<Vec2>,
) -> bool {
    let tick = world.resource::<SimClock>().tick;
    let flow_slot = target
        .filter(|p| p.is_finite())
        .map(|p| world.resource_mut::<SimNav>().reserve_flow_slot(p))
        .unwrap_or(u16::MAX);
    let (first_dense, member_count) = {
        let mut squads = world.resource_mut::<SimSquads>();
        let Some(state) = squads.states.get_mut(squad_id.0 as usize) else {
            return false;
        };
        state.manual_control = true;
        state.order_target = target.filter(|p| p.is_finite());
        state.flow_slot = flow_slot;
        state.cleanup_sweep = None;
        state.reached_dest = false;
        state.attack_move = false;
        state.routing = false;
        state.target = None;
        state.next_refresh = tick;
        (state.first_dense, state.member_count)
    };
    apply_order_to_members(world, first_dense, member_count, target, false, flow_slot);
    true
}

fn apply_order_to_members(
    world: &mut World,
    first_dense: u32,
    member_count: u32,
    target: Option<Vec2>,
    attack_move: bool,
    flow_slot: u16,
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
                orders[idx].target = None;
                orders[idx].charge_order = false;
                let _ = attack_move;
                if orders[idx].state != UnitState::Routing {
                    orders[idx].state = UnitState::Idle;
                }
            }
        }
        base = table_end;
    }
}

fn clamp_to_map(point: Vec2, origin: Vec2, width_m: f32, depth_m: f32) -> Vec2 {
    if !point.is_finite() || width_m <= 0.0 || depth_m <= 0.0 {
        return point;
    }
    let margin_x = 2.0_f32.min(width_m * 0.5);
    let margin_z = 2.0_f32.min(depth_m * 0.5);
    Vec2::new(
        point
            .x
            .clamp(origin.x + margin_x, origin.x + width_m - margin_x),
        point
            .y
            .clamp(origin.y + margin_z, origin.y + depth_m - margin_z),
    )
}

/// 阵营/战斗群周期决策系统（`SimSet::AiDecision`）。
pub fn update_ai(world: &mut World) {
    let started = Instant::now();
    let tick = world.resource::<SimClock>().tick;
    let any_due = {
        let Some(ai) = world.get_resource::<SimAiState>() else {
            return;
        };
        ai.campaigns.values().any(|c| tick >= c.next_decision_tick)
            || ai.groups.iter().any(|g| tick >= g.next_decision_tick)
    };
    if !any_due {
        world.resource_mut::<StageTimings>().ai_ms = 0.0;
        return;
    }
    let (origin, width_m, depth_m) = {
        let nav = world.resource::<SimNav>();
        (
            nav.grid.origin(),
            nav.grid.width() as f32 * nav.grid.cell_size(),
            nav.grid.depth() as f32 * nav.grid.cell_size(),
        )
    };
    let mut updates: Vec<(u32, u32, Option<Vec2>, u16)> = Vec::new();
    world.resource_scope(|world, mut ai: Mut<SimAiState>| {
        world.resource_scope(|world, mut squads: Mut<SimSquads>| {
            world.resource_scope(|world, grid: Mut<EcsAcquireGrid>| {
                let squad_centroid = |st: &crate::resources::SquadEcsState| -> Option<(Vec2, u32)> {
                    let start = st.first_dense as usize;
                    let end = start.saturating_add(st.member_count as usize);
                    if end > grid.dense_pos.len() || start >= end {
                        return None;
                    }
                    let mut sum = Vec2::ZERO;
                    let mut n = 0u32;
                    for d in start..end {
                        if grid.dense_alive.get(d).copied().unwrap_or(0) != 0 {
                            sum += grid.dense_pos[d];
                            n += 1;
                        }
                    }
                    (n > 0).then(|| (sum / n as f32, n))
                };
                // 1) 阵营指挥官刷新（错峰）。
                let mut team_refresh: Vec<TeamId> = ai
                    .campaigns
                    .iter()
                    .filter(|(_, c)| tick >= c.next_decision_tick)
                    .map(|(&t, _)| t)
                    .collect();
                team_refresh.sort_unstable();
                for team in team_refresh {
                    let Some(campaign) = ai.campaigns.get(&team).cloned() else {
                        continue;
                    };
                    let perp = campaign.axis_perp;
                    let dir = campaign.axis_dir;
                    let focus_active = match campaign.focus_area {
                        Some(focus) => squads.states.iter().any(|st| {
                            st.team != team
                                && squad_centroid(st).is_some_and(|(c, _)| {
                                    (c - focus).length_squared()
                                        <= FOCUS_AREA_RADIUS * FOCUS_AREA_RADIUS
                                })
                        }),
                        None => false,
                    };
                    let assault = match (focus_active, campaign.focus_area) {
                        (true, Some(focus)) => focus,
                        _ => campaign.advance_to,
                    };
                    let support = assault - dir * SUPPORT_STANDOFF;
                    let flank = if let Some(explicit) = campaign.flank_target {
                        explicit
                    } else {
                        let mut side_pos = 0.0f32;
                        let mut side_neg = 0.0f32;
                        for st in squads.states.iter() {
                            if st.team == team {
                                continue;
                            }
                            if let Some((c, n)) = squad_centroid(st) {
                                let off = (c - assault).dot(perp);
                                if off > FLANK_MIDLINE_BAND {
                                    side_pos += n as f32;
                                } else if off < -FLANK_MIDLINE_BAND {
                                    side_neg += n as f32;
                                }
                            }
                        }
                        let side = if side_pos <= side_neg { 1.0 } else { -1.0 };
                        assault + perp * (side * FLANK_OFFSET)
                    };
                    let flank_side = {
                        let off = (flank - assault).dot(perp);
                        if off < 0.0 { -1.0 } else { 1.0 }
                    };
                    if let Some(c) = ai.campaigns.get_mut(&team) {
                        c.assault_objective = assault;
                        c.support_objective = support;
                        c.flank_objective = flank;
                        c.flank_side = flank_side;
                        c.focus_active = focus_active;
                        c.next_decision_tick = tick + AI_DECISION_INTERVAL;
                    }
                    ai.decisions = ai.decisions.saturating_add(1);
                }

                // 2) 战斗群刷新（错峰）。
                let group_count = ai.groups.len();
                for gi in 0..group_count {
                    if tick < ai.groups[gi].next_decision_tick {
                        continue;
                    }
                    let team = ai.groups[gi].team;
                    let role = ai.groups[gi].role;
                    let home = ai.groups[gi].home;
                    let Some(campaign) = ai.campaigns.get(&team).cloned() else {
                        ai.groups[gi].next_decision_tick = tick + AI_DECISION_INTERVAL;
                        continue;
                    };
                    let mut sum = Vec2::ZERO;
                    let mut count = 0u32;
                    for &sid in &ai.groups[gi].squads {
                        if let Some(st) = squads.states.get(sid.0 as usize)
                            && let Some((c, n)) = squad_centroid(st)
                        {
                            sum += c * n as f32;
                            count += n;
                        }
                    }
                    let group_centroid = if count > 0 { sum / count as f32 } else { home };
                    let lateral = (home - campaign.start_centroid).dot(campaign.axis_perp);
                    let lane_offset = campaign.axis_perp * lateral;
                    let (desired, objective) = match role {
                        GroupRole::Assault => {
                            let p = campaign.assault_objective + lane_offset;
                            (SimGroupOrder::AttackMove(p), p)
                        }
                        GroupRole::RangedSupport => {
                            let p = campaign.support_objective + lane_offset;
                            (SimGroupOrder::AttackMove(p), p)
                        }
                        GroupRole::Flank => {
                            let p = if campaign.flank_target.is_some() {
                                campaign.flank_objective + lane_offset
                            } else {
                                let group_side = if lateral.abs() > 1.0 {
                                    lateral.signum()
                                } else {
                                    campaign.flank_side
                                };
                                if group_side == campaign.flank_side {
                                    campaign.flank_objective + campaign.axis_perp * lateral
                                } else {
                                    campaign.assault_objective + campaign.axis_perp * lateral
                                }
                            };
                            (SimGroupOrder::AttackMove(p), p)
                        }
                        GroupRole::Reserve => {
                            let mut alive = 0u32;
                            let mut initial = 0u32;
                            for st in squads.states.iter() {
                                if st.team != team {
                                    continue;
                                }
                                initial = initial.saturating_add(st.member_count);
                                if let Some((_, n)) = squad_centroid(st) {
                                    alive = alive.saturating_add(n);
                                }
                            }
                            let ratio = if initial == 0 {
                                1.0
                            } else {
                                alive as f32 / initial as f32
                            };
                            let g = &mut ai.groups[gi];
                            if !g.committed {
                                if g.hold_until == 0 {
                                    g.hold_until = tick + RESERVE_HOLD_TICKS;
                                }
                                if tick >= g.hold_until || ratio < RESERVE_COMMIT_ALIVE_RATIO {
                                    g.committed = true;
                                }
                            }
                            let committed = ai.groups[gi].committed;
                            if committed {
                                let p = campaign.assault_objective + lane_offset;
                                (SimGroupOrder::AttackMove(p), p)
                            } else {
                                let p = campaign.reserve_point.unwrap_or(home);
                                (SimGroupOrder::Hold, p)
                            }
                        }
                        GroupRole::Defend => {
                            let point = campaign.defend_point.unwrap_or(campaign.advance_to);
                            if (group_centroid - point).length_squared()
                                <= DEFEND_ARRIVE_RADIUS * DEFEND_ARRIVE_RADIUS
                            {
                                (SimGroupOrder::Hold, point)
                            } else {
                                (SimGroupOrder::AttackMove(point), point)
                            }
                        }
                    };
                    let objective = clamp_to_map(objective, origin, width_m, depth_m);
                    let desired = match desired {
                        SimGroupOrder::AttackMove(_) => SimGroupOrder::AttackMove(objective),
                        SimGroupOrder::Hold => SimGroupOrder::Hold,
                    };
                    ai.groups[gi].objective = objective;
                    ai.groups[gi].next_decision_tick = tick + AI_DECISION_INTERVAL;
                    let unchanged = ai.groups[gi]
                        .last_order
                        .is_some_and(|prev| prev.close(desired));
                    ai.decisions = ai.decisions.saturating_add(1);
                    if unchanged {
                        continue;
                    }
                    let group_squads = ai.groups[gi].squads.clone();
                    let mut applied = 0u32;
                    let order_target = match desired {
                        SimGroupOrder::Hold => None,
                        SimGroupOrder::AttackMove(p) => Some(p),
                    };
                    let is_attack = matches!(desired, SimGroupOrder::AttackMove(_));
                    for sid in group_squads {
                        let Some(st) = squads.states.get_mut(sid.0 as usize) else {
                            continue;
                        };
                        if st.routing || st.manual_control {
                            continue;
                        }
                        let start = st.first_dense as usize;
                        let end = start.saturating_add(st.member_count as usize);
                        let alive = (start..end.min(grid.dense_alive.len()))
                            .any(|d| grid.dense_alive[d] != 0);
                        if !alive {
                            continue;
                        }
                        // 动态 AI 目标保持直线+NavGrid 滑动转向（大图同步整图流场
                        // 计算成本过高；按需流场槽位保留给显式手动接管目标）。
                        let flow_slot = u16::MAX;
                        st.order_target = order_target;
                        st.flow_slot = flow_slot;
                        st.attack_move = is_attack;
                        st.reached_dest = false;
                        st.cleanup_sweep = None;
                        st.target = None;
                        st.next_refresh = tick;
                        updates.push((st.first_dense, st.member_count, order_target, flow_slot));
                        applied += 1;
                    }
                    if applied > 0 {
                        ai.groups[gi].last_order = Some(desired);
                        ai.orders_issued = ai.orders_issued.saturating_add(applied);
                    }
                }
                for (first_dense, member_count, target, flow_slot) in updates {
                    apply_order_to_members(
                        world,
                        first_dense,
                        member_count,
                        target,
                        true,
                        flow_slot,
                    );
                }
            });
        });
    });
    world.resource_mut::<StageTimings>().ai_ms = started.elapsed().as_secs_f64() * 1000.0;
}
