//! 快照投影层：把模拟层的权威 `SimSnapshot` 投影为表现层 `UnitSnapshot`。
//!
//! 边界职责：
//! - 模拟层只输出权威状态与必要的 LOD/投射物元数据，不保存渲染平滑状态；
//! - 本投影层基于快照历史与 LOD stride/phase 做跨 tick 位置/朝向平滑；
//! - 由权威攻击冷却计算攻击动画计时，由投射物快照反推弓手瞄准俯仰角提示；
//! - 输出字段布局兼容现有渲染器与动作回归台的 `UnitSnapshot`。

use craft_core::Vec3;
use craft_sim::{ProjectileSnapshot, SimSnapshot, SimWorld, UnitKind, UnitSnapshot};

/// 表现层提示：由投影层根据权威快照派生，不写回模拟状态。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RenderHints {
    /// 距上次攻击经过的秒数（冷却结束/未攻击时为 +∞）。
    pub(crate) attack_elapsed: f32,
    /// 骑兵/长矛兵冲锋值（0..=1；其他兵种恒为 0）。
    pub(crate) charge: f32,
    /// 最近一次弹道发射的实际俯仰角（弧度，向上为正）。
    pub(crate) aim_pitch: f32,
}

impl Default for RenderHints {
    fn default() -> Self {
        Self {
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
        }
    }
}

/// 单个单位的投影历史状态（仅存在于 craft-app 投影层）。
#[derive(Clone, Copy, Debug)]
struct ProjectedUnitState {
    initialized: bool,
    lod_stride: u8,
    lod_phase: u8,
    prev_pos: Vec3,
    cur_pos: Vec3,
    prev_yaw: f32,
    cur_yaw: f32,
    aim_pitch: f32,
}

impl Default for ProjectedUnitState {
    fn default() -> Self {
        Self {
            initialized: false,
            lod_stride: 1,
            lod_phase: 0,
            prev_pos: Vec3::ZERO,
            cur_pos: Vec3::ZERO,
            prev_yaw: 0.0,
            cur_yaw: 0.0,
            aim_pitch: 0.0,
        }
    }
}

/// 有状态快照投影器：按单位 id 保存 LOD 平滑边界与最近瞄准角提示。
#[derive(Default)]
pub(crate) struct SnapshotProjector {
    states: Vec<ProjectedUnitState>,
}

impl SnapshotProjector {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 用当前 tick 的权威快照与投射物快照更新投影，并覆盖写入 `out`。
    ///
    /// `tick` 为已完成的模拟步数（与 `SimWorld::tick` 内部递增后的 tick 计数一致）。
    pub(crate) fn project(
        &mut self,
        tick: u64,
        sim: &[SimSnapshot],
        projectiles: &[ProjectileSnapshot],
        out: &mut Vec<UnitSnapshot>,
    ) {
        if let Some(max_id) = sim.iter().map(|s| s.id.0 as usize).max()
            && self.states.len() <= max_id
        {
            self.states
                .resize_with(max_id + 1, ProjectedUnitState::default);
        }
        // 1) 从投射物快照反推最近一次发射仰角：水平分速度不受重力影响，结合兵种初速可还原发射仰角。
        for p in projectiles {
            let idx = p.owner.0 as usize;
            if idx >= self.states.len() {
                continue;
            }
            let pitch = launch_pitch_from_projectile(p);
            if pitch.is_finite() {
                self.states[idx].aim_pitch = pitch;
            }
        }
        out.clear();
        out.reserve(sim.len());
        let processed_tick = tick.saturating_sub(1);
        for s in sim {
            let idx = s.id.0 as usize;
            if idx >= self.states.len() {
                self.states
                    .resize_with(idx + 1, ProjectedUnitState::default);
            }
            let st = &mut self.states[idx];
            let stride = s.lod_stride.max(1);
            let phase = s.lod_phase;
            if !st.initialized {
                st.initialized = true;
                st.lod_stride = stride;
                st.lod_phase = phase;
                st.prev_pos = s.pos;
                st.cur_pos = s.pos;
                st.prev_yaw = s.yaw;
                st.cur_yaw = s.yaw;
            } else if st.lod_stride != stride || st.lod_phase != phase {
                // LOD 重平衡：以旧边界作为平滑起点，再按新步长处理本 tick 的更新边界。
                st.prev_pos = st.cur_pos;
                st.prev_yaw = st.cur_yaw;
                st.lod_stride = stride;
                st.lod_phase = phase;
            }
            let (pos, yaw) = if stride <= 1 {
                st.prev_pos = s.pos;
                st.cur_pos = s.pos;
                st.prev_yaw = s.yaw;
                st.cur_yaw = s.yaw;
                (s.pos, s.yaw)
            } else {
                // 模拟 LOD 步长恒为 2 的幂（1/2/4），位掩码判断本 tick 是否为该单位的更新边界。
                if (processed_tick & (stride as u64 - 1)) == phase as u64 {
                    st.prev_pos = st.cur_pos;
                    st.prev_yaw = st.cur_yaw;
                    st.cur_pos = s.pos;
                    st.cur_yaw = s.yaw;
                }
                let first_update = phase as u64 + 1;
                if tick < first_update {
                    (st.cur_pos, st.cur_yaw)
                } else {
                    let age = (tick - first_update) % stride as u64;
                    let t = age as f32 / stride as f32;
                    (
                        st.prev_pos.lerp(st.cur_pos, t),
                        lerp_angle(st.prev_yaw, st.cur_yaw, t),
                    )
                }
            };
            let hints = project_hints(s, st.aim_pitch);
            out.push(UnitSnapshot {
                id: s.id,
                team: s.team,
                kind: s.kind,
                pos,
                yaw,
                hp_ratio: s.hp_ratio,
                morale: s.morale,
                state: s.state,
                attack_elapsed: hints.attack_elapsed,
                charge: hints.charge,
                aim_pitch: hints.aim_pitch,
            });
        }
    }
}

/// 从权威快照推导表现层提示（攻击计时、冲锋值、瞄准角）。
fn project_hints(s: &SimSnapshot, aim_pitch: f32) -> RenderHints {
    let interval = s.kind.default_stats().attack_interval;
    let attack_elapsed = if s.attack_cooldown > 0.0 && interval.is_finite() && interval > 0.0 {
        (interval - s.attack_cooldown).clamp(0.0, interval)
    } else {
        f32::INFINITY
    };
    let charge = if matches!(s.kind, UnitKind::Cavalry | UnitKind::Spearman) {
        s.charge.clamp(0.0, 1.0)
    } else {
        0.0
    };
    RenderHints {
        attack_elapsed,
        charge,
        aim_pitch: if aim_pitch.is_finite() { aim_pitch } else { 0.0 },
    }
}

/// 由投射物快照速度与发射兵种初速还原发射仰角（弧度，向上为正）。
fn launch_pitch_from_projectile(p: &ProjectileSnapshot) -> f32 {
    let speed = p.attacker.default_stats().projectile_speed;
    if !p.velocity.is_finite() || !speed.is_finite() || speed <= 0.0 {
        return 0.0;
    }
    let horizontal = (p.velocity.x * p.velocity.x + p.velocity.z * p.velocity.z).sqrt();
    let vy = (speed * speed - horizontal * horizontal).max(0.0).sqrt();
    let pitch = vy.atan2(horizontal);
    if pitch.is_finite() { pitch } else { 0.0 }
}

fn wrap_angle(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    let tau = std::f32::consts::TAU;
    (angle + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI
}

fn lerp_angle(a: f32, b: f32, t: f32) -> f32 {
    wrap_angle(a + wrap_angle(b - a) * t)
}

/// 场景初始化时把初始模拟快照投影为渲染快照。
pub(crate) fn project_initial_snapshot(sim: &SimWorld, out: &mut Vec<UnitSnapshot>) {
    let mut sim_snapshots = Vec::new();
    sim.units_snapshot(&mut sim_snapshots);
    let mut projector = SnapshotProjector::new();
    projector.project(0, &sim_snapshots, &[], out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::{TeamId, TerrainQuery, UnitId, Vec2, Vec3};
    use craft_nav::NavGrid;
    use craft_sim::{Formation, Order, SimConfig, UnitState};

    struct FlatTerrain;

    impl TerrainQuery for FlatTerrain {
        fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
            y < 0
        }

        fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
            Some(0.0)
        }

        fn raycast(&self, _origin: Vec3, _dir: Vec3, _max_distance: f32) -> Option<craft_core::RayHit> {
            None
        }
    }

    fn flat_grid() -> NavGrid {
        const GRID: usize = 64;
        NavGrid::from_surface_heights(
            GRID,
            GRID,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); GRID * GRID],
        )
    }

    #[test]
    fn l2_projected_snapshot_advances_smoothly_every_tick() {
        let cfg = SimConfig {
            l0_quota: 0,
            l1_quota: 0,
            separation_strength: 0.0,
            ..SimConfig::default()
        };
        let mut w = SimWorld::new(flat_grid(), cfg);
        let terrain = FlatTerrain;
        let sq = w.spawn_squad(
            UnitKind::Swordsman,
            TeamId(0),
            Vec2::new(32.0, 10.0),
            1,
            Formation::Line,
        );
        w.issue_squad_order(
            sq,
            Order::Move {
                target: Vec2::new(32.0, 60.0),
            },
        );
        w.assign_simulation_lod();
        assert_eq!(w.sim_lod_counts(), [0, 0, 1], "unit must be L2");

        let mut projector = SnapshotProjector::new();
        let mut sim_snap = Vec::new();
        let mut proj_snap = Vec::new();
        let mut out = Vec::new();
        w.units_snapshot(&mut sim_snap);
        w.projectiles_snapshot(&mut proj_snap);
        projector.project(0, &sim_snap, &proj_snap, &mut out);
        let mut prev_z = out[0].pos.z;
        let mut steps = Vec::new();
        for tick in 1..=28u64 {
            w.tick(&terrain);
            w.units_snapshot(&mut sim_snap);
            w.projectiles_snapshot(&mut proj_snap);
            projector.project(tick, &sim_snap, &proj_snap, &mut out);
            let z = out[0].pos.z;
            steps.push(z - prev_z);
            prev_z = z;
        }
        let expected = UnitKind::Swordsman.default_stats().speed / 32.0;
        for (i, &d) in steps.iter().enumerate().skip(10) {
            assert!(
                (d - expected).abs() < expected * 0.25,
                "投影层 L2 快照应每 tick 平滑推进: step[{i}]={d}, expected≈{expected}, all={steps:?}"
            );
        }
    }

    #[test]
    fn projector_derives_aim_pitch_and_attack_hints() {
        let terrain = FlatTerrain;
        let mut w = SimWorld::new(flat_grid(), SimConfig::default());
        let archer = w.spawn_unit(UnitKind::HighArcArcher, TeamId(0), Vec2::new(10.0, 10.0));
        let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(26.0, 10.0));
        w.issue_order(&[archer], Order::Hold);
        w.issue_order(&[target], Order::Hold);

        let mut projector = SnapshotProjector::new();
        let mut sim_snap = Vec::new();
        let mut proj_snap = Vec::new();
        let mut out = Vec::new();
        w.units_snapshot(&mut sim_snap);
        w.projectiles_snapshot(&mut proj_snap);
        projector.project(0, &sim_snap, &proj_snap, &mut out);
        let initial = out.iter().find(|s| s.id == archer).unwrap();
        assert_eq!(initial.aim_pitch, 0.0, "未射击前瞄准角提示应为 0");

        for tick in 1..=240u64 {
            w.tick(&terrain);
            w.units_snapshot(&mut sim_snap);
            w.projectiles_snapshot(&mut proj_snap);
            projector.project(tick, &sim_snap, &proj_snap, &mut out);
            if let Some(p) = proj_snap.iter().find(|p| p.owner == archer) {
                let s = out.iter().find(|s| s.id == archer).unwrap();
                let speed = p.attacker.default_stats().projectile_speed;
                let h = (p.velocity.x * p.velocity.x + p.velocity.z * p.velocity.z).sqrt();
                let expected = (speed * speed - h * h).max(0.0).sqrt().atan2(h);
                assert!(
                    (s.aim_pitch - expected).abs() < 1e-3,
                    "投影层瞄准角应与实际弹道一致: got={}, expected={expected}",
                    s.aim_pitch
                );
                assert!(s.aim_pitch > 1.0, "高抛弓手应明显仰射: {}", s.aim_pitch);
                assert!(
                    s.attack_elapsed.is_finite(),
                    "开火后应生成有限攻击计时提示"
                );
                return;
            }
        }
        panic!("高抛弓手应在射程内开火");
    }

    #[test]
    fn projector_maps_attack_cooldown_and_charge_hints() {
        let sim = [SimSnapshot {
            id: UnitId(0),
            team: TeamId(0),
            kind: UnitKind::Cavalry,
            pos: Vec3::ZERO,
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Attacking,
            attack_cooldown: 0.25,
            charge: 0.6,
            lod_stride: 1,
            lod_phase: 0,
        }];
        let mut projector = SnapshotProjector::new();
        let mut out = Vec::new();
        projector.project(1, &sim, &[], &mut out);
        let interval = UnitKind::Cavalry.default_stats().attack_interval;
        let expected = (interval - 0.25).clamp(0.0, interval);
        assert!((out[0].attack_elapsed - expected).abs() < 1e-6);
        assert!((out[0].charge - 0.6).abs() < 1e-6);

        let mut swordsman = sim[0];
        swordsman.kind = UnitKind::Swordsman;
        projector.project(2, &[swordsman], &[], &mut out);
        assert_eq!(out[0].charge, 0.0, "非骑兵/长矛兵不应输出冲锋提示");
    }
}
