//! 玩法层共享规则：命令配置转换与胜负判定。
//!
//! 窗口模式与无头会话共用同一套实现，避免规则散落在 `craft-app` 中产生漂移。

use craft_core::{TeamId, Vec2};
use craft_sim::{Formation, Order, Stance, TeamStats};

use crate::scene::{
    FormationConfig, MORALE_COLLAPSE_ALIVE_RATIO, OrderConfig, StanceConfig, VictoryConfig,
};

/// 从场景指令配置中提取目标点（无目标指令返回 `None`）。
pub fn order_target(order: &OrderConfig) -> Option<Vec2> {
    match order {
        OrderConfig::Move(x, z)
        | OrderConfig::AttackMove(x, z)
        | OrderConfig::Charge(x, z)
        | OrderConfig::Retreat(x, z) => Some(Vec2::new(*x, *z)),
        _ => None,
    }
}

/// 模拟指令 → 可序列化回放指令（GUI 选区录制与回放共用）。
pub fn order_to_config(order: &Order) -> OrderConfig {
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

/// 按胜负规则计算当前胜者；尚未分出胜负时返回 `None`。
///
/// `team_stats` 用于按阵营读取存活/初始统计，调用方通常传入 `sim.team_stats`。
pub fn resolve_winner(
    victory: &VictoryConfig,
    teams: &[TeamId],
    mut team_stats: impl FnMut(TeamId) -> TeamStats,
) -> Option<TeamId> {
    match victory {
        VictoryConfig::Annihilation => {
            let alive_teams: Vec<TeamId> = teams
                .iter()
                .copied()
                .filter(|t| team_stats(*t).alive > 0)
                .collect();
            if alive_teams.is_empty() {
                // 同归于尽判首个阵营胜，与 M1 语义保持一致。
                teams.first().copied()
            } else if alive_teams.len() == 1 {
                Some(alive_teams[0])
            } else {
                None
            }
        }
        VictoryConfig::MoraleCollapse => {
            // 一方兵力崩溃即结束；双方同时崩溃时比较存活比例（同比例判首个阵营）。
            let mut standing: Vec<TeamId> = Vec::new();
            let mut surviving: Vec<TeamId> = Vec::new();
            let mut best: Option<(TeamId, f32)> = None;
            for &team in teams {
                let stats = team_stats(team);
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
                Some(standing[0])
            } else if standing.is_empty() {
                match surviving.as_slice() {
                    [] => teams.first().copied(),
                    [only] => Some(*only),
                    _ => best.map(|(team, _)| team),
                }
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::UnitId;

    fn stats(initial: usize, alive: usize) -> TeamStats {
        TeamStats {
            initial,
            alive,
            casualties: initial.saturating_sub(alive),
        }
    }

    #[test]
    fn order_helpers_cover_all_variants() {
        assert_eq!(order_target(&OrderConfig::Move(1.0, 2.0)), Some(Vec2::new(1.0, 2.0)));
        assert_eq!(
            order_target(&OrderConfig::AttackMove(3.0, 4.0)),
            Some(Vec2::new(3.0, 4.0))
        );
        assert_eq!(order_target(&OrderConfig::Charge(5.0, 6.0)), Some(Vec2::new(5.0, 6.0)));
        assert_eq!(
            order_target(&OrderConfig::Retreat(7.0, 8.0)),
            Some(Vec2::new(7.0, 8.0))
        );
        assert_eq!(order_target(&OrderConfig::Hold), None);
        assert_eq!(order_target(&OrderConfig::Stop), None);
        assert_eq!(order_target(&OrderConfig::AttackTarget(9)), None);

        assert_eq!(
            order_to_config(&Order::Move {
                target: Vec2::new(1.0, 2.0)
            }),
            OrderConfig::Move(1.0, 2.0)
        );
        assert_eq!(
            order_to_config(&Order::AttackTarget {
                target: UnitId(3),
            }),
            OrderConfig::AttackTarget(3)
        );
        assert_eq!(
            order_to_config(&Order::SetFormation(Formation::Wedge)),
            OrderConfig::SetFormation(FormationConfig::Wedge)
        );
        assert_eq!(
            order_to_config(&Order::SetStance(Stance::HoldFire)),
            OrderConfig::SetStance(StanceConfig::HoldFire)
        );
    }

    #[test]
    fn resolve_winner_handles_annihilation_and_morale() {
        let teams = [TeamId(0), TeamId(1)];
        let annihilation = VictoryConfig::Annihilation;
        assert_eq!(
            resolve_winner(&annihilation, &teams, |t| match t.0 {
                0 => stats(10, 10),
                _ => stats(10, 10),
            }),
            None
        );
        assert_eq!(
            resolve_winner(&annihilation, &teams, |t| match t.0 {
                0 => stats(10, 0),
                _ => stats(10, 4),
            }),
            Some(TeamId(1))
        );
        assert_eq!(
            resolve_winner(&annihilation, &teams, |_t| stats(10, 0)),
            Some(TeamId(0)),
            "同归于尽判首个阵营胜"
        );

        let morale = VictoryConfig::MoraleCollapse;
        assert_eq!(
            resolve_winner(&morale, &teams, |t| match t.0 {
                0 => stats(10, 1),
                _ => stats(10, 9),
            }),
            Some(TeamId(1))
        );
        assert_eq!(
            resolve_winner(&morale, &teams, |t| match t.0 {
                0 => stats(10, 1),
                _ => stats(10, 0),
            }),
            Some(TeamId(0))
        );
    }
}
