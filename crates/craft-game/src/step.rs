//! 共享权威模拟步内核：无头 `GameSession` 与窗口后台 worker 共用同一步进流程。
//!
//! 契约要点：
//! - `sim.tick` → 事件分类/计数 → 爆炸地形与导航同步 → 胜负判定只在此处实现；
//! - 新增 `SimEvent` 变体时只需更新 [`classify_event`]，表现层仅做视觉转换；
//! - 不持有任何渲染/表现层依赖，保持确定性语义与既有事件计数、地形补丁行为一致。

use craft_core::TeamId;
use craft_sim::{SimEvent, SimWorld};
use craft_voxel::VoxelWorld;

use crate::rules::resolve_winner;
use crate::scene::VictoryConfig;
use crate::terrain::{TerrainStepOutcome, apply_explosion_events};

/// 一步模拟事件的分类计数。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionEventCounts {
    pub explosions: u32,
    pub deaths: u32,
}

/// 对单条事件做核心分类（新增 `SimEvent` 变体时在此集中归类）。
pub fn classify_event(ev: &SimEvent, counts: &mut SessionEventCounts) {
    match ev {
        SimEvent::Explosion { .. } => counts.explosions += 1,
        SimEvent::UnitDied { .. } => counts.deaths += 1,
        SimEvent::Impact { .. } | SimEvent::Shot { .. } | SimEvent::FireIgnited { .. } => {}
    }
}

/// 对一步内全部事件分类计数。
pub fn classify_events(events: &[SimEvent]) -> SessionEventCounts {
    let mut counts = SessionEventCounts::default();
    for ev in events {
        classify_event(ev, &mut counts);
    }
    counts
}

/// 共享权威单步结果。
#[derive(Clone, Debug, Default)]
pub struct SessionStep {
    /// 本步完成后的累计 tick 计数。
    pub tick_count: u64,
    /// 本步事件分类计数（爆炸/阵亡等）。
    pub events: SessionEventCounts,
    /// 本步地形补丁与导航同步结果。
    pub terrain: TerrainStepOutcome,
    /// 按当前胜负规则计算出的胜者；未分出胜负为 `None`。
    pub winner: Option<TeamId>,
}

/// 推进一个权威模拟步：模拟内部 tick、事件分类计数、爆炸地形/导航同步与胜负判定。
///
/// `events` 为调用方可复用事件缓冲（进入时清空并灌入本步事件）；
/// `tick_count` 与 `terrain_version` 由内核就地推进。
#[allow(clippy::too_many_arguments)]
pub fn step_world(
    sim: &mut SimWorld,
    world: &mut VoxelWorld,
    events: &mut Vec<SimEvent>,
    world_height: usize,
    tick_count: &mut u64,
    terrain_version: &mut u64,
    victory: &VictoryConfig,
    teams: &[TeamId],
) -> SessionStep {
    sim.tick(world);
    *tick_count += 1;
    sim.drain_events(events);
    let counts = classify_events(events);
    let terrain = apply_explosion_events(
        sim,
        world,
        events,
        world_height,
        *tick_count,
        terrain_version,
    );
    let winner = resolve_winner(victory, teams, |team| sim.team_stats(team));
    SessionStep {
        tick_count: *tick_count,
        events: counts,
        terrain,
        winner,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::UnitId;
    use craft_sim::{ProjectileKind, UnitKind};
    use craft_core::Vec3;

    #[test]
    fn classify_events_counts_explosions_and_deaths() {
        let events = vec![
            SimEvent::Impact {
                pos: Vec3::ZERO,
                kind: ProjectileKind::Arrow,
            },
            SimEvent::Explosion {
                pos: Vec3::new(1.0, 2.0, 3.0),
                radius: 4.0,
            },
            SimEvent::UnitDied {
                id: UnitId(7),
                team: TeamId(0),
                kind: UnitKind::Swordsman,
                pos: Vec3::ZERO,
            },
            SimEvent::Shot {
                owner: UnitId(1),
                launch_pitch: 0.5,
            },
            SimEvent::Explosion {
                pos: Vec3::ZERO,
                radius: 1.0,
            },
        ];
        let counts = classify_events(&events);
        assert_eq!(
            counts,
            SessionEventCounts {
                explosions: 2,
                deaths: 1,
            }
        );
        assert_eq!(classify_events(&[]), SessionEventCounts::default());
    }
}
