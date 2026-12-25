//! 纯数据场景解析与 ECS v3 单位部署（复用现有 `scenes/*.ron`）。
//!
//! Phase 1 垂直切片使用平坦 NAV 网格（heights=0）与相同部署块/兵种/数量/初始目标；
//! 地形高度噪声与完整战术 AI/战斗留待后续阶段。

use std::collections::BTreeMap;

use bevy_ecs::prelude::*;
use craft_core::{SquadId, TeamId, UnitId, Vec2, Vec3};
use craft_nav::{FlowField, NavGrid};
use craft_sim_api::UnitState;
use craft_sim_kernel::UnitKind;
use craft_voxel::{BlockRegistry, VoxelWorld, WorldGenConfig};
use serde::Deserialize;

use crate::ai::{AI_DECISION_INTERVAL, SimAiState, SimBattleGroup, role_for_kind};
use crate::components::{
    HorseArcherState, RoseKnightSkill, SimCombat, SimHealth, SimIdentity, SimLod, SimMotion,
    SimOrderState, SimPose,
};
use crate::resources::{
    SimClock, SimDenseIndex, SimIndex, SimNav, SimParams, SimSpecialUnits, SimSquads, SimTerrain,
    SquadEcsState,
};
use crate::separation::SepScratch;
use crate::{SimPool, spawn_unit_bundle};

#[derive(Clone, Debug, Deserialize)]
pub struct SceneConfig {
    pub name: String,
    pub seed: u64,
    pub tick_hz: u32,
    pub map: MapConfig,
    #[serde(default)]
    pub lod: LodConfig,
    pub deployments: Vec<DeploymentConfig>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MapConfig {
    #[serde(default)]
    pub seed: u64,
    pub size_x: usize,
    pub size_z: usize,
    #[serde(default = "default_max_height")]
    pub max_height: usize,
    #[serde(default = "default_base_height")]
    pub base_height: f32,
    #[serde(default = "default_hill_amplitude")]
    pub hill_amplitude: f32,
}

fn default_max_height() -> usize {
    48
}
fn default_base_height() -> f32 {
    10.0
}
fn default_hill_amplitude() -> f32 {
    3.0
}

impl Default for MapConfig {
    fn default() -> Self {
        Self {
            seed: 0,
            size_x: 64,
            size_z: 64,
            max_height: default_max_height(),
            base_height: default_base_height(),
            hill_amplitude: default_hill_amplitude(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct LodConfig {
    pub l0_quota: u32,
    pub l1_quota: u32,
}

impl Default for LodConfig {
    fn default() -> Self {
        Self {
            l0_quota: u32::MAX,
            l1_quota: u32::MAX,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum FormationConfig {
    Line,
    Column,
    Square,
    Wedge,
    Loose,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum StanceConfig {
    Aggressive,
    Defensive,
    HoldFire,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub enum OrderConfig {
    Move(f32, f32),
    AttackMove(f32, f32),
    AttackTarget(u32),
    Charge(f32, f32),
    Retreat(f32, f32),
    Hold,
    Stop,
    SetFormation(FormationConfig),
    SetStance(StanceConfig),
}

impl OrderConfig {
    pub fn target(self) -> Option<Vec2> {
        match self {
            Self::Move(x, z)
            | Self::AttackMove(x, z)
            | Self::Charge(x, z)
            | Self::Retreat(x, z) => Some(Vec2::new(x, z)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct DeploymentConfig {
    pub team: u8,
    pub kind: UnitKind,
    pub formation: FormationConfig,
    pub count: usize,
    pub squads_x: usize,
    pub squads_z: usize,
    pub origin: (f32, f32),
    pub stride: (f32, f32),
    pub order: OrderConfig,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SceneSetupStats {
    pub units: usize,
    pub squads: usize,
    pub unique_flow_targets: usize,
    pub max_radius: f32,
    pub build_ms: f64,
}

pub fn parse_scene(text: &str) -> Result<SceneConfig, String> {
    ron::from_str(text).map_err(|e| format!("parse scene: {e}"))
}

pub fn load_scene(path: &str) -> Result<SceneConfig, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    parse_scene(&text)
}

/// 与主线 `formation_offsets` 同口径的站位计算（Phase 1 只需几何展开）。
fn formation_offsets(formation: FormationConfig, count: usize, spacing: f32) -> Vec<Vec2> {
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
        FormationConfig::Line => {
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                offsets.push(Vec2::new((i as f32 - half) * s, 0.0));
            }
        }
        FormationConfig::Column => {
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                offsets.push(Vec2::new(0.0, (i as f32 - half) * s));
            }
        }
        FormationConfig::Square => {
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
        FormationConfig::Wedge => {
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
        FormationConfig::Loose => {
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

fn clamp_world_to_map(p: Vec2, width: usize, depth: usize) -> Vec2 {
    let max_x = (width as f32 - 1.0).max(1.0);
    let max_z = (depth as f32 - 1.0).max(1.0);
    Vec2::new(p.x.clamp(0.0, max_x), p.y.clamp(0.0, max_z))
}

fn lod_stride_phase(squad_serial: u64, stride: u8) -> (u8, u8) {
    if stride <= 1 {
        return (1, 0);
    }
    let hash = (squad_serial.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as u8;
    (stride, hash & (stride - 1))
}

/// 构建 Phase 1 场景：共享 NavGrid/流场、部署单位热组件与 `SimId` 索引。
pub fn setup_scene(world: &mut World, scene: &SceneConfig) -> SceneSetupStats {
    let started = std::time::Instant::now();
    let width = scene.map.size_x.max(1);
    let depth = scene.map.size_z.max(1);
    let tick_hz = scene.tick_hz.max(1);
    {
        let mut clock = world.resource_mut::<SimClock>();
        clock.tick = 0;
        clock.dt = 1.0 / tick_hz as f32;
    }

    // 与主线同源：体素噪声地形 → 导航高度（允许 ≤3 格高差连通）。
    let world_cfg = WorldGenConfig {
        seed: scene.map.seed,
        size_x: width,
        size_z: depth,
        max_height: scene.map.max_height.max(1),
        base_height: scene.map.base_height,
        hill_amplitude: scene.map.hill_amplitude,
    };
    let voxel = VoxelWorld::generate(BlockRegistry::default_blocks(), &world_cfg);
    let heights = voxel.nav_heights(0, 0, width, depth, 1, scene.map.max_height as i32);
    let grid = NavGrid::from_surface_heights(width, depth, 1.0, Vec2::ZERO, 3.0, heights);

    // 收集唯一目标格并预计算共享流场。
    let mut target_cells: Vec<(i32, i32)> = Vec::new();
    for dep in &scene.deployments {
        let Some(target) = dep.order.target() else {
            continue;
        };
        let target = clamp_world_to_map(target, width, depth);
        if let Some(cell) = grid.world_to_cell(target) {
            target_cells.push(cell);
        }
    }
    target_cells.sort_unstable();
    target_cells.dedup();
    if target_cells.is_empty() {
        target_cells.push((width as i32 / 2, depth as i32 / 2));
    }
    let mut flow_slots: BTreeMap<(i32, i32), u16> = BTreeMap::new();
    let flows: Vec<Option<FlowField>> = target_cells
        .iter()
        .enumerate()
        .map(|(idx, &cell)| {
            flow_slots.insert(cell, idx as u16);
            Some(FlowField::compute(&grid, cell))
        })
        .collect();

    // 按阵营统计 LOD 配额，保持与主线按小队顺序分配 L0/L1/L2 的近似口径。
    let mut team_ids: Vec<u8> = scene.deployments.iter().map(|d| d.team).collect();
    team_ids.sort_unstable();
    team_ids.dedup();
    let team_count = team_ids.len().max(1);
    let l0_quota = scene.lod.l0_quota as usize;
    let l1_quota = scene.lod.l1_quota as usize;
    let team_l0 = if l0_quota == usize::MAX {
        usize::MAX
    } else {
        l0_quota / team_count
    };
    let team_l1 = if l1_quota == usize::MAX {
        usize::MAX
    } else {
        l1_quota / team_count
    };
    let mut used_lod: BTreeMap<u8, (usize, usize)> = BTreeMap::new();

    let mut next_id = 0u32;
    let mut squad_serial = 0u64;
    let mut max_radius = 0.0_f32;
    let mut squad_states: Vec<SquadEcsState> = Vec::new();
    let mut rose_knights: Vec<UnitId> = Vec::new();
    let mut horse_archers: Vec<UnitId> = Vec::new();
    let mut battle_groups: Vec<SimBattleGroup> = Vec::new();
    let mut team_advance_acc: BTreeMap<u8, (Vec2, f32)> = BTreeMap::new();
    let team_centroid_acc: BTreeMap<u8, (Vec2, f32)> = BTreeMap::new();
    for dep in &scene.deployments {
        let team = TeamId(dep.team);
        let stats = dep.kind.default_stats();
        max_radius = max_radius.max(stats.radius);
        let spacing = stats.radius * 2.0 + 0.4;
        let offsets = formation_offsets(dep.formation, dep.count, spacing);
        let target = dep
            .order
            .target()
            .map(|p| clamp_world_to_map(p, width, depth));
        let flow_slot = target
            .and_then(|p| grid.world_to_cell(p))
            .and_then(|cell| flow_slots.get(&cell).copied())
            .unwrap_or(0);
        let state = if target.is_some() {
            UnitState::Moving
        } else {
            UnitState::Idle
        };
        let serial_start = squad_serial;
        let ai_managed = matches!(
            dep.order,
            OrderConfig::AttackMove(..) | OrderConfig::Charge(..) | OrderConfig::Move(..)
        );
        for iz in 0..dep.squads_z.max(1) {
            for ix in 0..dep.squads_x.max(1) {
                let center = Vec2::new(
                    dep.origin.0 + ix as f32 * dep.stride.0,
                    dep.origin.1 + iz as f32 * dep.stride.1,
                );
                let alive = dep.count;
                let entry = used_lod.entry(dep.team).or_insert((0, 0));
                let stride = if l0_quota == usize::MAX && l1_quota == usize::MAX {
                    1
                } else if entry.0.saturating_add(alive) <= team_l0 {
                    entry.0 += alive;
                    1
                } else if entry.1.saturating_add(alive) <= team_l1 {
                    entry.1 += alive;
                    2
                } else {
                    4
                };
                let (lod_stride, lod_phase) = lod_stride_phase(squad_serial, stride);
                let squad_id = SquadId(squad_serial as u32);
                let first_dense = next_id;
                let member_count = offsets.len() as u32;
                let order_offset = Vec2::new(
                    (ix as f32 - (dep.squads_x.max(1) - 1) as f32 * 0.5) * dep.stride.0,
                    (iz as f32 - (dep.squads_z.max(1) - 1) as f32 * 0.5) * dep.stride.1,
                );
                let charge_order = matches!(dep.order, OrderConfig::Charge(..));
                let attack_move = matches!(dep.order, OrderConfig::AttackMove(..));
                for offset in &offsets {
                    let slot_offset = *offset;
                    let pos = center + slot_offset;
                    let y = grid.surface_height_at_world(pos).unwrap_or(0.0);
                    let sim_id = UnitId(next_id);
                    next_id = next_id.wrapping_add(1);
                    let entity = spawn_unit_bundle(
                        world,
                        SimIdentity {
                            sim_id,
                            team,
                            kind: dep.kind,
                            radius: stats.radius,
                            speed: stats.speed,
                        },
                        SimPose {
                            pos: Vec3::new(pos.x, y, pos.y),
                            yaw: 0.0,
                        },
                        SimMotion::default(),
                        SimOrderState {
                            state,
                            order_target: target,
                            flow_slot,
                            slot_offset,
                            charge_order,
                            target: None,
                            squad: Some(squad_id),
                            manual_order: false,
                        },
                        SimHealth { hp: stats.max_hp },
                        SimCombat::default(),
                        SimLod {
                            stride: lod_stride,
                            phase: lod_phase,
                        },
                    );
                    match dep.kind {
                        UnitKind::RoseKnight => {
                            world.entity_mut(entity).insert(RoseKnightSkill::default());
                            rose_knights.push(sim_id);
                        }
                        UnitKind::HorseArcher => {
                            world
                                .entity_mut(entity)
                                .insert(HorseArcherState::new(sim_id, pos));
                            horse_archers.push(sim_id);
                        }
                        _ => {}
                    }
                }
                squad_states.push(SquadEcsState {
                    team: TeamId(dep.team),
                    target: None,
                    next_refresh: squad_serial % 13,
                    leader_dense: if member_count > 0 {
                        first_dense
                    } else {
                        crate::resources::INVALID_DENSE
                    },
                    first_dense,
                    member_count,
                    morale: 1.0,
                    routing: false,
                    rout_target: Vec2::ZERO,
                    rout_next_retarget: 0,
                    last_damage_tick: 0,
                    calm_ticks: 0,
                    order_target: target,
                    flow_slot,
                    order_offset,
                    reached_dest: false,
                    cleanup_sweep: None,
                    attack_move,
                    manual_control: false,
                });
                squad_serial += 1;
            }
        }
        if ai_managed && let Some(objective) = target {
            let sx = dep.squads_x.max(1);
            let sz = dep.squads_z.max(1);
            let home = Vec2::new(
                dep.origin.0 + (sx as f32 - 1.0) * 0.5 * dep.stride.0,
                dep.origin.1 + (sz as f32 - 1.0) * 0.5 * dep.stride.1,
            );
            let squads: Vec<SquadId> = (serial_start..squad_serial)
                .map(|sid| SquadId(sid as u32))
                .collect();
            let offsets: Vec<Vec2> = (0..squads.len())
                .map(|idx| {
                    let ix = (idx % sx) as f32;
                    let iz = (idx / sx) as f32;
                    Vec2::new(
                        (ix - (sx as f32 - 1.0) * 0.5) * dep.stride.0,
                        (iz - (sz as f32 - 1.0) * 0.5) * dep.stride.1,
                    )
                })
                .collect();
            let weight = squads.len() as f32;
            let entry = team_advance_acc
                .entry(dep.team)
                .or_insert((Vec2::ZERO, 0.0));
            entry.0 += objective * weight;
            entry.1 += weight;
            battle_groups.push(SimBattleGroup {
                team: TeamId(dep.team),
                role: role_for_kind(dep.kind),
                squads,
                objective,
                home,
                offsets,
                next_decision_tick: 32 + serial_start % 32,
                committed: false,
                hold_until: 0,
                last_order: None,
            });
        }
    }
    world.resource_mut::<SimIndex>().clear_for_setup();
    // 重新建立索引需按已生成实体登记；为保持 spawn 顺序与 UnitId 一致，这里直接重建。
    // （spawn_unit_bundle 仅负责生成实体，索引由 setup_scene 统一重建，避免每次插入扩容开销。）
    rebuild_index_from_entities(world, next_id);
    world.insert_resource(SimNav {
        grid,
        flows,
        flow_cells: flow_slots,
        flow_requests: Vec::new(),
        flow_computed_total: 0,
        flow_reserved_total: 0,
        max_height: scene.map.max_height.max(1),
    });
    world.insert_resource(SimTerrain(std::sync::Arc::new(voxel)));
    if let Some(mut sep) = world.get_resource_mut::<SepScratch>() {
        sep.max_radius = max_radius;
    }
    rebuild_dense_index(world);
    world.insert_resource(SimSquads {
        states: squad_states,
    });
    world.insert_resource(SimSpecialUnits {
        rose_knights,
        horse_archers,
    });
    let mut campaigns = BTreeMap::new();
    for (team, (sum, weight)) in team_advance_acc {
        let advance = if weight > 0.0 {
            sum / weight
        } else {
            Vec2::ZERO
        };
        let centroid = team_centroid_acc
            .get(&team)
            .filter(|(_, w)| *w > 0.0)
            .map_or(advance, |(c, w)| *c / *w);
        let next = 32 + (u64::from(team) * (AI_DECISION_INTERVAL / 2)) % AI_DECISION_INTERVAL;
        campaigns.insert(
            TeamId(team),
            crate::ai::SimCampaignState::new(advance, centroid, next),
        );
    }
    world.insert_resource(SimAiState {
        groups: battle_groups,
        campaigns,
        decisions: 0,
        orders_issued: 0,
    });
    {
        let mut params = world.resource_mut::<SimParams>();
        params.seed = scene.seed;
        params.tick_hz = tick_hz;
    }
    let _ = world.resource::<SimPool>();
    SceneSetupStats {
        units: next_id as usize,
        squads: squad_serial as usize,
        unique_flow_targets: target_cells.len(),
        max_radius,
        build_ms: started.elapsed().as_secs_f64() * 1000.0,
    }
}

fn rebuild_dense_index(world: &mut World) {
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    {
        let mut query = world.query_filtered::<&SimIdentity, ()>();
        if let Ok(iter) = query.contiguous_iter(world) {
            let mut base = 0u32;
            for identities in iter {
                for (i, identity) in identities.iter().enumerate() {
                    pairs.push((identity.sim_id.0, base + i as u32));
                }
                base += identities.len() as u32;
            }
        }
    }
    let mut index = world.resource_mut::<SimDenseIndex>();
    index.clear();
    for (id, dense) in pairs {
        index.set(UnitId(id), dense);
    }
}

fn rebuild_index_from_entities(world: &mut World, unit_count: u32) {
    // 实体按生成顺序对应 UnitId 0..unit_count；按 SimIdentity 排序建立 Entity 索引。
    let mut pairs: Vec<(u32, Entity)> = {
        let mut query = world.query::<(Entity, &SimIdentity)>();
        query
            .iter(world)
            .map(|(entity, identity)| (identity.sim_id.0, entity))
            .collect()
    };
    pairs.sort_unstable_by_key(|(id, _)| *id);
    debug_assert_eq!(pairs.len(), unit_count as usize);
    let mut index = world.resource_mut::<SimIndex>();
    index.clear_for_setup();
    for (id, entity) in pairs {
        index.insert(UnitId(id), entity);
    }
}
