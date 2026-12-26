//! Craft-rs ECS v3 模拟侧原型（Phase 0 骨架，issue #138）。
//!
//! 目标：验证“稳定热组件 Table + 稀有 SparseSet/侧表 + 显式 Schedule + 确定性热内核边界”
//! 的 Bevy ECS 数据模型；本 crate 只依赖模块化 Bevy ECS/App，不依赖渲染、winit 或 `craft-sim`。
//!
//! Phase 0 仅提供组件/资源/Schedule 骨架与机制单测；Movement/Separation 生产内核接入与
//! 与主线的 A/B 留给 Phase 1（详见 `docs/design/ecs-v3.md`）。

pub mod abilities;
pub mod acquire;
pub mod arrows;
pub mod ai;
pub mod combat;
pub mod components;
pub mod fire;
pub mod movement;
pub mod orders;
pub mod projectile;
pub mod resources;
pub mod scene;
pub mod schedule;
pub mod separation;
pub mod skirmish;
pub mod state_hash;
pub mod terrain;

use bevy_app::{App, Plugin};
use bevy_ecs::prelude::*;
use bevy_ecs::schedule::{LogLevel, ScheduleBuildSettings};
use craft_core::{SquadId, TeamId, UnitId, Vec2, Vec3};
use craft_sim_kernel::{AttackPhase, UnitKind, WeaponMode};

pub use abilities::{SpecialScratch, special_combat_system};
pub use arrows::{ArrowLaunch, ArrowShotFx, ScheduledArrow, SimArrowShots};
pub use acquire::{EcsAcquireGrid, acquire_targets};
pub use ai::{SimAiState, SimBattleGroup, issue_squad_manual_order, role_for_kind};
pub use combat::{CombatScratch, DamageQueue, SimProjectile, SimProjectiles, combat_system};
pub use components::{
    Burning, HorseArcherState, ManualAttackTarget, RoseKnightSkill, SimCombat, SimHealth,
    SimIdentity, SimLod, SimMotion, SimOrderState, SimPose, SkirmisherState,
};
pub use orders::{
    Formation, OrderMode, SquadOrder, Stance, formation_offsets, issue_order, issue_squad_order,
};
pub use projectile::projectile_system;
pub use resources::{
    ECS_STATE_HASH_VERSION, EcsSnapshotBuffer, EcsUnitSnapshot, FlowPrefetchMetrics, SimClock,
    SimDenseIndex, SimFirePatch, SimFireState, SimFlowPrefetch, SimIndex, SimNav, SimParams,
    SimPool, SimSpecialUnits, SimSquads, SimTerrain, SimTerrainDigest, SimTerrainEvents,
    SimEventBuffer, SimTerrainPatchBuffer, SnapshotExtras, SnapshotScratch, SquadEcsState,
    StageTimings, StateHasher, hash_snapshots, hash_world_state,
};
pub use scene::{SceneConfig, SceneSetupStats, load_scene, parse_scene, setup_scene};
pub use schedule::{SimSet, SimTick};
pub use separation::SepScratch;
pub use state_hash::update_state_hash;

/// ECS v3 核心插件：注册资源、显式阶段链、歧义检测与垂直切片系统。
pub struct EcsSimPlugin {
    pub workers: usize,
}

impl EcsSimPlugin {
    pub fn new(workers: usize) -> Self {
        Self { workers }
    }
}

impl Default for EcsSimPlugin {
    fn default() -> Self {
        Self::new(4)
    }
}

impl Plugin for EcsSimPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SimClock>()
            .init_resource::<SimIndex>()
            .init_resource::<EcsSnapshotBuffer>()
            .init_resource::<StageTimings>()
            .init_resource::<SepScratch>()
            .init_resource::<SimParams>()
            .init_resource::<SimDenseIndex>()
            .init_resource::<SimSquads>()
            .init_resource::<EcsAcquireGrid>()
            .init_resource::<DamageQueue>()
            .init_resource::<CombatScratch>()
            .init_resource::<SpecialScratch>()
            .init_resource::<SimProjectiles>()
            .init_resource::<arrows::SimArrowShots>()
            .init_resource::<SimFireState>()
            .init_resource::<SimSpecialUnits>()
            .init_resource::<SimTerrain>()
            .init_resource::<SimTerrainEvents>()
            .init_resource::<SimTerrainDigest>()
            .init_resource::<SimEventBuffer>()
            .init_resource::<SimTerrainPatchBuffer>()
            .init_resource::<SimFlowPrefetch>()
            .init_resource::<SnapshotExtras>()
            .init_resource::<SnapshotScratch>()
            .init_resource::<ai::SimAiState>()
            .insert_resource(SimPool::new(self.workers));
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
        app.add_systems(SimTick, ai::update_ai.in_set(SimSet::AiDecision));
        app.add_systems(
            SimTick,
            (
                acquire::acquire_targets,
                acquire::validate_manual_attack_targets,
                acquire::apply_skirmisher_avoidance,
            )
                .chain()
                .in_set(SimSet::Acquire),
        );
        app.add_systems(
            SimTick,
            (
                movement::prepare_flow_fields,
                skirmish::update_skirmishers,
                movement::move_units,
                movement::refresh_movement_states,
            )
                .chain()
                .in_set(SimSet::Movement),
        );
        app.add_systems(
            SimTick,
            separation::separate_units.in_set(SimSet::Separation),
        );
        app.add_systems(
            SimTick,
            (combat::combat_system, abilities::special_combat_system)
                .chain()
                .in_set(SimSet::Combat),
        );
        app.add_systems(
            SimTick,
            projectile::projectile_system.in_set(SimSet::Projectile),
        );
        app.add_systems(
            SimTick,
            (terrain::terrain_update_system, fire::fire_system)
                .chain()
                .in_set(SimSet::Fire),
        );
        app.add_systems(SimTick, snapshot_units.in_set(SimSet::Snapshot));
    }
}

/// 场景加载收尾预热：预分配快照/分离/伤害队列缓冲并预热私有池任务路径，
/// 将一次性分配成本移入 build 阶段，避免 GUI 首个模拟 tick 出现分配尖峰。
pub fn warmup_sim_runtime(world: &mut World) {
    snapshot_units(world);
    let dense = world.resource::<SimDenseIndex>().map_len();
    world.resource_mut::<DamageQueue>().prewarm(dense);
    *world.resource_mut::<StageTimings>() = StageTimings::default();
}

/// 固定 tick 开始：推进 tick 计数（不读取墙钟）并清空本 tick 事件缓冲。
pub fn tick_begin(
    mut clock: ResMut<SimClock>,
    mut events: ResMut<SimEventBuffer>,
    mut arrows: ResMut<arrows::SimArrowShots>,
) {
    clock.tick = clock.tick.wrapping_add(1);
    events.events.clear();
    arrows.fired_fx.clear();
}

const SNAPSHOT_SHARDS: usize = 64;
const SNAPSHOT_PARALLEL_MIN_UNITS: usize = 32_768;

type SnapshotTable<'a> = (
    &'a [SimIdentity],
    &'a [SimPose],
    &'a [SimHealth],
    &'a [SimOrderState],
    &'a [SimCombat],
    &'a [SimLod],
    &'a [SimMotion],
);

/// 单段快照写出：读取连续热列切片并写入指定输出缓冲；返回该段内 `SimId` 是否升序。
#[allow(clippy::too_many_arguments)]
fn snapshot_range(
    base: usize,
    identities: &[SimIdentity],
    poses: &[SimPose],
    healths: &[SimHealth],
    orders: &[SimOrderState],
    combats: &[SimCombat],
    lods: &[SimLod],
    motions: &[SimMotion],
    squads: &SimSquads,
    extras: &SnapshotExtras,
    has_sparse_extras: bool,
    out: &mut Vec<EcsUnitSnapshot>,
) -> bool {
    out.reserve(identities.len());
    let mut sorted = true;
    let mut last_id: Option<u32> = None;
    let mut last_squad: Option<(SquadId, f32)> = None;
    for i in 0..identities.len() {
        if healths[i].hp <= 0.0 {
            continue;
        }
        let id = identities[i].sim_id;
        if let Some(prev) = last_id
            && id.0 < prev
        {
            sorted = false;
        }
        last_id = Some(id.0);
        let morale = match orders[i].squad {
            Some(sid) => {
                if let Some((cached_sid, morale)) = last_squad
                    && cached_sid == sid
                {
                    morale
                } else {
                    let m = squads
                        .states
                        .get(sid.0 as usize)
                        .map_or(1.0, |s| s.morale.clamp(0.0, 1.0));
                    last_squad = Some((sid, m));
                    m
                }
            }
            None => 1.0,
        };
        let (burn_ratio, spin_progress, weapon_tag, swap_progress) = if has_sparse_extras {
            extras.values(base + i)
        } else {
            (0.0, 0.0, 0, 0.0)
        };
        let weapon_mode = if weapon_tag == 0 {
            WeaponMode::Bow
        } else {
            WeaponMode::Sword
        };
        let windup_progress =
            if combats[i].attack_phase == AttackPhase::Windup && combats[i].windup_total > 0.0 {
                (1.0 - combats[i].windup_timer / combats[i].windup_total).clamp(0.0, 1.0)
            } else {
                0.0
            };
        out.push(EcsUnitSnapshot {
            id,
            team: identities[i].team,
            kind: identities[i].kind,
            pos: poses[i].pos,
            yaw: poses[i].yaw,
            hp: healths[i].hp,
            state: orders[i].state,
            charge: motions[i].charge,
            lod_stride: lods[i].stride,
            lod_phase: lods[i].phase,
            morale,
            burn_ratio,
            attack_cooldown: combats[i].attack_cooldown,
            attack_phase: combats[i].attack_phase,
            windup_progress,
            spin_progress,
            weapon_mode,
            weapon_swap_progress: swap_progress,
        });
    }
    sorted
}

/// Snapshots 阶段：独占系统按连续热 Table 列切片写出快照；
/// 大场景使用私有 `TaskPool` 固定分片并行生成后按分片顺序合并，
/// 保持与串行等价的 `SimId` 输出顺序；若热 Table 行顺序已升序则跳过排序，
/// 否则回退到 `SimId` 排序。
pub fn snapshot_units(world: &mut World) {
    let started = std::time::Instant::now();
    let (has_burning, has_rose, has_horse) = {
        let fire = world.resource::<SimFireState>();
        let special = world.resource::<SimSpecialUnits>();
        (
            fire.burning_active,
            !special.rose_knights.is_empty(),
            !special.horse_archers.is_empty(),
        )
    };
    let has_sparse_extras = has_burning || has_rose || has_horse;
    world.resource_scope(|world, mut out: Mut<EcsSnapshotBuffer>| {
        world.resource_scope(|world, mut extras: Mut<SnapshotExtras>| {
            world.resource_scope(|world, squads: Mut<SimSquads>| {
                world.resource_scope(|world, dense_index: Mut<SimDenseIndex>| {
                    world.resource_scope(|world, pool: Mut<SimPool>| {
                        world.resource_scope(|world, mut scratch: Mut<SnapshotScratch>| {
                            let dense = dense_index.map_len();
                            if has_sparse_extras {
                                extras.begin_tick(dense);
                            }
                            // 稀疏能力/灼烧组件 → 稠密快照辅助字段；无对应单位时跳过查询。
                            if has_burning {
                                let mut query =
                                    world.query_filtered::<(&SimIdentity, &Burning), ()>();
                                for (id, burning) in query.iter(world) {
                                    if let Some(d) = dense_index.get(id.sim_id) {
                                        extras.set_burn_ratio(d, burning.burn_ratio);
                                    }
                                }
                            }
                            if has_rose {
                                let mut query =
                                    world.query_filtered::<(&SimIdentity, &RoseKnightSkill), ()>();
                                for (id, skill) in query.iter(world) {
                                    if let Some(d) = dense_index.get(id.sim_id) {
                                        extras.set_spin_progress(d, skill.spin_progress);
                                    }
                                }
                            }
                            if has_horse {
                                let mut query =
                                    world.query_filtered::<(&SimIdentity, &HorseArcherState), ()>();
                                for (id, state) in query.iter(world) {
                                    if let Some(d) = dense_index.get(id.sim_id) {
                                        extras.set_weapon(
                                            d,
                                            state.weapon_mode.tag(),
                                            state.weapon_swap_progress,
                                        );
                                    }
                                }
                            }

                            let mut query = world.query_filtered::<(
                                &SimIdentity,
                                &SimPose,
                                &SimHealth,
                                &SimOrderState,
                                &SimCombat,
                                &SimLod,
                                &SimMotion,
                            ), ()>();
                            out.units.clear();
                            let Ok(iter) = query.contiguous_iter(world) else {
                                return;
                            };
                            let tables: Vec<SnapshotTable<'_>> = iter.collect();
                            let total_units: usize = tables.iter().map(|t| t.0.len()).sum();
                            let squads_ref: &SimSquads = &squads;
                            let extras_ref: &SnapshotExtras = &extras;
                            if tables.len() == 1
                                && pool.workers > 1
                                && total_units >= SNAPSHOT_PARALLEL_MIN_UNITS
                            {
                                let (identities, poses, healths, orders, combats, lods, motions) =
                                    tables[0];
                                let len = identities.len();
                                let chunk_size = len.div_ceil(SNAPSHOT_SHARDS).max(1);
                                let shard_count = len.div_ceil(chunk_size);
                                if scratch.shards.len() < shard_count {
                                    scratch.shards.resize_with(shard_count, Vec::new);
                                }
                                let shard_slices = &mut scratch.shards[..shard_count];
                                for shard in shard_slices.iter_mut() {
                                    shard.clear();
                                }
                                let results = pool.pool().scope(|scope| {
                                    for (shard_idx, shard_out) in
                                        shard_slices.iter_mut().enumerate()
                                    {
                                        let start = shard_idx * chunk_size;
                                        let end = (start + chunk_size).min(len);
                                        let ids = &identities[start..end];
                                        let ps = &poses[start..end];
                                        let hs = &healths[start..end];
                                        let os = &orders[start..end];
                                        let cs = &combats[start..end];
                                        let ls = &lods[start..end];
                                        let ms = &motions[start..end];
                                        let base = start;
                                        scope.spawn(async move {
                                            let sorted = snapshot_range(
                                                base,
                                                ids,
                                                ps,
                                                hs,
                                                os,
                                                cs,
                                                ls,
                                                ms,
                                                squads_ref,
                                                extras_ref,
                                                has_sparse_extras,
                                                shard_out,
                                            );
                                            (shard_idx, sorted)
                                        });
                                    }
                                });
                                let mut sorted_flags = vec![true; shard_count];
                                for (idx, sorted) in results {
                                    sorted_flags[idx] = sorted;
                                }
                                let alive_count: usize = shard_slices.iter().map(|s| s.len()).sum();
                                out.units.reserve(alive_count);
                                let mut sorted = true;
                                let mut last_id: Option<u32> = None;
                                for (idx, shard) in shard_slices.iter().enumerate() {
                                    if !sorted_flags[idx] {
                                        sorted = false;
                                    }
                                    if let Some(first) = shard.first() {
                                        if let Some(prev) = last_id
                                            && first.id.0 < prev
                                        {
                                            sorted = false;
                                        }
                                        last_id = Some(first.id.0);
                                    }
                                    if let Some(last) = shard.last() {
                                        last_id = Some(last.id.0);
                                    }
                                    out.units.extend_from_slice(shard);
                                }
                                if !sorted {
                                    out.units.sort_unstable_by_key(|s| s.id.0);
                                }
                            } else {
                                let mut sorted = true;
                                let mut base = 0usize;
                                for (identities, poses, healths, orders, combats, lods, motions) in
                                    tables
                                {
                                    let len = identities.len();
                                    out.units.reserve(len);
                                    let range_sorted = snapshot_range(
                                        base,
                                        identities,
                                        poses,
                                        healths,
                                        orders,
                                        combats,
                                        lods,
                                        motions,
                                        squads_ref,
                                        extras_ref,
                                        has_sparse_extras,
                                        &mut out.units,
                                    );
                                    if !range_sorted {
                                        sorted = false;
                                    }
                                    base += len;
                                }
                                if !out.units.windows(2).all(|w| w[0].id.0 <= w[1].id.0) {
                                    sorted = false;
                                }
                                if !sorted {
                                    out.units.sort_unstable_by_key(|s| s.id.0);
                                }
                            }
                        });
                    });
                });
            });
        });
    });
    world.resource_mut::<StageTimings>().snapshot_ms = started.elapsed().as_secs_f64() * 1000.0;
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
    let identity = SimIdentity {
        sim_id,
        team,
        kind,
        radius: stats.radius,
        speed: stats.speed,
    };
    let entity = spawn_unit_bundle(
        world,
        identity,
        SimPose { pos, yaw },
        SimMotion::default(),
        SimOrderState::default(),
        SimHealth { hp: stats.max_hp },
        SimCombat::default(),
        SimLod::default(),
    );
    match kind {
        UnitKind::RoseKnight => {
            world.entity_mut(entity).insert(RoseKnightSkill::default());
            world
                .resource_mut::<SimSpecialUnits>()
                .rose_knights
                .push(sim_id);
        }
        UnitKind::HorseArcher => {
            world
                .entity_mut(entity)
                .insert(HorseArcherState::new(sim_id, Vec2::new(pos.x, pos.z)));
            world
                .resource_mut::<SimSpecialUnits>()
                .horse_archers
                .push(sim_id);
        }
        _ => {}
    }
    world.resource_mut::<SimIndex>().insert(sim_id, entity);
    let dense = world.entity(entity).location().table_row.index_u32();
    world.resource_mut::<SimDenseIndex>().set(sim_id, dense);
    entity
}

/// 统一生成标准热组件组合的实体（不写索引；调用方负责按需登记 `SimIndex`）。
#[allow(clippy::too_many_arguments)]
pub fn spawn_unit_bundle(
    world: &mut World,
    identity: SimIdentity,
    pose: SimPose,
    motion: SimMotion,
    order: SimOrderState,
    health: SimHealth,
    combat: SimCombat,
    lod: SimLod,
) -> Entity {
    world
        .spawn((identity, pose, motion, order, health, combat, lod))
        .id()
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
        app.add_plugins(EcsSimPlugin::default());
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
            let hash = update_state_hash(world);
            let snap = world.resource::<EcsSnapshotBuffer>();
            let ids = snap.units.iter().map(|s| s.id.0).collect();
            (tick, hash, ids)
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
                tick_timer: 0,
                ticks_remaining: 64,
                attacker: UnitKind::FirePotThrower,
            },
            RoseKnightSkill {
                spin_progress: 0.0,
                heavy_strike_ready: true,
                spin_timer: 0.0,
                spin_cooldown: 0.0,
                heavy_cooldown: 0.0,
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
            tick_timer: 0,
            ticks_remaining: 32,
            attacker: UnitKind::FirePotThrower,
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
    #[test]
    fn phase1_scene_movement_separation_is_worker_deterministic() {
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };

        let scene = SceneConfig {
            name: "v3 deterministic scene".into(),
            seed: 42,
            tick_hz: 32,
            map: MapConfig {
                size_x: 64,
                size_z: 64,
                ..MapConfig::default()
            },
            lod: LodConfig {
                l0_quota: 64,
                l1_quota: 128,
            },
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Square,
                    count: 16,
                    squads_x: 4,
                    squads_z: 4,
                    origin: (16.0, 12.0),
                    stride: (8.0, 8.0),
                    order: OrderConfig::AttackMove(16.0, 52.0),
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Archer,
                    formation: FormationConfig::Square,
                    count: 16,
                    squads_x: 4,
                    squads_z: 4,
                    origin: (16.0, 52.0),
                    stride: (8.0, 8.0),
                    order: OrderConfig::AttackMove(16.0, 12.0),
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let run = |workers: usize| -> (u64, usize) {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            let setup = setup_scene(app.world_mut(), &scene);
            assert_eq!(setup.units, 512);
            let world = app.world_mut();
            for _ in 0..20 {
                step_fixed_tick(world);
            }
            let hash = update_state_hash(world);
            let snap = world.resource::<EcsSnapshotBuffer>();
            let inside: Vec<_> = snap
                .units
                .iter()
                .filter(|u| (0.0..64.0).contains(&u.pos.x) && (0.0..64.0).contains(&u.pos.z))
                .collect();
            assert!(!inside.is_empty());
            assert!(
                inside.iter().all(|u| u.pos.y > 1.0),
                "地图内单位高度应贴合体素地形表面而非平面 y=0"
            );
            let len = snap.units.len();
            (hash, len)
        };
        let a = run(1);
        let b = run(4);
        assert_eq!(a, b, "1/4 worker 必须生成相同 v3 状态哈希与存活单位数");
        assert!((1..=512).contains(&a.1), "存活单位数应在 1..=512 内");
    }
    #[test]
    fn phase2_acquire_combat_projectile_kills_and_worker_hash_matches() {
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };

        let scene = SceneConfig {
            name: "v3 phase2 combat".into(),
            seed: 7,
            tick_hz: 32,
            map: MapConfig {
                size_x: 64,
                size_z: 64,
                ..MapConfig::default()
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Archer,
                    formation: FormationConfig::Square,
                    count: 8,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (24.0, 20.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::AttackMove(24.0, 40.0),
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Archer,
                    formation: FormationConfig::Square,
                    count: 8,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (24.0, 36.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::AttackMove(24.0, 20.0),
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let run = |workers: usize| -> (u64, usize) {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            let setup = setup_scene(app.world_mut(), &scene);
            assert_eq!(setup.units, 16);
            let world = app.world_mut();
            for _ in 0..200 {
                step_fixed_tick(world);
            }
            let hash = update_state_hash(world);
            let snap = world.resource::<EcsSnapshotBuffer>();
            assert!(snap.units.iter().all(|u| u.hp > 0.0));
            (hash, snap.units.len())
        };
        let a = run(1);
        let b = run(4);
        assert_eq!(a, b, "1/4 worker 战斗/弹丸结果与哈希必须一致");
        assert!(a.1 < 16, "200 tick 远程交战后应出现阵亡，alive={}", a.1);
    }
    #[test]
    fn attack_move_units_stop_and_engage_instead_of_passing_through() {
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
            StanceConfig,
        };

        let scene = SceneConfig {
            name: "v3 attack move local engagement".into(),
            seed: 41,
            tick_hz: 32,
            map: MapConfig {
                seed: 41,
                size_x: 64,
                size_z: 64,
                max_height: 24,
                base_height: 10.0,
                hill_amplitude: 0.0,
            },
            // 强制 LOD 降频（stride=4），覆盖 LOD 相位与近身接敌错峰叠加场景。
            lod: LodConfig {
                l0_quota: 0,
                l1_quota: 0,
            },
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 4,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 20.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::AttackMove(20.0, 30.0),
                    stance: StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 4,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 24.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::AttackMove(20.0, 14.0),
                    stance: StanceConfig::Aggressive,
                },
            ],
        };
        let run = |workers: usize| -> (u64, usize, f32, f32) {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            setup_scene(app.world_mut(), &scene);
            let world = app.world_mut();
            for _ in 0..320 {
                step_fixed_tick(world);
            }
            let hash = update_state_hash(world);
            let snap = world.resource::<EcsSnapshotBuffer>();
            let mut z0 = 0.0f32;
            let mut n0 = 0usize;
            let mut z1 = 0.0f32;
            let mut n1 = 0usize;
            for u in &snap.units {
                if u.team == TeamId(0) {
                    z0 += u.pos.z;
                    n0 += 1;
                } else if u.team == TeamId(1) {
                    z1 += u.pos.z;
                    n1 += 1;
                }
            }
            let avg0 = if n0 > 0 { z0 / n0 as f32 } else { 0.0 };
            let avg1 = if n1 > 0 { z1 / n1 as f32 } else { 0.0 };
            (hash, snap.units.len(), avg0, avg1)
        };
        let a = run(1);
        let b = run(4);
        assert_eq!(a, b, "AttackMove 近身接敌结果与哈希应与 worker 数无关");
        assert!(a.1 < 8, "两军在 AttackMove 途中应停下交战并出现阵亡, alive={}", a.1);
        assert!(
            a.2 < 24.0,
            "team0 不应穿过敌阵继续行军: team0_avg_z={}, team1_avg_z={}",
            a.2,
            a.3
        );
    }

    #[test]
    fn phase22_firepot_ignites_burning_and_is_worker_deterministic() {
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };

        let scene = SceneConfig {
            name: "v3 phase22 firepot".into(),
            seed: 11,
            tick_hz: 32,
            map: MapConfig {
                size_x: 64,
                size_z: 64,
                ..MapConfig::default()
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::FirePotThrower,
                    formation: FormationConfig::Square,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 20.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Square,
                    count: 4,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 37.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let run = |workers: usize| -> (u64, usize, usize, f32, f32, f32) {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            setup_scene(app.world_mut(), &scene);
            let world = app.world_mut();
            for _ in 0..45 {
                step_fixed_tick(world);
            }
            let hash = update_state_hash(world);
            let burning = world
                .query_filtered::<Entity, With<Burning>>()
                .iter(world)
                .count();
            let snap = world.resource::<EcsSnapshotBuffer>();
            let min_enemy_hp = snap
                .units
                .iter()
                .filter(|u| u.team == TeamId(1))
                .map(|u| u.hp)
                .fold(f32::INFINITY, f32::min);
            let patches = world.resource::<SimFireState>().patches.len();
            let max_burn = snap.units.iter().map(|u| u.burn_ratio).fold(0.0, f32::max);
            let min_morale = snap.units.iter().map(|u| u.morale).fold(1.0, f32::min);
            (hash, burning, patches, min_enemy_hp, max_burn, min_morale)
        };
        let a = run(1);
        let b = run(4);
        assert_eq!(a, b, "1/4 worker 火场/Burning 结果与哈希必须一致");
        assert!(a.1 > 0, "火场应点燃至少一个敌方单位 Burning");
        assert!(a.2 > 0, "火油罐命中后应存在火场补丁");
        assert!(a.3 < 100.0, "灼烧/爆燃应降低目标生命，min_hp={}", a.3);
        assert!(a.4 > 0.0, "快照 burn_ratio 应反映灼烧状态");
        assert!(a.5 < 1.0, "快照 morale 应反映灼烧士气冲击");
    }
    #[test]
    fn phase23_rose_knight_spin_and_horse_archer_swap_are_deterministic() {
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };
        use craft_sim_kernel::WeaponMode;

        // 玫瑰骑士：贴近 4 剑士，首 tick 触发旋转大剑范围伤害并进入技能冷却。
        let rose_scene = SceneConfig {
            name: "v3 phase23 rose".into(),
            seed: 21,
            tick_hz: 32,
            map: MapConfig {
                size_x: 64,
                size_z: 64,
                base_height: 10.0,
                hill_amplitude: 0.0,
                ..MapConfig::default()
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::RoseKnight,
                    formation: FormationConfig::Square,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 20.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Square,
                    count: 4,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 22.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let run_rose = |workers: usize| -> (u64, usize, f32, f32, f32) {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            setup_scene(app.world_mut(), &rose_scene);
            let world = app.world_mut();
            step_fixed_tick(world);
            let spin_timer = world
                .query_filtered::<&RoseKnightSkill, ()>()
                .iter(world)
                .next()
                .map_or(0.0, |s| s.spin_timer);
            let spin_cd = world
                .query_filtered::<&RoseKnightSkill, ()>()
                .iter(world)
                .next()
                .map_or(0.0, |s| s.spin_cooldown);
            let enemy_morale = world
                .resource::<SimSquads>()
                .states
                .iter()
                .find(|s| s.team == TeamId(1))
                .map_or(1.0, |s| s.morale);
            for _ in 0..39 {
                step_fixed_tick(world);
            }
            let hash = update_state_hash(world);
            let snap = world.resource::<EcsSnapshotBuffer>();
            let alive = snap.units.len();
            (hash, alive, spin_timer, spin_cd, enemy_morale)
        };
        let rose_a = run_rose(1);
        let rose_b = run_rose(4);
        assert_eq!(rose_a, rose_b, "玫瑰骑士能力结果/哈希必须与 worker 数无关");
        assert!(rose_a.2 > 0.0, "首 tick 应触发旋转大剑 spin_timer>0");
        assert!(rose_a.4 < 1.0, "旋转大剑应通过额外士气冲击降低敌方小队士气");
        assert!(rose_a.3 > 0.0, "旋转大剑应进入冷却 spin_cooldown>0");
        assert!(rose_a.1 < 5, "旋转大剑+重斩应在 40 tick 内造成阵亡");

        // 弓骑兵：2m 内目标触发切短剑；8m 内目标触发后撤风筝。
        let horse_scene = SceneConfig {
            name: "v3 phase23 horse".into(),
            seed: 22,
            tick_hz: 32,
            map: MapConfig {
                size_x: 64,
                size_z: 64,
                ..MapConfig::default()
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::HorseArcher,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 20.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 22.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let run_swap = |workers: usize| -> (u64, bool, f32) {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            setup_scene(app.world_mut(), &horse_scene);
            let world = app.world_mut();
            step_fixed_tick(world);
            let weapon_sword = world
                .query_filtered::<&HorseArcherState, ()>()
                .iter(world)
                .next()
                .is_some_and(|s| s.weapon_mode == WeaponMode::Sword);
            for _ in 0..39 {
                step_fixed_tick(world);
            }
            let hash = update_state_hash(world);
            let alive = world.resource::<EcsSnapshotBuffer>().units.len() as f32;
            (hash, weapon_sword, alive)
        };
        let swap_a = run_swap(1);
        let swap_b = run_swap(4);
        assert_eq!(swap_a, swap_b, "弓骑兵换武器结果/哈希必须与 worker 数无关");
        assert!(swap_a.1, "弓骑兵贴近目标应切换到短剑模式");

        let kite_scene = SceneConfig {
            name: "v3 phase23 kite".into(),
            seed: 23,
            tick_hz: 32,
            map: MapConfig {
                size_x: 64,
                size_z: 64,
                ..MapConfig::default()
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::HorseArcher,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 20.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::AttackMove(20.0, 30.0),
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 28.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let run_kite = |workers: usize| -> (u64, bool, f32) {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            setup_scene(app.world_mut(), &kite_scene);
            let world = app.world_mut();
            // 威胁缓存按 (UnitId + 兵种索引) % 4 错峰，第 4 tick 前完成首轮刷新。
            for _ in 0..4 {
                step_fixed_tick(world);
            }
            let retreating = world
                .query_filtered::<&HorseArcherState, ()>()
                .iter(world)
                .next()
                .is_some_and(|s| s.kite_retreating);
            let z = world
                .resource::<EcsSnapshotBuffer>()
                .units
                .iter()
                .find(|u| u.team == TeamId(0))
                .map_or(0.0, |u| u.pos.z);
            for _ in 0..36 {
                step_fixed_tick(world);
            }
            let hash = update_state_hash(world);
            (hash, retreating, z)
        };
        let kite_a = run_kite(1);
        let kite_b = run_kite(4);
        assert_eq!(kite_a, kite_b, "弓骑兵风筝结果/哈希必须与 worker 数无关");
        assert!(kite_a.1, "8m 威胁应开启 kite_retreating");
        assert!(kite_a.2 < 20.0, "弓骑兵应后撤离开威胁，z={}", kite_a.2);
    }
    #[test]
    fn phase24_squad_morale_routs_and_rallies_deterministically() {
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };
        use craft_sim_api::UnitState;

        let scene = SceneConfig {
            name: "v3 phase24 morale".into(),
            seed: 24,
            tick_hz: 32,
            map: MapConfig {
                size_x: 128,
                size_z: 128,
                ..MapConfig::default()
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Square,
                    count: 16,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (40.0, 20.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Square,
                    count: 16,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (60.0, 20.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let run = |workers: usize| -> (u64, bool, bool, f32, usize, f32) {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            setup_scene(app.world_mut(), &scene);
            let world = app.world_mut();
            step_fixed_tick(world);
            let tick = world.resource::<SimClock>().tick;
            {
                let mut squads = world.resource_mut::<SimSquads>();
                let sid = squads
                    .states
                    .iter()
                    .position(|s| s.team == TeamId(0))
                    .expect("team0 squad");
                squads.states[sid].morale = 0.10;
                squads.states[sid].last_damage_tick = tick;
            }
            step_fixed_tick(world);
            let routed = world
                .resource::<SimSquads>()
                .states
                .iter()
                .find(|s| s.team == TeamId(0))
                .is_some_and(|s| s.routing);
            let routing_units = world
                .resource::<EcsSnapshotBuffer>()
                .units
                .iter()
                .filter(|u| u.team == TeamId(0) && u.state == UnitState::Routing)
                .count();
            let routed_morale = world
                .resource::<EcsSnapshotBuffer>()
                .units
                .iter()
                .filter(|u| u.team == TeamId(0))
                .map(|u| u.morale)
                .fold(1.0, f32::min);
            // 无后续伤害：经过 ROUT_CALM_TICKS(96) 后重整。
            for _ in 0..100 {
                step_fixed_tick(world);
            }
            let rallied = world
                .resource::<SimSquads>()
                .states
                .iter()
                .find(|s| s.team == TeamId(0))
                .is_some_and(|s| !s.routing && s.morale >= 0.55);
            let routing_after = world
                .resource::<EcsSnapshotBuffer>()
                .units
                .iter()
                .filter(|u| u.team == TeamId(0) && u.state == UnitState::Routing)
                .count();
            let hash = update_state_hash(world);
            (
                hash,
                routed,
                rallied,
                {
                    world
                        .resource::<SimSquads>()
                        .states
                        .iter()
                        .find(|s| s.team == TeamId(0))
                        .map_or(0.0, |s| s.morale)
                },
                routing_units.saturating_sub(routing_after),
                routed_morale,
            )
        };
        let a = run(1);
        let b = run(4);
        assert_eq!(a, b, "士气溃逃/重整结果与哈希必须与 worker 数无关");
        assert!(a.1, "士气 <=0.30 的大队应进入溃逃");
        assert!(a.4 > 0, "溃逃成员热状态应变为 Routing（数量 {}）", a.4);
        assert!(a.5 <= 0.30, "快照 morale 应反映低士气，morale={}", a.5);
        assert!(a.2, "脱离交火 96 tick 后应重整且士气 >=0.55");
    }
    #[test]
    fn phase26_ai_hierarchy_and_manual_takeover() {
        use crate::ai::{SimAiState, issue_squad_manual_order};
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };
        use craft_core::SquadId;

        let scene = SceneConfig {
            name: "v3 phase26 ai".into(),
            seed: 26,
            tick_hz: 32,
            map: MapConfig {
                size_x: 128,
                size_z: 128,
                ..MapConfig::default()
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Square,
                    count: 16,
                    squads_x: 2,
                    squads_z: 1,
                    origin: (32.0, 24.0),
                    stride: (8.0, 0.0),
                    order: OrderConfig::AttackMove(64.0, 100.0),
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Archer,
                    formation: FormationConfig::Square,
                    count: 16,
                    squads_x: 2,
                    squads_z: 1,
                    origin: (64.0, 100.0),
                    stride: (8.0, 0.0),
                    order: OrderConfig::AttackMove(64.0, 24.0),
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let mut app = App::new();
        app.add_plugins(EcsSimPlugin::new(4));
        setup_scene(app.world_mut(), &scene);
        let world = app.world_mut();
        for _ in 0..48 {
            step_fixed_tick(world);
        }
        {
            let ai = world.resource::<SimAiState>();
            assert!(!ai.groups.is_empty(), "应创建战斗群");
            assert!(ai.decisions > 0, "错峰 AI 决策应运行");
            assert!(ai.orders_issued > 0, "AI 应向小队下发指令");
        }
        assert!(
            issue_squad_manual_order(world, SquadId(0), Some(Vec2::new(10.0, 10.0))),
            "手动接管应成功"
        );
        let manual_target = world
            .resource::<SimSquads>()
            .states
            .iter()
            .find(|s| s.manual_control)
            .and_then(|s| s.order_target);
        assert_eq!(manual_target, Some(Vec2::new(10.0, 10.0)));
        let orders_before = world.resource::<SimAiState>().orders_issued;
        for _ in 0..48 {
            step_fixed_tick(world);
        }
        let orders_after = world.resource::<SimAiState>().orders_issued;
        let still_manual = world
            .resource::<SimSquads>()
            .states
            .iter()
            .any(|s| s.manual_control && s.order_target == Some(Vec2::new(10.0, 10.0)));
        assert!(still_manual, "手动接管后 AI 不应覆盖小队目标");
        assert!(
            orders_after == orders_before,
            "手动接管的小队不应再收到 AI 指令"
        );
    }
    #[test]
    fn phase27_terrain_explosion_carves_voxels_and_updates_nav_grid() {
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };

        let scene = SceneConfig {
            name: "v3 phase27 terrain".into(),
            seed: 27,
            tick_hz: 32,
            map: MapConfig {
                seed: 7,
                size_x: 64,
                size_z: 64,
                max_height: 48,
                base_height: 10.0,
                hill_amplitude: 0.0,
            },
            lod: LodConfig::default(),
            deployments: vec![DeploymentConfig {
                team: 0,
                kind: UnitKind::Swordsman,
                formation: FormationConfig::Line,
                count: 1,
                squads_x: 1,
                squads_z: 1,
                origin: (10.0, 10.0),
                stride: (0.0, 0.0),
                order: OrderConfig::Hold,
                stance: crate::scene::StanceConfig::Aggressive,
            }],
        };
        let mut app = App::new();
        app.add_plugins(EcsSimPlugin::new(4));
        setup_scene(app.world_mut(), &scene);
        let world = app.world_mut();
        let solid_before = world.resource::<SimTerrain>().0.solid_count();
        let height_before = world.resource::<SimNav>().grid.height(20, 20);
        assert_eq!(height_before, Some(11.0));
        world
            .resource_mut::<SimTerrainEvents>()
            .explosions
            .push((Vec3::new(20.5, 10.5, 20.5), 4.0));
        step_fixed_tick(world);
        let solid_after = world.resource::<SimTerrain>().0.solid_count();
        let height_after = world.resource::<SimNav>().grid.height(20, 20);
        assert!(solid_after < solid_before, "爆炸应移除体素方块");
        assert!(
            height_after.is_some_and(|h| h < 11.0),
            "导航高度应随地表下降: {height_after:?}"
        );
        let nav = world.resource::<SimNav>();
        // 平坦地形仅高度变化、can_step 拓扑未变，共享流场保持有效。
        assert!(nav.flows.iter().any(Option::is_some));
        assert!(!nav.flow_cells.is_empty());
        assert!(
            !world
                .resource::<SimTerrainPatchBuffer>()
                .removed_blocks
                .is_empty(),
            "地形补丁缓冲应输出本 tick 被移除方块"
        );
        assert!(
            world
                .resource::<SimEventBuffer>()
                .events
                .iter()
                .any(|e| matches!(e, craft_sim_api::SimEvent::Explosion { .. })),
            "爆炸应记录到事件缓冲"
        );
    }
    #[test]
    fn phase28_manual_order_reserves_budgeted_flow_field() {
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };
        use craft_core::SquadId;

        let scene = SceneConfig {
            name: "v3 phase28 flow".into(),
            seed: 28,
            tick_hz: 32,
            map: MapConfig {
                seed: 3,
                size_x: 64,
                size_z: 64,
                max_height: 48,
                base_height: 10.0,
                hill_amplitude: 0.0,
            },
            lod: LodConfig::default(),
            deployments: vec![DeploymentConfig {
                team: 0,
                kind: UnitKind::Swordsman,
                formation: FormationConfig::Line,
                count: 1,
                squads_x: 1,
                squads_z: 1,
                origin: (10.0, 10.0),
                stride: (0.0, 0.0),
                order: OrderConfig::Hold,
                stance: crate::scene::StanceConfig::Aggressive,
            }],
        };
        let mut app = App::new();
        app.add_plugins(EcsSimPlugin::new(4));
        setup_scene(app.world_mut(), &scene);
        let world = app.world_mut();
        assert_eq!(world.resource::<SimNav>().flow_computed_total, 0);
        assert!(
            issue_squad_manual_order(world, SquadId(0), Some(Vec2::new(24.0, 24.0))),
            "手动接管应成功"
        );
        let slot = world
            .resource::<SimSquads>()
            .states
            .first()
            .map(|s| s.flow_slot)
            .expect("squad state");
        assert_ne!(slot, u16::MAX, "应预留动态流场槽位");
        assert_eq!(world.resource::<SimNav>().flow_reserved_total, 1);
        assert_eq!(
            world.resource::<SimNav>().flow_requests[0].due_tick,
            4,
            "64x64 地图应在预留后 4 tick 到期安装"
        );
        assert!(
            world.resource::<SimNav>().flow_for_slot(slot).is_none(),
            "新流场槽位在到期前应为空（回退直线转向）"
        );
        step_fixed_tick(world);
        assert_eq!(
            world.resource::<SimNav>().flow_computed_total,
            0,
            "到期 tick 前不得安装流场（后台预取仅暂存）"
        );
        for _ in 0..3 {
            step_fixed_tick(world);
        }
        assert_eq!(world.resource::<SimNav>().flow_computed_total, 1);
        assert!(
            world.resource::<SimNav>().flow_for_slot(slot).is_some(),
            "到期 tick 应由 Movement 前置系统安装流场（后台就绪则复用暂存结果）"
        );
        let metrics = world.resource::<SimFlowPrefetch>().metrics();
        assert_eq!(metrics.submitted, 1, "应按需提交后台预取任务");
        assert_eq!(
            metrics.staged_hits + metrics.sync_fallbacks,
            1,
            "到期安装必须来自暂存命中或同步回退之一"
        );
        let entity = world.resource::<SimIndex>().get(UnitId(0)).expect("unit 0");
        assert_eq!(
            world.get::<SimOrderState>(entity).map(|o| o.flow_slot),
            Some(slot)
        );
        // 同一目标格复用已有槽位，不重复预留/计算。
        assert!(issue_squad_manual_order(
            world,
            SquadId(0),
            Some(Vec2::new(24.0, 24.0))
        ));
        assert_eq!(world.resource::<SimNav>().flow_reserved_total, 1);
    }

    #[test]
    fn phase28_skirmisher_avoidance_selects_alternative_and_expires() {
        use crate::acquire::apply_skirmisher_avoidance;
        use crate::components::SkirmisherState;
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
        };

        let scene = SceneConfig {
            name: "v3 phase28 avoid".into(),
            seed: 29,
            tick_hz: 32,
            map: MapConfig {
                seed: 5,
                size_x: 64,
                size_z: 64,
                max_height: 48,
                base_height: 10.0,
                hill_amplitude: 0.0,
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (16.0, 16.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 2,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (24.0, 16.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: crate::scene::StanceConfig::Aggressive,
                },
            ],
        };
        let mut app = App::new();
        app.add_plugins(EcsSimPlugin::new(4));
        setup_scene(app.world_mut(), &scene);
        let world = app.world_mut();
        step_fixed_tick(world);
        let squad_target = world
            .resource::<SimSquads>()
            .states
            .first()
            .and_then(|s| s.target)
            .expect("team0 应获取共享目标");
        let other_target = [UnitId(1), UnitId(2)]
            .into_iter()
            .find(|id| *id != squad_target)
            .expect("应存在另一个敌方单位");
        let entity = world.resource::<SimIndex>().get(UnitId(0)).expect("unit 0");
        if let Some(mut order) = world.get_mut::<SimOrderState>(entity) {
            order.target = Some(squad_target);
        }
        let tick = world.resource::<SimClock>().tick;
        world.entity_mut(entity).insert(SkirmisherState {
            avoid_target: Some(squad_target),
            avoid_until_tick: tick.saturating_add(8),
        });
        apply_skirmisher_avoidance(world);
        assert_eq!(
            world.get::<SimOrderState>(entity).and_then(|o| o.target),
            Some(other_target),
            "被避让目标应替换为最近的替代敌人"
        );
        if let Some(mut state) = world.get_mut::<SkirmisherState>(entity) {
            state.avoid_until_tick = 0;
        }
        apply_skirmisher_avoidance(world);
        assert_eq!(
            world.get::<SimOrderState>(entity).and_then(|o| o.target),
            Some(squad_target),
            "避让到期后应恢复小队共享目标"
        );
        assert!(
            world.get::<SkirmisherState>(entity).is_none(),
            "避让到期后应移除 SparseSet 组件，保持热 Table 干净"
        );
    }
    #[test]
    fn phase29_holdfire_suppresses_combat_and_aggressive_resumes() {
        use crate::orders::{SquadOrder, Stance};
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
            StanceConfig,
        };
        use craft_core::SquadId;

        let scene = SceneConfig {
            name: "v3 phase29 holdfire".into(),
            seed: 29,
            tick_hz: 32,
            map: MapConfig {
                seed: 11,
                size_x: 64,
                size_z: 64,
                max_height: 48,
                base_height: 10.0,
                hill_amplitude: 0.0,
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (16.0, 16.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: StanceConfig::HoldFire,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (17.0, 16.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: StanceConfig::HoldFire,
                },
            ],
        };
        let mut app = App::new();
        app.add_plugins(EcsSimPlugin::new(4));
        setup_scene(app.world_mut(), &scene);
        let world = app.world_mut();
        for _ in 0..20 {
            step_fixed_tick(world);
        }
        let units: Vec<SimOrderState> = world
            .query_filtered::<&SimOrderState, ()>()
            .iter(world)
            .copied()
            .collect();
        assert!(
            units
                .iter()
                .all(|o| o.target.is_none() && o.stance == Stance::HoldFire),
            "HoldFire 不应获取目标"
        );
        let enemy = world.resource::<SimIndex>().get(UnitId(1)).expect("enemy");
        let enemy_hp_before = world.get::<SimHealth>(enemy).expect("enemy hp").hp;
        assert!(enemy_hp_before > 0.0);

        // 切回 Aggressive 后应恢复索敌并近战攻击相邻敌人。
        assert!(issue_squad_order(
            world,
            SquadId(0),
            SquadOrder::SetStance(Stance::Aggressive)
        ));
        for _ in 0..64 {
            step_fixed_tick(world);
        }
        let enemy_hp_after = world.get::<SimHealth>(enemy).map_or(0.0, |h| h.hp);
        assert!(
            enemy_hp_after < enemy_hp_before,
            "Aggressive 恢复后应攻击敌人: {enemy_hp_before} -> {enemy_hp_after}"
        );
    }

    #[test]
    fn phase29_defensive_stance_limits_acquire_radius() {
        use crate::orders::Stance;
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
            StanceConfig,
        };

        let radius = Stance::Defensive.auto_acquire_radius(UnitKind::Swordsman);
        let run = |distance: f32| -> bool {
            let scene = SceneConfig {
                name: "v3 phase29 defensive".into(),
                seed: 30,
                tick_hz: 32,
                map: MapConfig {
                    seed: 12,
                    size_x: 128,
                    size_z: 128,
                    max_height: 48,
                    base_height: 10.0,
                    hill_amplitude: 0.0,
                },
                lod: LodConfig::default(),
                deployments: vec![
                    DeploymentConfig {
                        team: 0,
                        kind: UnitKind::Swordsman,
                        formation: FormationConfig::Line,
                        count: 1,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (30.0, 30.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::Defensive,
                    },
                    DeploymentConfig {
                        team: 1,
                        kind: UnitKind::Swordsman,
                        formation: FormationConfig::Line,
                        count: 1,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (30.0 + distance, 30.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::HoldFire,
                    },
                ],
            };
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(4));
            setup_scene(app.world_mut(), &scene);
            let world = app.world_mut();
            for _ in 0..3 {
                step_fixed_tick(world);
            }
            world
                .resource::<SimSquads>()
                .states
                .first()
                .and_then(|s| s.target)
                .is_some()
        };
        assert!(!run(radius + 3.0), "Defensive 不应索敌半径外目标");
        assert!(run(1.0), "Defensive 应索敌射程附近目标");
    }

    #[test]
    fn phase29_attack_target_fallback_formation_retreat_and_determinism() {
        use crate::orders::{Formation, OrderMode, SquadOrder, Stance, formation_offsets};
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
            StanceConfig,
        };
        use craft_core::SquadId;

        let build = || {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(4));
            let scene = SceneConfig {
                name: "v3 phase29 orders".into(),
                seed: 31,
                tick_hz: 32,
                map: MapConfig {
                    seed: 13,
                    size_x: 64,
                    size_z: 64,
                    max_height: 48,
                    base_height: 10.0,
                    hill_amplitude: 0.0,
                },
                lod: LodConfig::default(),
                deployments: vec![
                    DeploymentConfig {
                        team: 0,
                        kind: UnitKind::Swordsman,
                        formation: FormationConfig::Line,
                        count: 4,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (12.0, 12.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::HoldFire,
                    },
                    DeploymentConfig {
                        team: 1,
                        kind: UnitKind::Swordsman,
                        formation: FormationConfig::Line,
                        count: 2,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (20.0, 12.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::HoldFire,
                    },
                ],
            };
            setup_scene(app.world_mut(), &scene);
            app
        };
        let mut app = build();
        let world = app.world_mut();
        step_fixed_tick(world);
        assert!(issue_squad_order(
            world,
            SquadId(0),
            SquadOrder::AttackTarget { target: UnitId(5) }
        ));
        assert!(issue_squad_order(
            world,
            SquadId(0),
            SquadOrder::SetStance(Stance::Aggressive)
        ));
        {
            let st = &world.resource::<SimSquads>().states[0];
            assert_eq!(st.order_mode, OrderMode::AttackTarget);
            assert_eq!(st.attack_target, Some(UnitId(5)));
            assert_eq!(st.stance, Stance::Aggressive);
        }
        step_fixed_tick(world);
        let target5 = world
            .resource::<SimIndex>()
            .get(UnitId(5))
            .expect("enemy 5");
        let entity0 = world.resource::<SimIndex>().get(UnitId(0)).expect("unit 0");
        assert_eq!(
            world.get::<SimOrderState>(entity0).and_then(|o| o.target),
            Some(UnitId(5)),
            "AttackTarget 应强制锁定指定目标"
        );
        // 目标死亡后回落到自动索敌并恢复到 Hold 模式。
        world.get_mut::<SimHealth>(target5).expect("hp").hp = 0.0;
        step_fixed_tick(world);
        {
            let st = &world.resource::<SimSquads>().states[0];
            assert_eq!(st.attack_target, None);
            assert_eq!(st.order_mode, OrderMode::Auto);
            assert_eq!(st.target, Some(UnitId(4)), "目标死亡后应回落到另一敌人");
        }
        assert_eq!(
            world.get::<SimOrderState>(entity0).map(|o| o.order_mode),
            Some(OrderMode::Auto)
        );

        // SetFormation 只更新存活成员槽位偏移，不改变当前指令。
        assert!(issue_squad_order(
            world,
            SquadId(0),
            SquadOrder::SetFormation(Formation::Column)
        ));
        let expected = formation_offsets(
            Formation::Column,
            4,
            UnitKind::Swordsman.default_stats().radius * 2.0 + 0.4,
        );
        let offsets: Vec<Vec2> = world
            .query_filtered::<&SimOrderState, ()>()
            .iter(world)
            .filter(|o| o.squad == Some(SquadId(0)))
            .map(|o| o.slot_offset)
            .collect();
        let mut sorted_expected = expected.clone();
        sorted_expected.sort_unstable_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        let mut sorted_offsets = offsets.clone();
        sorted_offsets.sort_unstable_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        assert_eq!(sorted_offsets, sorted_expected);
        assert_eq!(
            world.resource::<SimSquads>().states[0].order_mode,
            OrderMode::Auto
        );

        // Retreat：非弓骑兵不主动索敌，只向目标点移动。
        assert!(issue_squad_order(
            world,
            SquadId(0),
            SquadOrder::Retreat {
                target: Vec2::new(6.0, 6.0)
            }
        ));
        assert_eq!(
            world.resource::<SimSquads>().states[0].order_mode,
            OrderMode::Retreat
        );
        let start_pos = world
            .get::<SimPose>(entity0)
            .map(|p| Vec2::new(p.pos.x, p.pos.z))
            .expect("pose");
        let start_dist = (start_pos - Vec2::new(6.0, 6.0)).length();
        for _ in 0..48 {
            step_fixed_tick(world);
        }
        assert_eq!(
            world.get::<SimOrderState>(entity0).and_then(|o| o.target),
            None,
            "普通兵种 Retreat 不应主动索敌"
        );
        let end_pos = world
            .get::<SimPose>(entity0)
            .map(|p| Vec2::new(p.pos.x, p.pos.z))
            .expect("pose");
        assert!(
            (end_pos - Vec2::new(6.0, 6.0)).length() < start_dist,
            "Retreat 应向目标点移动"
        );

        // 相同指令序列在 workers=1/4 下哈希一致。
        let run_hash = |workers: usize| -> u64 {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            let scene = SceneConfig {
                name: "v3 phase29 det".into(),
                seed: 32,
                tick_hz: 32,
                map: MapConfig {
                    seed: 14,
                    size_x: 64,
                    size_z: 64,
                    max_height: 48,
                    base_height: 10.0,
                    hill_amplitude: 0.0,
                },
                lod: LodConfig::default(),
                deployments: vec![
                    DeploymentConfig {
                        team: 0,
                        kind: UnitKind::Swordsman,
                        formation: FormationConfig::Line,
                        count: 4,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (16.0, 16.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Move(20.0, 20.0),
                        stance: StanceConfig::Aggressive,
                    },
                    DeploymentConfig {
                        team: 1,
                        kind: UnitKind::Archer,
                        formation: FormationConfig::Line,
                        count: 4,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (38.0, 16.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::Defensive,
                    },
                ],
            };
            setup_scene(app.world_mut(), &scene);
            let world = app.world_mut();
            for _ in 0..8 {
                step_fixed_tick(world);
            }
            assert!(issue_squad_order(
                world,
                SquadId(0),
                SquadOrder::SetStance(Stance::Defensive)
            ));
            assert!(issue_squad_order(
                world,
                SquadId(0),
                SquadOrder::SetFormation(Formation::Wedge)
            ));
            assert!(issue_squad_order(
                world,
                SquadId(0),
                SquadOrder::AttackTarget { target: UnitId(4) }
            ));
            for _ in 0..24 {
                step_fixed_tick(world);
            }
            assert!(issue_squad_order(
                world,
                SquadId(0),
                SquadOrder::Retreat {
                    target: Vec2::new(8.0, 8.0)
                }
            ));
            for _ in 0..24 {
                step_fixed_tick(world);
            }
            update_state_hash(world)
        };
        assert_eq!(
            run_hash(1),
            run_hash(4),
            "指令序列在 workers=1/4 下哈希一致"
        );
    }
    #[test]
    fn phase210_partial_selection_orders_and_manual_attack_target() {
        use crate::orders::{SquadOrder, Stance, issue_order};
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
            StanceConfig,
        };
        use craft_core::SquadId;

        let scene = SceneConfig {
            name: "v3 phase210 partial".into(),
            seed: 210,
            tick_hz: 32,
            map: MapConfig {
                seed: 21,
                size_x: 64,
                size_z: 64,
                max_height: 48,
                base_height: 10.0,
                hill_amplitude: 0.0,
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 4,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (12.0, 12.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: StanceConfig::HoldFire,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 12.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: StanceConfig::HoldFire,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (20.0, 14.0),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: StanceConfig::HoldFire,
                },
            ],
        };
        let mut app = App::new();
        app.add_plugins(EcsSimPlugin::new(4));
        setup_scene(app.world_mut(), &scene);
        let world = app.world_mut();
        step_fixed_tick(world);

        let applied = issue_order(
            world,
            &[UnitId(0), UnitId(1)],
            SquadOrder::AttackTarget { target: UnitId(5) },
        );
        assert_eq!(applied, 2);
        let e0 = world.resource::<SimIndex>().get(UnitId(0)).expect("u0");
        let e2 = world.resource::<SimIndex>().get(UnitId(2)).expect("u2");
        assert_eq!(
            world.get::<SimOrderState>(e0),
            Some(&SimOrderState {
                manual_order: true,
                order_mode: OrderMode::AttackTarget,
                target: Some(UnitId(5)),
                ..world.get::<SimOrderState>(e0).copied().unwrap()
            })
        );
        assert!(
            world.get::<ManualAttackTarget>(e0).is_some(),
            "单兵 AttackTarget 应写入 SparseSet 目标标记"
        );
        assert!(
            !world
                .get::<SimOrderState>(e2)
                .is_some_and(|o| o.manual_order),
            "未选中成员应保持非手动覆盖"
        );

        // 整队切换 Aggressive：非手动成员恢复队共享目标，手动成员仍锁定显式目标。
        assert!(issue_squad_order(
            world,
            SquadId(0),
            SquadOrder::SetStance(Stance::Aggressive)
        ));
        step_fixed_tick(world);
        assert_eq!(
            world.get::<SimOrderState>(e0).and_then(|o| o.target),
            Some(UnitId(5))
        );
        assert_eq!(
            world.get::<SimOrderState>(e2).and_then(|o| o.target),
            Some(UnitId(4)),
            "非手动成员应跟随小队共享目标"
        );

        // 目标死亡：单兵 AttackTarget 回落 Auto，并恢复小队共享目标、移除稀疏标记。
        let e5 = world.resource::<SimIndex>().get(UnitId(5)).expect("u5");
        world.get_mut::<SimHealth>(e5).expect("hp").hp = 0.0;
        step_fixed_tick(world);
        let o0 = world.get::<SimOrderState>(e0).copied().expect("order");
        assert!(!o0.manual_order);
        assert_eq!(o0.order_mode, OrderMode::Auto);
        assert_eq!(o0.target, Some(UnitId(4)));
        assert!(world.get::<ManualAttackTarget>(e0).is_none());

        // 全选存活成员应按整队指令生效。
        let all = issue_order(
            world,
            &[UnitId(0), UnitId(1), UnitId(2), UnitId(3)],
            SquadOrder::SetStance(Stance::HoldFire),
        );
        assert_eq!(all, 4);
        let squad = &world.resource::<SimSquads>().states[0];
        assert_eq!(squad.stance, Stance::HoldFire);
        assert!(squad.manual_control);
        for uid in 0..4 {
            let entity = world.resource::<SimIndex>().get(UnitId(uid)).expect("unit");
            assert_eq!(
                world.get::<SimOrderState>(entity).map(|o| o.stance),
                Some(Stance::HoldFire)
            );
        }
    }

    #[test]
    fn phase210_partial_orders_worker_deterministic() {
        use crate::orders::{SquadOrder, issue_order};
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
            StanceConfig,
        };

        let run = |workers: usize| -> (u64, usize) {
            let scene = SceneConfig {
                name: "v3 phase210 det".into(),
                seed: 211,
                tick_hz: 32,
                map: MapConfig {
                    seed: 22,
                    size_x: 64,
                    size_z: 64,
                    max_height: 48,
                    base_height: 10.0,
                    hill_amplitude: 0.0,
                },
                lod: LodConfig::default(),
                deployments: vec![
                    DeploymentConfig {
                        team: 0,
                        kind: UnitKind::Swordsman,
                        formation: FormationConfig::Line,
                        count: 4,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (14.0, 14.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::Aggressive,
                    },
                    DeploymentConfig {
                        team: 1,
                        kind: UnitKind::Archer,
                        formation: FormationConfig::Line,
                        count: 2,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (28.0, 14.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::HoldFire,
                    },
                ],
            };
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(workers));
            setup_scene(app.world_mut(), &scene);
            let world = app.world_mut();
            step_fixed_tick(world);
            let mut applied = 0usize;
            applied += issue_order(
                world,
                &[UnitId(0), UnitId(1)],
                SquadOrder::AttackTarget { target: UnitId(4) },
            );
            applied += issue_order(
                world,
                &[UnitId(2)],
                SquadOrder::Move {
                    target: Vec2::new(10.0, 20.0),
                },
            );
            applied += issue_order(
                world,
                &[UnitId(3)],
                SquadOrder::Retreat {
                    target: Vec2::new(8.0, 8.0),
                },
            );
            for _ in 0..32 {
                step_fixed_tick(world);
            }
            (update_state_hash(world), applied)
        };
        assert_eq!(run(1), run(4), "部分选中指令在 workers=1/4 下哈希一致");
    }
    #[test]
    fn phase211_movement_stuck_triggers_skirmisher_avoidance() {
        use crate::components::SkirmisherState;
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
            StanceConfig,
        };

        let scene = SceneConfig {
            name: "v3 phase211 stuck".into(),
            seed: 212,
            tick_hz: 32,
            map: MapConfig {
                seed: 23,
                size_x: 64,
                size_z: 64,
                max_height: 48,
                base_height: 10.0,
                hill_amplitude: 0.0,
            },
            lod: LodConfig::default(),
            deployments: vec![
                DeploymentConfig {
                    team: 0,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (10.5, 10.5),
                    stride: (0.0, 0.0),
                    order: OrderConfig::AttackMove(30.5, 10.5),
                    stance: StanceConfig::Aggressive,
                },
                DeploymentConfig {
                    team: 1,
                    kind: UnitKind::Swordsman,
                    formation: FormationConfig::Line,
                    count: 1,
                    squads_x: 1,
                    squads_z: 1,
                    origin: (16.5, 10.5),
                    stride: (0.0, 0.0),
                    order: OrderConfig::Hold,
                    stance: StanceConfig::HoldFire,
                },
            ],
        };
        let mut app = App::new();
        app.add_plugins(EcsSimPlugin::new(4));
        setup_scene(app.world_mut(), &scene);
        let world = app.world_mut();
        // 把单位所在导航格设为不可行走：移动每 tick 无法产生有效位移，应累计 stuck_ticks。
        world
            .resource_mut::<SimNav>()
            .grid
            .set_surface(10, 10, None);
        for _ in 0..36 {
            step_fixed_tick(world);
        }
        let entity = world.resource::<SimIndex>().get(UnitId(0)).expect("u0");
        let state = world
            .get::<SkirmisherState>(entity)
            .copied()
            .expect("连续受阻应写入 SkirmisherState 避让侧表");
        assert!(state.avoid_target.is_some(), "卡死避让应记录当前目标");
        assert!(state.avoid_until_tick > world.resource::<SimClock>().tick);
    }

    #[test]
    fn phase211_hash_state_covers_orders_and_terrain_digest() {
        use crate::orders::{SquadOrder, Stance};
        use crate::scene::{
            DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig,
            StanceConfig,
        };
        use craft_core::SquadId;

        let build = || {
            let mut app = App::new();
            app.add_plugins(EcsSimPlugin::new(4));
            let scene = SceneConfig {
                name: "v3 phase211 hash".into(),
                seed: 213,
                tick_hz: 32,
                map: MapConfig {
                    seed: 24,
                    size_x: 64,
                    size_z: 64,
                    max_height: 48,
                    base_height: 10.0,
                    hill_amplitude: 0.0,
                },
                lod: LodConfig::default(),
                deployments: vec![
                    DeploymentConfig {
                        team: 0,
                        kind: UnitKind::Swordsman,
                        formation: FormationConfig::Line,
                        count: 2,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (16.0, 16.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::HoldFire,
                    },
                    DeploymentConfig {
                        team: 1,
                        kind: UnitKind::Swordsman,
                        formation: FormationConfig::Line,
                        count: 2,
                        squads_x: 1,
                        squads_z: 1,
                        origin: (24.0, 16.0),
                        stride: (0.0, 0.0),
                        order: OrderConfig::Hold,
                        stance: StanceConfig::HoldFire,
                    },
                ],
            };
            setup_scene(app.world_mut(), &scene);
            step_fixed_tick(app.world_mut());
            app
        };
        assert_eq!(ECS_STATE_HASH_VERSION, 8);
        let mut app_a = build();
        let mut app_b = build();
        let hash_a = update_state_hash(app_a.world_mut());
        let hash_b = update_state_hash(app_b.world_mut());
        assert_eq!(hash_a, hash_b, "相同场景与 tick 的 v8 哈希一致");

        // 指令/姿态/小队状态进入 v6 哈希。
        assert!(issue_squad_order(
            app_b.world_mut(),
            SquadId(0),
            SquadOrder::SetStance(Stance::Aggressive)
        ));
        let hash_b_order = update_state_hash(app_b.world_mut());
        assert_ne!(hash_a, hash_b_order, "姿态/小队指令变化应改变 v8 哈希");

        // 地形爆炸摘要进入 v6 哈希（远离单位的爆炸也应被捕获）。
        let version_before = app_a.world().resource::<SimTerrainDigest>().version;
        app_a
            .world_mut()
            .resource_mut::<SimTerrainEvents>()
            .explosions
            .push((Vec3::new(40.5, 10.5, 40.5), 4.0));
        step_fixed_tick(app_a.world_mut());
        let digest_after = *app_a.world().resource::<SimTerrainDigest>();
        assert_eq!(digest_after.version, version_before + 1);
        assert!(digest_after.removed_blocks > 0);
        let hash_a_terrain = update_state_hash(app_a.world_mut());
        assert_ne!(hash_a, hash_a_terrain, "地形爆炸摘要变化应改变 v8 哈希");
    }
}
