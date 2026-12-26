//! ECS v3（`craft-sim-ecs`）GUI 后台模拟线程适配层（opt-in：`CRAFT_SIM_BACKEND=ecs-v3`）。
//!
//! 职责：
//! - 将主线 `craft_game` 场景配置映射为 ECS v3 场景配置；
//! - 在独立后台线程中持有 ECS v3 `App`，固定 `SimTick` 步进；
//! - 把 ECS 快照/弹丸/火场/事件/地形变更转换回 GUI 既有 `StepOutput` 接口；
//! - 维护表现层提示（瞄准角/LOD 平滑/攻击动画计时），让渲染层无需感知模拟后端差异。

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use bevy::app::App;
use bevy::ecs::prelude::*;
use craft_core::{IVec3, TeamId, UnitId, Vec3};
use craft_game::{OrderConfig, SceneConfig, VictoryConfig, resolve_winner};
use craft_sim::{
    AiStats, AttackPhase, FirePatchSnapshot, Formation, Order, ProjectileSnapshot, Stance,
    TeamStats, TerrainPatch,
};
use craft_sim_ecs::scene::{
    DeploymentConfig as EcsDeploymentConfig, FormationConfig as EcsFormationConfig,
    LodConfig as EcsLodConfig, MapConfig as EcsMapConfig, OrderConfig as EcsOrderConfig,
    SceneConfig as EcsSceneConfig, StanceConfig as EcsStanceConfig,
};
use craft_sim_ecs::{
    ArrowShotFx, EcsSimPlugin, EcsSnapshotBuffer, EcsUnitSnapshot, SimAiState, SimArrowShots,
    SimClock, SimEventBuffer, SimFirePatch, SimFireState, SimHealth, SimIdentity, SimIndex,
    SimProjectiles, SimTerrain, SimTerrainDigest, SimTerrainPatchBuffer, SquadOrder, issue_order,
    setup_scene, step_fixed_tick,
};
use craft_voxel::VoxelWorld;

use crate::presentation::UnitSnapshot;
use crate::sim_worker::{BufferPool, RecycledBuffers, StepOutput, WorkerCommand, WorkerOrder};

/// 启动 ECS v3 后台线程后回传主线程的初始场景数据。
pub(crate) struct EcsInitData {
    pub world: VoxelWorld,
    pub units: Vec<UnitSnapshot>,
    pub tick_hz: u32,
    pub team_stats: Vec<(TeamId, TeamStats)>,
    pub ai_stats: AiStats,
    pub battle_groups: usize,
}

fn map_order_config(order: &OrderConfig) -> EcsOrderConfig {
    match order {
        OrderConfig::Move(x, z) => EcsOrderConfig::Move(*x, *z),
        OrderConfig::AttackMove(x, z) => EcsOrderConfig::AttackMove(*x, *z),
        OrderConfig::AttackTarget(id) => EcsOrderConfig::AttackTarget(*id),
        OrderConfig::Charge(x, z) => EcsOrderConfig::Charge(*x, *z),
        OrderConfig::Retreat(x, z) => EcsOrderConfig::Retreat(*x, *z),
        OrderConfig::Hold => EcsOrderConfig::Hold,
        OrderConfig::Stop => EcsOrderConfig::Stop,
        OrderConfig::SetFormation(f) => EcsOrderConfig::SetFormation(match f {
            craft_game::FormationConfig::Line => EcsFormationConfig::Line,
            craft_game::FormationConfig::Column => EcsFormationConfig::Column,
            craft_game::FormationConfig::Square => EcsFormationConfig::Square,
            craft_game::FormationConfig::Wedge => EcsFormationConfig::Wedge,
            craft_game::FormationConfig::Loose => EcsFormationConfig::Loose,
        }),
        OrderConfig::SetStance(s) => EcsOrderConfig::SetStance(match s {
            craft_game::StanceConfig::Aggressive => EcsStanceConfig::Aggressive,
            craft_game::StanceConfig::Defensive => EcsStanceConfig::Defensive,
            craft_game::StanceConfig::HoldFire => EcsStanceConfig::HoldFire,
        }),
    }
}

/// 主线场景配置 → ECS v3 场景配置（兵力/阵型/指令/地图参数保持一致）。
pub(crate) fn scene_to_ecs(scene: &SceneConfig) -> EcsSceneConfig {
    EcsSceneConfig {
        name: scene.name.clone(),
        seed: scene.seed,
        tick_hz: scene.tick_hz.max(1),
        map: EcsMapConfig {
            seed: scene.map.seed,
            size_x: scene.map.size_x.max(1),
            size_z: scene.map.size_z.max(1),
            max_height: scene.map.max_height.max(2),
            base_height: scene.map.base_height,
            hill_amplitude: scene.map.hill_amplitude,
        },
        lod: EcsLodConfig {
            l0_quota: scene.lod.l0_quota,
            l1_quota: scene.lod.l1_quota,
        },
        deployments: scene
            .deployments
            .iter()
            .map(|dep| EcsDeploymentConfig {
                team: dep.team,
                kind: dep.kind,
                formation: match dep.formation {
                    craft_game::FormationConfig::Line => EcsFormationConfig::Line,
                    craft_game::FormationConfig::Column => EcsFormationConfig::Column,
                    craft_game::FormationConfig::Square => EcsFormationConfig::Square,
                    craft_game::FormationConfig::Wedge => EcsFormationConfig::Wedge,
                    craft_game::FormationConfig::Loose => EcsFormationConfig::Loose,
                },
                count: dep.count as usize,
                squads_x: dep.squads_x as usize,
                squads_z: dep.squads_z as usize,
                origin: dep.origin,
                stride: dep.stride,
                order: map_order_config(&dep.order),
                stance: match dep.stance {
                    craft_game::StanceConfig::Aggressive => EcsStanceConfig::Aggressive,
                    craft_game::StanceConfig::Defensive => EcsStanceConfig::Defensive,
                    craft_game::StanceConfig::HoldFire => EcsStanceConfig::HoldFire,
                },
            })
            .collect(),
    }
}

fn map_runtime_order(order: &Order) -> SquadOrder {
    match order {
        Order::Move { target } => SquadOrder::Move { target: *target },
        Order::AttackMove { target } => SquadOrder::AttackMove { target: *target },
        Order::AttackTarget { target } => SquadOrder::AttackTarget { target: *target },
        Order::Charge { target } => SquadOrder::Charge { target: *target },
        Order::Retreat { target } => SquadOrder::Retreat { target: *target },
        Order::Hold => SquadOrder::Hold,
        Order::Stop => SquadOrder::Stop,
        Order::SetFormation(f) => SquadOrder::SetFormation(match f {
            Formation::Line => craft_sim_ecs::Formation::Line,
            Formation::Column => craft_sim_ecs::Formation::Column,
            Formation::Square => craft_sim_ecs::Formation::Square,
            Formation::Wedge => craft_sim_ecs::Formation::Wedge,
            Formation::Loose => craft_sim_ecs::Formation::Loose,
        }),
        Order::SetStance(s) => SquadOrder::SetStance(match s {
            Stance::Aggressive => craft_sim_ecs::Stance::Aggressive,
            Stance::Defensive => craft_sim_ecs::Stance::Defensive,
            Stance::HoldFire => craft_sim_ecs::Stance::HoldFire,
        }),
    }
}

fn apply_orders(world: &mut World, orders: &[WorkerOrder]) {
    for o in orders {
        let team = TeamId(o.team);
        let ids: Vec<UnitId> = if o.whole_team {
            let mut query = world.query_filtered::<(&SimIdentity, &SimHealth), ()>();
            let mut ids: Vec<UnitId> = query
                .iter(world)
                .filter(|(identity, health)| identity.team == team && health.hp > 0.0)
                .map(|(identity, _)| identity.sim_id)
                .collect();
            ids.sort_unstable_by_key(|id| id.0);
            ids
        } else {
            let mut ids = Vec::new();
            {
                let index = world.resource::<SimIndex>();
                for raw in &o.unit_ids {
                    let uid = UnitId(*raw);
                    let Some(entity) = index.get(uid) else {
                        continue;
                    };
                    let ok = world
                        .get::<SimIdentity>(entity)
                        .is_some_and(|identity| identity.team == team)
                        && world
                            .get::<SimHealth>(entity)
                            .is_some_and(|health| health.hp > 0.0);
                    if ok {
                        ids.push(uid);
                    }
                }
            }
            ids
        };
        if !ids.is_empty() {
            let _ = issue_order(world, &ids, map_runtime_order(&o.order));
        }
    }
}

fn wrap_angle(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    let tau = std::f32::consts::TAU;
    let shifted = angle + std::f32::consts::PI;
    let wrapped = if shifted >= 0.0 && shifted < tau {
        shifted
    } else if shifted >= tau && shifted < tau * 2.0 {
        shifted - tau
    } else if shifted >= -tau && shifted < 0.0 {
        shifted + tau
    } else {
        shifted.rem_euclid(tau)
    };
    wrapped - std::f32::consts::PI
}

fn lerp_angle(a: f32, b: f32, t: f32) -> f32 {
    wrap_angle(a + wrap_angle(b - a) * t)
}

#[derive(Clone, Copy, Default)]
struct ProjectedEcsState {
    initialized: bool,
    lod_stride: u8,
    lod_phase: u8,
    prev_pos: Vec3,
    cur_pos: Vec3,
    prev_yaw: f32,
    cur_yaw: f32,
    last_update_tick: u64,
    aim_pitch: f32,
}

/// ECS v3 快照 → GUI `UnitSnapshot` 投影：LOD 位置/朝向平滑 + 攻击/瞄准表现提示。
#[derive(Default)]
pub(crate) struct EcsSnapshotProjector {
    states: Vec<ProjectedEcsState>,
}

impl EcsSnapshotProjector {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn ensure_states(&mut self, max_id: usize) {
        if self.states.len() <= max_id {
            self.states
                .resize_with(max_id + 1, ProjectedEcsState::default);
        }
    }

    pub(crate) fn project(
        &mut self,
        tick: u64,
        units: &[EcsUnitSnapshot],
        projectiles: &[craft_sim_ecs::SimProjectile],
        arrow_fx: &[ArrowShotFx],
        out: &mut Vec<UnitSnapshot>,
    ) {
        let mut max_id = units.last().map(|u| u.id.0 as usize).unwrap_or(0);
        for p in projectiles {
            max_id = max_id.max(p.owner.0 as usize);
        }
        for p in arrow_fx {
            max_id = max_id.max(p.owner.0 as usize);
        }
        self.ensure_states(max_id);
        for p in projectiles {
            if p.launch_pitch.is_finite()
                && let Some(st) = self.states.get_mut(p.owner.0 as usize)
            {
                st.aim_pitch = p.launch_pitch;
            }
        }
        for p in arrow_fx {
            if p.launch_pitch.is_finite()
                && let Some(st) = self.states.get_mut(p.owner.0 as usize)
            {
                st.aim_pitch = p.launch_pitch;
            }
        }
        out.clear();
        out.reserve(units.len());
        for s in units {
            let idx = s.id.0 as usize;
            let st = &mut self.states[idx];
            let stride = s.lod_stride.max(1);
            let phase = s.lod_phase;
            if !st.initialized || st.lod_stride != stride || st.lod_phase != phase {
                st.initialized = true;
                st.lod_stride = stride;
                st.lod_phase = phase;
                st.prev_pos = s.pos;
                st.cur_pos = s.pos;
                st.prev_yaw = s.yaw;
                st.cur_yaw = s.yaw;
                st.last_update_tick = tick;
            }
            let (pos, yaw) = if stride <= 1 {
                st.prev_pos = s.pos;
                st.cur_pos = s.pos;
                st.prev_yaw = s.yaw;
                st.cur_yaw = s.yaw;
                st.last_update_tick = tick;
                (s.pos, s.yaw)
            } else {
                if tick % stride as u64 == u64::from(phase) {
                    st.prev_pos = st.cur_pos;
                    st.prev_yaw = st.cur_yaw;
                    st.cur_pos = s.pos;
                    st.cur_yaw = s.yaw;
                    st.last_update_tick = tick;
                }
                let age = tick
                    .saturating_sub(st.last_update_tick)
                    .min(u64::from(stride));
                let t = age as f32 / stride as f32;
                (
                    st.prev_pos.lerp(st.cur_pos, t),
                    lerp_angle(st.prev_yaw, st.cur_yaw, t),
                )
            };
            let max_hp = s.kind.default_stats().max_hp;
            let hp_ratio = if max_hp.is_finite() && max_hp > 0.0 {
                (s.hp / max_hp).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let active = s.kind.active_weapon(s.weapon_mode);
            let attack_elapsed = match s.attack_phase {
                AttackPhase::Idle => f32::INFINITY,
                AttackPhase::Windup => {
                    let windup = active.windup;
                    if windup > 0.0 && s.windup_progress.is_finite() {
                        (s.windup_progress.clamp(0.0, 1.0) * windup).clamp(0.0, windup)
                    } else {
                        f32::INFINITY
                    }
                }
                AttackPhase::Recovery => {
                    let interval = active.interval;
                    if s.attack_cooldown > 0.0 && interval.is_finite() && interval > 0.0 {
                        (interval - s.attack_cooldown).clamp(0.0, interval)
                    } else {
                        f32::INFINITY
                    }
                }
            };
            let charge = if s.kind.def().can_charge {
                if s.charge.is_finite() {
                    s.charge.clamp(0.0, 1.0)
                } else {
                    0.0
                }
            } else {
                0.0
            };
            out.push(UnitSnapshot {
                id: s.id,
                team: s.team,
                kind: s.kind,
                pos,
                yaw,
                hp_ratio,
                morale: if s.morale.is_finite() {
                    s.morale.clamp(0.0, 1.0)
                } else {
                    1.0
                },
                state: s.state,
                attack_elapsed,
                charge,
                aim_pitch: if st.aim_pitch.is_finite() {
                    st.aim_pitch
                } else {
                    0.0
                },
                spin_progress: if s.spin_progress.is_finite() {
                    s.spin_progress.clamp(0.0, 1.0)
                } else {
                    0.0
                },
                weapon_mode: s.weapon_mode,
                weapon_swap_progress: if s.weapon_swap_progress.is_finite() {
                    s.weapon_swap_progress.clamp(0.0, 1.0)
                } else {
                    0.0
                },
                burn_ratio: if s.burn_ratio.is_finite() {
                    s.burn_ratio.clamp(0.0, 1.0)
                } else {
                    0.0
                },
            });
        }
    }
}

fn fill_team_stats(
    snapshot: &[EcsUnitSnapshot],
    teams: &[TeamId],
    initial: &BTreeMap<TeamId, usize>,
    out: &mut Vec<(TeamId, TeamStats)>,
) {
    out.clear();
    let mut alive_counts = vec![0usize; teams.len()];
    for unit in snapshot {
        if let Some(idx) = teams.iter().position(|&team| team == unit.team) {
            alive_counts[idx] += 1;
        }
    }
    for (idx, &team) in teams.iter().enumerate() {
        let alive = alive_counts[idx];
        let total = initial.get(&team).copied().unwrap_or(0);
        out.push((
            team,
            TeamStats {
                initial: total,
                alive,
                casualties: total.saturating_sub(alive),
            },
        ));
    }
}

fn convert_projectile(p: &craft_sim_ecs::SimProjectile) -> ProjectileSnapshot {
    ProjectileSnapshot {
        kind: p.kind,
        team: p.team,
        owner: p.owner,
        attacker: p.attacker,
        pos: p.pos,
        velocity: p.velocity,
        launch_pitch: p.launch_pitch,
    }
}

fn convert_fire_patch(p: &SimFirePatch, dt: f32) -> FirePatchSnapshot {
    FirePatchSnapshot {
        pos: p.pos,
        radius: p.radius,
        remaining: p.remaining_ticks as f32 * dt,
        owner_team: p.owner_team,
        seed: p.seed,
    }
}

/// ECS v3 后台线程主循环。
#[allow(clippy::too_many_arguments)]
pub(crate) fn ecs_worker_main(
    scene: EcsSceneConfig,
    victory: VictoryConfig,
    teams: Vec<TeamId>,
    cmd_rx: Receiver<WorkerCommand>,
    res_tx: Sender<StepOutput>,
    recycle_rx: Receiver<RecycledBuffers>,
    init_tx: Sender<EcsInitData>,
) {
    let workers = std::env::var("CRAFT_SIM_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(4)
        .min(8);
    let mut app = App::new();
    app.add_plugins(EcsSimPlugin::new(workers));
    let _setup = setup_scene(app.world_mut(), &scene);

    let mut world_clone = app.world().resource::<SimTerrain>().0.as_ref().clone();
    // 与主线 build_scene 一致：初始所有体素 Chunk 标脏，渲染侧首帧才能生成完整地形网格。
    world_clone.mark_all_dirty();
    let mut initial: BTreeMap<TeamId, usize> = BTreeMap::new();
    for dep in &scene.deployments {
        *initial.entry(TeamId(dep.team)).or_insert(0) +=
            dep.count * dep.squads_x.max(1) * dep.squads_z.max(1);
    }
    let mut effective_teams = teams;
    for team in initial.keys().copied() {
        if !effective_teams.contains(&team) {
            effective_teams.push(team);
        }
    }
    effective_teams.sort_unstable_by_key(|t| t.0);
    if effective_teams.is_empty() {
        effective_teams.push(TeamId(0));
    }

    let mut projector = EcsSnapshotProjector::new();
    let mut init_units = Vec::new();
    let mut init_team_stats = Vec::new();
    {
        let world = app.world();
        let snapshot = &world.resource::<EcsSnapshotBuffer>().units;
        projector.project(0, snapshot, &[], &[], &mut init_units);
        fill_team_stats(snapshot, &effective_teams, &initial, &mut init_team_stats);
    }
    let (ai_stats, battle_groups) = {
        let ai = app.world().resource::<SimAiState>();
        (
            AiStats {
                decisions: ai.decisions,
                orders_issued: ai.orders_issued,
                last_us: 0,
                max_us: 0,
            },
            ai.groups.len(),
        )
    };
    let tick_hz = scene.tick_hz.max(1);
    let dt = 1.0 / tick_hz as f32;
    let init = EcsInitData {
        world: world_clone,
        units: init_units,
        tick_hz,
        team_stats: init_team_stats,
        ai_stats,
        battle_groups,
    };
    if init_tx.send(init).is_err() {
        return;
    }

    let mut pool = BufferPool::default();
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCommand::Shutdown => break,
            WorkerCommand::Step { orders } => {
                let start = Instant::now();
                apply_orders(app.world_mut(), &orders);
                let RecycledBuffers {
                    mut units,
                    mut projectiles,
                    mut arrow_fx,
                    mut events,
                    mut team_stats,
                } = pool.take(&recycle_rx);
                events.clear();
                arrow_fx.clear();
                step_fixed_tick(app.world_mut());
                let world = app.world_mut();
                let tick_count = world.resource::<SimClock>().tick;
                {
                    let mut event_buf = world.resource_mut::<SimEventBuffer>();
                    events.extend(event_buf.events.drain(..));
                }
                {
                    let fired = &world.resource::<SimArrowShots>().fired_fx;
                    arrow_fx.extend_from_slice(fired);
                }
                projectiles.clear();
                for p in &world.resource::<SimProjectiles>().items {
                    if p.alive {
                        projectiles.push(convert_projectile(p));
                    }
                }
                let mut fire_patches = Vec::new();
                for patch in &world.resource::<SimFireState>().patches {
                    fire_patches.push(convert_fire_patch(patch, dt));
                }
                {
                    let snapshot = &world.resource::<EcsSnapshotBuffer>().units;
                    let ecs_projectiles = &world.resource::<SimProjectiles>().items;
                    projector.project(
                        tick_count,
                        snapshot,
                        ecs_projectiles,
                        &arrow_fx,
                        &mut units,
                    );
                    fill_team_stats(
                        snapshot,
                        &effective_teams,
                        &initial,
                        &mut team_stats,
                    );
                }
                let removed_blocks: Vec<IVec3> = {
                    let mut patch_buf = world.resource_mut::<SimTerrainPatchBuffer>();
                    patch_buf.removed_blocks.drain(..).collect()
                };
                let terrain_version = world.resource::<SimTerrainDigest>().version;
                let terrain_patch = if removed_blocks.is_empty() {
                    None
                } else {
                    Some(TerrainPatch {
                        tick: tick_count,
                        version: terrain_version,
                        solid_count: world.resource::<SimTerrain>().0.solid_count(),
                        removed_blocks,
                    })
                };
                let (ai_stats, battle_groups) = {
                    let ai = world.resource::<SimAiState>();
                    (
                        AiStats {
                            decisions: ai.decisions,
                            orders_issued: ai.orders_issued,
                            last_us: 0,
                            max_us: 0,
                        },
                        ai.groups.len(),
                    )
                };
                let winner = resolve_winner(&victory, &effective_teams, |team| {
                    team_stats
                        .iter()
                        .find(|(t, _)| *t == team)
                        .map(|(_, stats)| *stats)
                        .unwrap_or_default()
                });
                let out = StepOutput {
                    tick_count,
                    units,
                    projectiles,
                    arrow_fx,
                    fire_patches,
                    events,
                    terrain_patch,
                    terrain_version,
                    team_stats,
                    ai_stats,
                    battle_groups,
                    winner,
                    elapsed_ms: start.elapsed().as_secs_f32() * 1000.0,
                };
                if let Err(err) = res_tx.send(out) {
                    let out = err.0;
                    pool.put(RecycledBuffers {
                        units: out.units,
                        projectiles: out.projectiles,
                        arrow_fx: out.arrow_fx,
                        events: out.events,
                        team_stats: out.team_stats,
                    });
                    break;
                }
            }
        }
    }
}
