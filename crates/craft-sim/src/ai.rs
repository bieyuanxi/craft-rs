//! 分层 AI：阵营指挥官 → 战斗群 → 小队。
//!
//! - 阵营层（CampaignOrders）负责战役目标：推进、防守、包抄方向、集火区域、预备队集结点；
//! - 战斗群层（BattleGroup）按角色把战役目标转化为具体攻击移动/坚守指令；
//! - 小队层沿用既有 `Order` 执行战术机动与自动索敌；玩家直发指令会接管小队并暂停 AI 控制。
//!
//! 所有更新按 id 错峰分帧执行，固定步长与确定性遍历顺序保证同种子可复现。

use std::time::Instant;

use craft_core::{SquadId, TeamId, Vec2};

use super::{Order, SimWorld};

/// 分层 AI 决策周期（tick，32Hz 下 1 秒）；各战斗群/阵营按 id 错峰到期。
pub(crate) const AI_DECISION_INTERVAL: u64 = 32;
/// 预备队默认集结保持时间（tick，32Hz 下 15 秒），超时或战损过高后投入进攻。
pub(crate) const RESERVE_HOLD_TICKS: u64 = 480;
/// 兵力存活比例低于该值时提前投入预备队。
const RESERVE_COMMIT_ALIVE_RATIO: f32 = 0.55;
/// 集火区域判定半径（m）：区域内出现敌军时优先将其作为主攻目标。
const FOCUS_AREA_RADIUS: f32 = 48.0;
/// 远程支援群位于主攻目标后方的间距（m）。
const SUPPORT_STANDOFF: f32 = 18.0;
/// 包抄目标相对主攻目标的侧向偏移（m）。
const FLANK_OFFSET: f32 = 28.0;
/// 侧翼价值判断：忽略中线附近该宽度内的敌军（m）。
const FLANK_MIDLINE_BAND: f32 = 8.0;
/// 防守群到达防守点判定距离（m），进入后原地坚守。
const DEFEND_ARRIVE_RADIUS: f32 = 8.0;
/// 指令目标变化判定阈值（m），避免每轮决策重复下发相同指令。
const ORDER_TARGET_EPS: f32 = 2.0;

/// 战斗群角色（对应战役目标类别）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum GroupRole {
    /// 主攻推进。
    Assault,
    /// 侧翼包抄。
    Flank,
    /// 远程火力支援（跟随主攻群后方）。
    RangedSupport,
    /// 预备队（先集结待命，择机投入）。
    Reserve,
    /// 防守据点。
    Defend,
}

/// 战斗群编号。
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BattleGroupId(pub u32);

/// 阵营指挥官的战役目标配置。
#[derive(Clone, Debug, PartialEq)]
pub struct CampaignOrders {
    /// 主推进目标点（进攻方向/敌军纵深）。
    pub advance_to: Vec2,
    /// 集火区域：区域内有敌军时优先向该区域集中兵力。
    pub focus_area: Option<Vec2>,
    /// 包抄目标点；None 时由指挥官按敌军两翼薄弱侧自动判定。
    pub flank_target: Option<Vec2>,
    /// 预备队集结点；None 时留在预备队初始位置。
    pub reserve_point: Option<Vec2>,
    /// 防守目标点（Defend 战斗群使用）。
    pub defend_point: Option<Vec2>,
}

impl CampaignOrders {
    /// 仅指定主推进目标的默认战役指令。
    pub fn advance(advance_to: Vec2) -> Self {
        Self {
            advance_to,
            focus_area: None,
            flank_target: None,
            reserve_point: None,
            defend_point: None,
        }
    }
}

/// 一个战斗群：由若干小队组成，受阵营战役目标驱动。
#[derive(Clone, Debug)]
pub struct BattleGroup {
    pub team: TeamId,
    pub role: GroupRole,
    pub squads: Vec<SquadId>,
    /// 当前分配的目标点（供调试/测试观察）。
    pub objective: Vec2,
    /// 战斗群创建时的位置中心（用于保留阵线横向车道，避免各群挤向同一点）。
    pub(crate) home: Vec2,
    /// 各小队相对战斗群中心的初始站位偏移（下发同一目标点时保持群内阵列）。
    pub(crate) squad_offsets: Vec<Vec2>,
    pub(crate) next_decision_tick: u64,
    pub(crate) committed: bool,
    pub(crate) hold_until: u64,
    pub(crate) last_action: Option<GroupAction>,
}

/// 战斗群动作状态（用于变更检测，避免重复下达相同指令）。
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum GroupAction {
    Hold,
    AttackMove(Vec2),
}

/// 阵营层运行时状态（战役目标 + 周期性重算结果）。
#[derive(Clone, Debug)]
pub(crate) struct CampaignRuntime {
    pub(crate) orders: CampaignOrders,
    pub(crate) next_decision_tick: u64,
    /// 创建/更新战役指令时的本阵营单位重心（固定车道基准）。
    pub(crate) start_centroid: Vec2,
    /// 主攻轴单位法向（侧翼判定基准）。
    pub(crate) axis_dir: Vec2,
    pub(crate) axis_perp: Vec2,
    /// 指挥官本轮计算出的主攻/支援/包抄目标。
    pub(crate) assault_objective: Vec2,
    pub(crate) support_objective: Vec2,
    pub(crate) flank_objective: Vec2,
    /// 判定出的敌军较薄弱侧：+1 或 -1（沿 axis_perp 方向）。
    pub(crate) flank_side: f32,
    /// 当前集火区域是否处于激活状态。
    pub(crate) focus_active: bool,
}

/// 分层 AI 性能统计（HUD / 无头报告可见）。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct AiStats {
    /// 已执行的阵营/战斗群决策次数。
    pub decisions: u32,
    /// 累计向小队下发的指令条数。
    pub orders_issued: u32,
    /// 最近一次 AI 决策批次耗时（微秒）。
    pub last_us: u32,
    /// 观测到的最大 AI 决策批次耗时（微秒）。
    pub max_us: u32,
}

/// 默认按兵种目录推断战斗群角色（场景自动编组使用）。
pub fn default_group_role(kind: super::UnitKind) -> GroupRole {
    kind.def().group_role
}

fn action_close(a: GroupAction, b: GroupAction) -> bool {
    match (a, b) {
        (GroupAction::Hold, GroupAction::Hold) => true,
        (GroupAction::AttackMove(p), GroupAction::AttackMove(q)) => {
            (p - q).length_squared() <= ORDER_TARGET_EPS * ORDER_TARGET_EPS
        }
        _ => false,
    }
}

impl SimWorld {
    /// 创建/更新阵营的战役目标；立即计算一次主攻/支援/包抄目标用于首批战斗群决策。
    pub fn set_campaign_orders(&mut self, team: TeamId, orders: CampaignOrders) {
        let (centroid, axis_dir, axis_perp) = self.campaign_frame(team, orders.advance_to);
        let stagger = AI_DECISION_INTERVAL + (u64::from(team.0) * (AI_DECISION_INTERVAL / 2)) % AI_DECISION_INTERVAL;
        let runtime = CampaignRuntime {
            assault_objective: orders.advance_to,
            support_objective: orders.advance_to - axis_dir * SUPPORT_STANDOFF,
            flank_objective: orders.advance_to + axis_perp * FLANK_OFFSET,
            flank_side: 1.0,
            focus_active: false,
            orders,
            next_decision_tick: self.tick_index + stagger,
            start_centroid: centroid,
            axis_dir,
            axis_perp,
        };
        self.campaigns.insert(team, runtime);
        self.refresh_campaign(team);
    }

    /// 将若干小队编为战斗群；编入后由 AI 接管（清除玩家手动接管标记）。
    pub fn create_battle_group(
        &mut self,
        team: TeamId,
        role: GroupRole,
        squads: Vec<SquadId>,
    ) -> BattleGroupId {
        let mut valid = Vec::with_capacity(squads.len());
        for sid in squads {
            if let Some(sq) = self.squads.get_mut(sid.0 as usize)
                && sq.team == team
            {
                sq.manual_control = false;
                valid.push(sid);
            }
        }
        for &sid in &valid {
            self.clear_squad_manual_overrides(sid);
        }
        let home = self.group_centroid(&valid);
        let squad_offsets: Vec<Vec2> = valid
            .iter()
            .map(|&sid| {
                self.squads
                    .get(sid.0 as usize)
                    .and_then(|sq| self.squad_alive_centroid(sq))
                    .map(|(c, _)| c - home)
                    .unwrap_or(Vec2::ZERO)
            })
            .collect();
        let id = BattleGroupId(self.battle_groups.len() as u32);
        self.battle_groups.push(BattleGroup {
            team,
            role,
            squads: valid,
            objective: home,
            home,
            squad_offsets,
            next_decision_tick: u64::from(id.0) % AI_DECISION_INTERVAL,
            committed: false,
            hold_until: 0,
            last_action: None,
        });
        id
    }

    /// 玩家指令干预后，将指定小队重新交还 AI 控制（强制所在战斗群下次决策重发指令）。
    pub fn resume_squad_ai(&mut self, squad: SquadId) {
        if let Some(sq) = self.squads.get_mut(squad.0 as usize) {
            sq.manual_control = false;
        }
        self.clear_squad_manual_overrides(squad);
        for g in &mut self.battle_groups {
            if g.squads.contains(&squad) {
                g.last_action = None;
            }
        }
    }

    /// 小队当前是否由 AI 控制（未被玩家指令接管）。
    pub fn squad_is_ai_controlled(&self, squad: SquadId) -> Option<bool> {
        self.squads
            .get(squad.0 as usize)
            .map(|sq| !sq.manual_control)
    }

    /// 小队当前指令（调试/测试用）。
    pub fn squad_order(&self, squad: SquadId) -> Option<&Order> {
        self.squads.get(squad.0 as usize).and_then(|sq| sq.order.as_ref())
    }

    pub fn battle_groups(&self) -> &[BattleGroup] {
        &self.battle_groups
    }

    pub fn battle_group_centroid(&self, group_idx: usize) -> Vec2 {
        self.battle_groups
            .get(group_idx)
            .map(|g| self.group_centroid(&g.squads))
            .unwrap_or(Vec2::ZERO)
    }

    pub fn ai_stats(&self) -> AiStats {
        self.ai_stats
    }

    /// 查询阵营指挥官当前计算出的战役目标（调试面板/测试用）。
    pub fn campaign_objectives(&self, team: TeamId) -> Option<(Vec2, Vec2, Vec2, f32, bool)> {
        self.campaigns.get(&team).map(|c| {
            (
                c.assault_objective,
                c.support_objective,
                c.flank_objective,
                c.flank_side,
                c.focus_active,
            )
        })
    }

    /// 每 tick 入口调用：错峰刷新到期的阵营指挥官与战斗群。
    pub(crate) fn update_hierarchy_ai(&mut self, tick_index: u64) {
        if self.campaigns.is_empty() && self.battle_groups.is_empty() {
            return;
        }
        let teams: Vec<TeamId> = self.campaigns.keys().copied().collect();
        let mut any_due = false;
        for &team in &teams {
            if self
                .campaigns
                .get(&team)
                .is_some_and(|c| tick_index >= c.next_decision_tick)
            {
                any_due = true;
                break;
            }
        }
        if !any_due {
            any_due = self
                .battle_groups
                .iter()
                .any(|g| tick_index >= g.next_decision_tick);
        }
        if !any_due {
            return;
        }
        let start = Instant::now();
        for team in teams {
            let due = self
                .campaigns
                .get(&team)
                .is_some_and(|c| tick_index >= c.next_decision_tick);
            if due {
                self.refresh_campaign(team);
                if let Some(c) = self.campaigns.get_mut(&team) {
                    c.next_decision_tick = tick_index + AI_DECISION_INTERVAL;
                }
                self.ai_stats.decisions = self.ai_stats.decisions.saturating_add(1);
            }
        }
        for gi in 0..self.battle_groups.len() {
            if tick_index >= self.battle_groups[gi].next_decision_tick {
                self.refresh_battle_group(gi, tick_index);
                self.battle_groups[gi].next_decision_tick = tick_index + AI_DECISION_INTERVAL;
                self.ai_stats.decisions = self.ai_stats.decisions.saturating_add(1);
            }
        }
        let us = start.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
        self.ai_stats.last_us = us;
        self.ai_stats.max_us = self.ai_stats.max_us.max(us);
    }

    /// 预测未来 `horizon` tick 内即将到期战斗群的指令目标点（只读，不修改 AI 状态）。
    /// 仅用于流场投机预取候选；若预测与真实下发不一致只浪费一次后台计算，不影响模拟。
    pub(crate) fn predict_battle_group_order_points(
        &self,
        tick_index: u64,
        horizon: u64,
        predicted_due: &mut Vec<u64>,
    ) -> Vec<Vec2> {
        let mut out = Vec::new();
        let end = tick_index.saturating_add(horizon);
        if predicted_due.len() < self.battle_groups.len() {
            predicted_due.resize(self.battle_groups.len(), u64::MAX);
        }
        for (gi, g) in self.battle_groups.iter().enumerate() {
            let due = g.next_decision_tick;
            if due <= tick_index || due > end {
                continue;
            }
            if predicted_due[gi] == due {
                continue;
            }
            let Some(rt) = self.campaigns.get(&g.team) else {
                continue;
            };
            // 若阵营指挥官在战斗群决策前会先刷新目标，当前战役状态可能过期，跳过等待刷新。
            if rt.next_decision_tick <= due {
                continue;
            }
            let lateral = (g.home - rt.start_centroid).dot(rt.axis_perp);
            let lane_offset = rt.axis_perp * lateral;
            let point = match g.role {
                GroupRole::Assault => rt.assault_objective + lane_offset,
                GroupRole::RangedSupport => rt.support_objective + lane_offset,
                GroupRole::Flank => {
                    if rt.orders.flank_target.is_some() {
                        rt.flank_objective + lane_offset
                    } else {
                        let group_side = if lateral.abs() > 1.0 {
                            lateral.signum()
                        } else {
                            rt.flank_side
                        };
                        if group_side == rt.flank_side {
                            rt.flank_objective + rt.axis_perp * lateral
                        } else {
                            rt.assault_objective + rt.axis_perp * lateral
                        }
                    }
                }
                GroupRole::Reserve => {
                    let stats = self.team_stats(g.team);
                    let ratio = if stats.initial == 0 {
                        1.0
                    } else {
                        stats.alive as f32 / stats.initial as f32
                    };
                    let hold_until = if g.hold_until == 0 {
                        due.saturating_add(RESERVE_HOLD_TICKS)
                    } else {
                        g.hold_until
                    };
                    let committed =
                        g.committed || due >= hold_until || ratio < RESERVE_COMMIT_ALIVE_RATIO;
                    if !committed {
                        continue;
                    }
                    rt.assault_objective + lane_offset
                }
                GroupRole::Defend => {
                    let point = rt.orders.defend_point.unwrap_or(rt.orders.advance_to);
                    let group_alive = self.group_centroid(&g.squads);
                    let centroid = if self.group_has_alive(&g.squads) {
                        group_alive
                    } else {
                        g.home
                    };
                    if (centroid - point).length_squared()
                        <= DEFEND_ARRIVE_RADIUS * DEFEND_ARRIVE_RADIUS
                    {
                        continue;
                    }
                    point
                }
            };
            let objective = self.clamp_group_objective(gi, point);
            out.push(self.clamp_to_map(objective));
            predicted_due[gi] = due;
        }
        out
    }

    /// 计算阵营主攻轴与固定车道基准重心。
    fn campaign_frame(&self, team: TeamId, advance_to: Vec2) -> (Vec2, Vec2, Vec2) {
        let mut sum = Vec2::ZERO;
        let mut weight = 0.0f32;
        for sq in &self.squads {
            if sq.team != team {
                continue;
            }
            if let Some((c, n)) = self.squad_alive_centroid(sq) {
                sum += c * n as f32;
                weight += n as f32;
            }
        }
        let centroid = if weight > 0.0 {
            sum / weight
        } else {
            advance_to
        };
        let mut dir = advance_to - centroid;
        if dir.length_squared() <= 1e-4 {
            dir = Vec2::new(0.0, 1.0);
        } else {
            dir = dir.normalize();
        }
        let perp = Vec2::new(-dir.y, dir.x);
        (centroid, dir, perp)
    }

    /// 阵营指挥官刷新：评估集火区域、敌军两翼薄弱侧与支援/包抄目标。
    fn refresh_campaign(&mut self, team: TeamId) {
        let Some(rt) = self.campaigns.get(&team).cloned() else {
            return;
        };
        let orders = &rt.orders;
        let perp = rt.axis_perp;
        let dir = rt.axis_dir;

        // 集火区域：区域内存在敌军则把主攻目标切到该区域。
        let focus_active = match orders.focus_area {
            Some(focus) => {
                let mut found = false;
                for sq in &self.squads {
                    if sq.team == team {
                        continue;
                    }
                    if let Some((c, _)) = self.squad_alive_centroid(sq)
                        && (c - focus).length_squared() <= FOCUS_AREA_RADIUS * FOCUS_AREA_RADIUS
                    {
                        found = true;
                        break;
                    }
                }
                found
            }
            None => false,
        };
        let assault_objective = match (focus_active, orders.focus_area) {
            (true, Some(focus)) => focus,
            _ => orders.advance_to,
        };
        let support_objective = assault_objective - dir * SUPPORT_STANDOFF;

        // 侧翼价值判断：统计主攻目标两侧敌军质量，优先包抄薄弱侧。
        let flank_target = orders.flank_target.unwrap_or_else(|| {
            let mut side_pos = 0.0f32;
            let mut side_neg = 0.0f32;
            for sq in &self.squads {
                if sq.team == team {
                    continue;
                }
                if let Some((c, n)) = self.squad_alive_centroid(sq) {
                    let offset = (c - assault_objective).dot(perp);
                    if offset > FLANK_MIDLINE_BAND {
                        side_pos += n as f32;
                    } else if offset < -FLANK_MIDLINE_BAND {
                        side_neg += n as f32;
                    }
                }
            }
            let side = if side_pos <= side_neg { 1.0 } else { -1.0 };
            assault_objective + perp * (side * FLANK_OFFSET)
        });
        let flank_side = if let Some(explicit) = orders.flank_target {
            let off = (explicit - assault_objective).dot(perp);
            if off < 0.0 { -1.0 } else { 1.0 }
        } else {
            // 与自动判定保持一致的薄弱侧符号（用于战斗群侧翼加成）。
            let off = (flank_target - assault_objective).dot(perp);
            if off < 0.0 { -1.0 } else { 1.0 }
        };

        if let Some(rt) = self.campaigns.get_mut(&team) {
            rt.assault_objective = assault_objective;
            rt.support_objective = support_objective;
            rt.flank_objective = flank_target;
            rt.flank_side = flank_side;
            rt.focus_active = focus_active;
        }
    }

    /// 战斗群刷新：把角色/战役目标转换为具体小队指令，仅在目标变化时下发。
    fn refresh_battle_group(&mut self, gi: usize, tick_index: u64) {
        let (team, role, home) = {
            let g = &self.battle_groups[gi];
            (g.team, g.role, g.home)
        };
        let Some(rt) = self.campaigns.get(&team).cloned() else {
            return;
        };
        let group_alive = self.group_centroid(&self.battle_groups[gi].squads);
        let group_centroid = if self.group_has_alive(&self.battle_groups[gi].squads) {
            group_alive
        } else {
            home
        };
        let lateral = (home - rt.start_centroid).dot(rt.axis_perp);
        let lane_offset = rt.axis_perp * lateral;

        let (desired, objective) = match role {
            GroupRole::Assault => (
                GroupAction::AttackMove(rt.assault_objective + lane_offset),
                rt.assault_objective + lane_offset,
            ),
            GroupRole::RangedSupport => (
                GroupAction::AttackMove(rt.support_objective + lane_offset),
                rt.support_objective + lane_offset,
            ),
            GroupRole::Flank => {
                let p = if rt.orders.flank_target.is_some() {
                    rt.flank_objective + lane_offset
                } else {
                    let group_side = if lateral.abs() > 1.0 {
                        lateral.signum()
                    } else {
                        rt.flank_side
                    };
                    if group_side == rt.flank_side {
                        // 与指挥官判定薄弱侧一致：沿本群车道前出包抄。
                        rt.flank_objective + rt.axis_perp * lateral
                    } else {
                        // 另一翼保持自身车道推进，由主攻/支援群配合。
                        rt.assault_objective + rt.axis_perp * lateral
                    }
                };
                (GroupAction::AttackMove(p), p)
            }
            GroupRole::Reserve => {
                let stats = self.team_stats(team);
                let ratio = if stats.initial == 0 {
                    1.0
                } else {
                    stats.alive as f32 / stats.initial as f32
                };
                let g = &mut self.battle_groups[gi];
                if !g.committed {
                    if g.hold_until == 0 {
                        g.hold_until = tick_index + RESERVE_HOLD_TICKS;
                    }
                    if tick_index >= g.hold_until || ratio < RESERVE_COMMIT_ALIVE_RATIO {
                        g.committed = true;
                    }
                }
                if self.battle_groups[gi].committed {
                    (
                        GroupAction::AttackMove(rt.assault_objective + lane_offset),
                        rt.assault_objective + lane_offset,
                    )
                } else {
                    let point = rt.orders.reserve_point.unwrap_or(home);
                    (GroupAction::Hold, point)
                }
            }
            GroupRole::Defend => {
                // 防守点/预备队点由指挥官明确指定，不做横向车道偏移。
                let point = rt.orders.defend_point.unwrap_or(rt.orders.advance_to);
                if (group_centroid - point).length_squared()
                    <= DEFEND_ARRIVE_RADIUS * DEFEND_ARRIVE_RADIUS
                {
                    (GroupAction::Hold, point)
                } else {
                    (GroupAction::AttackMove(point), point)
                }
            }
        };

        // 约束战斗群目标点，保证群内所有小队偏移与阵型槽位都落在地图内：
        // 侧翼群在自身车道基础上再叠加 FLANK_OFFSET 时，外侧翼很容易越过地图边界；
        // 若不夹紧，单位会朝界外目标滑向边界并沿边滞留，无法进入正面交战。
        let objective = self.clamp_group_objective(gi, objective);
        let desired = match desired {
            GroupAction::AttackMove(_) => GroupAction::AttackMove(objective),
            GroupAction::Hold => GroupAction::Hold,
        };
        self.battle_groups[gi].objective = objective;
        let unchanged = self.battle_groups[gi]
            .last_action
            .is_some_and(|prev| action_close(prev, desired));
        if unchanged {
            return;
        }
        let order = match desired {
            GroupAction::Hold => Order::Hold,
            GroupAction::AttackMove(target) => Order::AttackMove { target },
        };
        let squad_count = self.battle_groups[gi].squads.len();
        let offsets = self.battle_groups[gi].squad_offsets.clone();
        let mut applied = 0u32;
        for si in 0..squad_count {
            let sid = self.battle_groups[gi].squads[si];
            let Some(sq) = self.squads.get(sid.0 as usize) else {
                continue;
            };
            // 溃逃小队不执行进攻指令（避免 AI 指令廉价打断溃逃）；玩家接管的小队由玩家控制。
            if sq.routing || sq.manual_control {
                continue;
            }
            if !self.squad_has_alive(sid) {
                continue;
            }
            let offset = offsets.get(si).copied().unwrap_or(Vec2::ZERO);
            self.apply_squad_order_with_offset(sid, &order, offset);
            applied += 1;
        }
        if applied > 0 {
            self.battle_groups[gi].last_action = Some(desired);
            self.ai_stats.orders_issued = self.ai_stats.orders_issued.saturating_add(applied);
        }
    }

    /// 将战斗群目标夹到地图可活动范围内，并按群内小队偏移 + 阵型槽位外扩预留边距，
    /// 确保 `objective + squad_offset + slot_offset` 不会越出地图导致单位贴边滞留。
    fn clamp_group_objective(&self, gi: usize, point: Vec2) -> Vec2 {
        if !point.is_finite() {
            return point;
        }
        let cell = self.nav_grid.cell_size();
        let width = self.nav_grid.width() as f32 * cell;
        let depth = self.nav_grid.depth() as f32 * cell;
        if !cell.is_finite()
            || cell <= 0.0
            || !width.is_finite()
            || !depth.is_finite()
            || width <= 0.0
            || depth <= 0.0
        {
            return point;
        }
        let origin = self.nav_grid.origin();
        let mut margin_x = 2.0_f32.min(width * 0.5);
        let mut margin_z = 2.0_f32.min(depth * 0.5);
        if let Some(g) = self.battle_groups.get(gi) {
            for (si, &sid) in g.squads.iter().enumerate() {
                let Some(sq) = self.squads.get(sid.0 as usize) else {
                    continue;
                };
                let mut has_alive = false;
                let mut slot_x = 0.0_f32;
                let mut slot_z = 0.0_f32;
                for &mid in &sq.members {
                    let Some(u) = self.units.get(mid.0 as usize) else {
                        continue;
                    };
                    if !u.alive {
                        continue;
                    }
                    has_alive = true;
                    slot_x = slot_x.max(u.slot_offset.x.abs());
                    slot_z = slot_z.max(u.slot_offset.y.abs());
                }
                if !has_alive {
                    continue;
                }
                let off = g.squad_offsets.get(si).copied().unwrap_or(Vec2::ZERO);
                let radius = sq.radius.max(0.0);
                margin_x = margin_x.max(2.0 + off.x.abs() + slot_x + radius);
                margin_z = margin_z.max(2.0 + off.y.abs() + slot_z + radius);
            }
        }
        margin_x = margin_x.min(width * 0.5);
        margin_z = margin_z.min(depth * 0.5);
        Vec2::new(
            point.x.clamp(origin.x + margin_x, origin.x + width - margin_x),
            point.y.clamp(origin.y + margin_z, origin.y + depth - margin_z),
        )
    }

    fn squad_has_alive(&self, sid: SquadId) -> bool {
        self.squads.get(sid.0 as usize).is_some_and(|sq| {
            sq.members.iter().any(|id| {
                self.units
                    .get(id.0 as usize)
                    .is_some_and(|u| u.alive)
            })
        })
    }

    fn group_has_alive(&self, squads: &[SquadId]) -> bool {
        squads.iter().any(|&sid| self.squad_has_alive(sid))
    }

    /// 存活成员位置重心与人数。
    fn squad_alive_centroid(&self, sq: &super::Squad) -> Option<(Vec2, usize)> {
        let mut sum = Vec2::ZERO;
        let mut count = 0usize;
        for id in &sq.members {
            if let Some(u) = self.units.get(id.0 as usize)
                && u.alive
            {
                sum += Vec2::new(u.pos.x, u.pos.z);
                count += 1;
            }
        }
        if count == 0 {
            None
        } else {
            Some((sum / count as f32, count))
        }
    }

    fn group_centroid(&self, squads: &[SquadId]) -> Vec2 {
        let mut sum = Vec2::ZERO;
        let mut weight = 0.0;
        for &sid in squads {
            let Some(sq) = self.squads.get(sid.0 as usize) else {
                continue;
            };
            if let Some((c, n)) = self.squad_alive_centroid(sq) {
                sum += c * n as f32;
                weight += n as f32;
            }
        }
        if weight > 0.0 {
            sum / weight
        } else {
            Vec2::ZERO
        }
    }
}
