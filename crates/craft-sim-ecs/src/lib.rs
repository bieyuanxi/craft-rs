//! Craft-rs ECS v3 模拟侧原型（Phase 0 骨架，issue #138）。
//!
//! 目标：验证“稳定热组件 Table + 稀有 SparseSet/侧表 + 显式 Schedule + 确定性热内核边界”
//! 的 Bevy ECS 数据模型；本 crate 只依赖模块化 Bevy ECS/App，不依赖渲染、winit 或 `craft-sim`。
//!
//! Phase 0 仅提供组件/资源/Schedule 骨架与机制单测；Movement/Separation 生产内核接入与
//! 与主线的 A/B 留给 Phase 1（详见 `docs/design/ecs-v3.md`）。

pub mod components;
pub mod resources;
pub mod schedule;

use bevy_app::{App, Plugin};
use bevy_ecs::prelude::*;
use bevy_ecs::schedule::{LogLevel, ScheduleBuildSettings};
use craft_core::{TeamId, UnitId, Vec3};
use craft_sim_kernel::UnitKind;

pub use components::{
    Burning, HorseArcherState, RoseKnightSkill, SimCombat, SimHealth, SimIdentity, SimLod,
    SimMotion, SimOrderState, SimPose, SkirmisherState,
};
pub use resources::{
    ECS_STATE_HASH_VERSION, EcsSnapshotBuffer, EcsUnitSnapshot, SimClock, SimIndex, hash_snapshots,
};
pub use schedule::{SimSet, SimTick};

/// ECS v3 核心插件：注册资源、显式阶段链、歧义检测与 Phase 0 基础系统。
pub struct EcsSimPlugin;

impl Plugin for EcsSimPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SimClock>()
            .init_resource::<SimIndex>()
            .init_resource::<EcsSnapshotBuffer>();
        app.init_schedule(SimTick);
        app.configure_sets(
            SimTick,
            (
                SimSet::TickBegin,
                SimSet::AiDecision,
                SimSet::ValidateTargets,
                SimSet::Acquire,
                SimSet::Movement,
                SimSet::Separation,
                SimSet::Combat,
                SimSet::Projectile,
                SimSet::Fire,
                SimSet::Snapshot,
                SimSet::TickEnd,
            )
                .chain(),
        );
        if let Some(schedule) = app.get_schedule_mut(SimTick) {
            schedule.set_build_settings(ScheduleBuildSettings {
                ambiguity_detection: LogLevel::Error,
                hierarchy_detection: LogLevel::Error,
                ..Default::default()
            });
        }
        app.add_systems(SimTick, tick_begin.in_set(SimSet::TickBegin));
        app.add_systems(SimTick, snapshot_units.in_set(SimSet::Snapshot));
    }
}

/// 固定 tick 开始：推进 tick 计数（不读取墙钟）。
pub fn tick_begin(mut clock: ResMut<SimClock>) {
    clock.tick = clock.tick.wrapping_add(1);
}

/// Phase 0 快照系统：读取稳定热组件，按 `SimId` 升序生成 v3 快照与哈希。
///
/// 仅读取 Table 热组件；`Burning` 等 SparseSet 能力状态不进入该热查询，
/// 避免 SparseSet 导致查询失去连续列迭代优势。
pub fn snapshot_units(
    query: Query<(&SimIdentity, &SimPose, &SimHealth, &SimOrderState, &SimLod)>,
    mut out: ResMut<EcsSnapshotBuffer>,
) {
    out.units.clear();
    out.units.reserve(query.iter().len());
    for (identity, pose, health, order, lod) in &query {
        out.units.push(EcsUnitSnapshot {
            id: identity.sim_id,
            team: identity.team,
            kind: identity.kind,
            pos: pose.pos,
            yaw: pose.yaw,
            hp: health.hp,
            state: order.state,
            lod_stride: lod.stride,
            lod_phase: lod.phase,
        });
    }
    out.units.sort_unstable_by_key(|s| s.id.0);
    out.state_hash = hash_snapshots(&out.units);
}

/// 创建一个标准热组件组合的单位并登记 `SimId` → `Entity` 索引。
pub fn spawn_unit(
    world: &mut World,
    sim_id: UnitId,
    team: TeamId,
    kind: UnitKind,
    pos: Vec3,
    yaw: f32,
) -> Entity {
    let stats = kind.default_stats();
    let entity = world
        .spawn((
            SimIdentity {
                sim_id,
                team,
                kind,
                radius: stats.radius,
            },
            SimPose { pos, yaw },
            SimMotion::default(),
            SimOrderState::default(),
            SimHealth { hp: stats.max_hp },
            SimCombat::default(),
            SimLod::default(),
        ))
        .id();
    world.resource_mut::<SimIndex>().insert(sim_id, entity);
    entity
}

/// 手动推进一个固定模拟 tick（Phase 0：运行 `SimTick` Schedule 并生成快照）。
pub fn step_fixed_tick(world: &mut World) {
    world.run_schedule(SimTick);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_app::App;

    fn test_app() -> App {
        let mut app = App::new();
        app.add_plugins(EcsSimPlugin);
        app
    }

    #[test]
    fn schedule_runs_fixed_ticks_and_snapshot_hash_is_repeatable() {
        fn run() -> (u64, u64, Vec<u32>) {
            let mut app = test_app();
            let world = app.world_mut();
            spawn_unit(
                world,
                UnitId(2),
                TeamId(1),
                UnitKind::Archer,
                Vec3::new(4.0, 0.0, 2.0),
                0.25,
            );
            spawn_unit(
                world,
                UnitId(0),
                TeamId(0),
                UnitKind::Swordsman,
                Vec3::new(0.0, 0.0, 0.0),
                0.0,
            );
            spawn_unit(
                world,
                UnitId(1),
                TeamId(1),
                UnitKind::Cavalry,
                Vec3::new(2.0, 0.0, 1.0),
                1.0,
            );
            for _ in 0..3 {
                step_fixed_tick(world);
            }
            let tick = world.resource::<SimClock>().tick;
            let snap = world.resource::<EcsSnapshotBuffer>();
            let ids = snap.units.iter().map(|s| s.id.0).collect();
            (tick, snap.state_hash, ids)
        }

        let a = run();
        let b = run();
        assert_eq!(a.0, 3, "三次固定 tick 应推进到 tick=3");
        assert_eq!(a.1, b.1, "相同初始状态重复运行必须生成相同 v3 哈希");
        assert_eq!(a.2, vec![0, 1, 2], "快照必须按 SimId 升序输出");
    }

    #[test]
    fn sparse_ability_components_keep_hot_table_layout() {
        let mut app = test_app();
        let entity = {
            let world = app.world_mut();
            spawn_unit(
                world,
                UnitId(0),
                TeamId(0),
                UnitKind::Swordsman,
                Vec3::ZERO,
                0.0,
            )
        };
        let world = app.world_mut();
        let hot_table = world.entity(entity).location().table_id;

        world.entity_mut(entity).insert((
            Burning {
                remaining: 2.0,
                burn_ratio: 0.5,
            },
            RoseKnightSkill {
                spin_progress: 0.0,
                heavy_strike_ready: false,
            },
        ));
        assert_eq!(
            world.entity(entity).location().table_id,
            hot_table,
            "SparseSet 稀有组件不应改变单位的热 Table 布局"
        );
        assert!(world.get::<Burning>(entity).is_some());

        world.entity_mut(entity).remove::<Burning>();
        assert_eq!(
            world.entity(entity).location().table_id,
            hot_table,
            "移除 SparseSet 稀有组件后热 Table 仍保持不变"
        );
    }

    #[test]
    fn sparse_abilities_can_be_queried_without_touching_base_snapshot() {
        let mut app = test_app();
        let world = app.world_mut();
        let e0 = spawn_unit(
            world,
            UnitId(0),
            TeamId(0),
            UnitKind::Swordsman,
            Vec3::ZERO,
            0.0,
        );
        let _e1 = spawn_unit(
            world,
            UnitId(1),
            TeamId(0),
            UnitKind::Archer,
            Vec3::new(1.0, 0.0, 0.0),
            0.0,
        );
        world.entity_mut(e0).insert(Burning {
            remaining: 1.0,
            burn_ratio: 1.0,
        });
        step_fixed_tick(world);
        let snapshot = world.resource::<EcsSnapshotBuffer>();
        assert_eq!(snapshot.units.len(), 2);
        assert_eq!(snapshot.units[0].id, UnitId(0));
        assert_eq!(snapshot.units[1].id, UnitId(1));

        let burning_count = world
            .query_filtered::<Entity, With<Burning>>()
            .iter(world)
            .count();
        assert_eq!(burning_count, 1);
    }
}
