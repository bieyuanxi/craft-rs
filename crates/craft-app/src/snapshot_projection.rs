//! 快照投影层：把模拟层的权威 `SimSnapshot` 投影为表现层 `UnitSnapshot`。
//!
//! 边界职责：
//! - 模拟层只输出权威状态与必要的 LOD/投射物元数据，不保存渲染平滑状态；
//! - 本投影层基于快照历史与 LOD stride/phase 做跨 tick 位置/朝向平滑；
//! - 由权威攻击阶段/前摇进度/冷却计算攻击动画计时，由投射物快照/开火事件携带的权威发射俯仰角生成瞄准提示；
//! - 输出字段布局兼容现有渲染器与动作回归台的 `UnitSnapshot`。

use craft_core::Vec3;
use craft_sim::{AttackPhase, ProjectileSnapshot, SimEvent, SimSnapshot, SimWorld};

use crate::presentation::UnitSnapshot;

/// 表现层提示：由投影层根据权威快照派生，不写回模拟状态。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RenderHints {
    /// 距上次攻击经过的秒数（冷却结束/未攻击时为 +∞）。
    pub(crate) attack_elapsed: f32,
    /// 骑兵/长矛兵冲锋值（0..=1；其他兵种恒为 0）。
    pub(crate) charge: f32,
    /// 最近一次弹道发射的实际俯仰角（弧度，向上为正）。
    pub(crate) aim_pitch: f32,
    /// 玫瑰骑士旋转大剑技能进度（0..=1）。
    pub(crate) spin_progress: f32,
}

impl Default for RenderHints {
    fn default() -> Self {
        Self {
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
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

    fn ensure_states(&mut self, max_id: usize) {
        if self.states.len() <= max_id {
            self.states
                .resize_with(max_id + 1, ProjectedUnitState::default);
        }
    }

    fn update_aim_pitch(&mut self, projectiles: &[ProjectileSnapshot], events: &[SimEvent]) {
        // 1) 投射物快照直接携带权威发射仰角（含下射负号），不依赖从飞行速度反推。
        for p in projectiles {
            let idx = p.owner.0 as usize;
            if idx >= self.states.len() {
                continue;
            }
            if p.launch_pitch.is_finite() {
                self.states[idx].aim_pitch = p.launch_pitch;
            }
        }
        // 2) 开火事件覆盖弹丸在发射同一 tick 即命中/销毁、未进入投射物快照的场景。
        for ev in events {
            if let SimEvent::Shot {
                owner,
                launch_pitch,
            } = ev
                && launch_pitch.is_finite()
            {
                let idx = owner.0 as usize;
                if idx < self.states.len() {
                    self.states[idx].aim_pitch = *launch_pitch;
                }
            }
        }
    }

    #[inline]
    fn project_snapshot(
        &mut self,
        tick: u64,
        processed_tick: u64,
        s: &SimSnapshot,
        out: &mut Vec<UnitSnapshot>,
    ) {
        let idx = s.id.0 as usize;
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
            // LOD 重平衡：与旧实现保持一致，直接重置到当前权威位置，
            // 避免沿用旧 LOD 插值出的过期 cur_pos 造成短暂停顿或回退。
            st.prev_pos = s.pos;
            st.cur_pos = s.pos;
            st.prev_yaw = s.yaw;
            st.cur_yaw = s.yaw;
            st.lod_stride = stride;
            st.lod_phase = phase;
        }
        let (pos, yaw) = if stride <= 1 {
            // stride=1 单位直接使用权威位置，无需每 tick 写回 prev/cur 插值状态。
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
                // stride 为 2/4 的幂，直接掩码取余避免逐单位整数除法。
                let age = (tick - first_update) & (stride as u64 - 1);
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
            spin_progress: hints.spin_progress,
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

    /// 用当前 tick 的权威快照切片更新投影并覆盖写入 `out`。
    ///
    /// 保留为投影单测/非 worker 路径的切片入口；GUI worker 走 `project_world` 流式路径。
    /// `tick` 为已完成的模拟步数（与 `SimWorld::tick` 内部递增后的 tick 计数一致）。
    #[cfg(test)]
    pub(crate) fn project(
        &mut self,
        tick: u64,
        sim: &[SimSnapshot],
        projectiles: &[ProjectileSnapshot],
        events: &[SimEvent],
        out: &mut Vec<UnitSnapshot>,
    ) {
        // 模拟快照按 UnitId 升序（SimWorld::units_snapshot 保证），末项即最大 id。
        if let Some(last) = sim.last() {
            self.ensure_states(last.id.0 as usize);
        }
        self.update_aim_pitch(projectiles, events);
        out.clear();
        out.reserve(sim.len());
        let processed_tick = tick.saturating_sub(1);
        for s in sim {
            self.project_snapshot(tick, processed_tick, s, out);
        }
    }

    /// 直接从模拟世界流式消费权威快照并投影，避免 worker 构造/读取整块 `Vec<SimSnapshot>`。
    pub(crate) fn project_world(
        &mut self,
        tick: u64,
        sim: &SimWorld,
        projectiles: &[ProjectileSnapshot],
        events: &[SimEvent],
        out: &mut Vec<UnitSnapshot>,
    ) {
        let slots = sim.slot_counts().unit_slots;
        if slots > 0 {
            self.ensure_states(slots - 1);
        }
        self.update_aim_pitch(projectiles, events);
        out.clear();
        out.reserve(slots);
        let processed_tick = tick.saturating_sub(1);
        sim.for_each_unit_snapshot(|s| {
            self.project_snapshot(tick, processed_tick, &s, out);
        });
    }
}

/// 从权威快照推导表现层提示（攻击计时、冲锋值、瞄准角）。
fn project_hints(s: &SimSnapshot, aim_pitch: f32) -> RenderHints {
    // Idle units never need the active weapon catalog lookup; most 300k units are idle.
    let attack_elapsed = match s.attack_phase {
        AttackPhase::Idle => f32::INFINITY,
        AttackPhase::Windup => {
            let active = s.kind.active_weapon(s.weapon_mode);
            let windup = active.windup;
            if windup > 0.0 && s.windup_progress.is_finite() {
                (s.windup_progress.clamp(0.0, 1.0) * windup).clamp(0.0, windup)
            } else {
                f32::INFINITY
            }
        }
        AttackPhase::Recovery => {
            let active = s.kind.active_weapon(s.weapon_mode);
            let interval = active.interval;
            if s.attack_cooldown > 0.0 && interval.is_finite() && interval > 0.0 {
                (interval - s.attack_cooldown).clamp(0.0, interval)
            } else {
                f32::INFINITY
            }
        }
    };
    let charge = if s.kind.def().can_charge {
        s.charge.clamp(0.0, 1.0)
    } else {
        0.0
    };
    RenderHints {
        attack_elapsed,
        charge,
        aim_pitch: if aim_pitch.is_finite() {
            aim_pitch
        } else {
            0.0
        },
        spin_progress: if s.spin_progress.is_finite() {
            s.spin_progress.clamp(0.0, 1.0)
        } else {
            0.0
        },
    }
}

fn wrap_angle(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    let tau = std::f32::consts::TAU;
    let shifted = angle + std::f32::consts::PI;
    // 与 craft-sim::util::wrap_angle 同款逐位等价快速折叠，避开热路径 fmodf。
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

/// 场景初始化时把初始模拟快照投影为渲染快照。
pub(crate) fn project_initial_snapshot(sim: &SimWorld, out: &mut Vec<UnitSnapshot>) {
    let mut projector = SnapshotProjector::new();
    projector.project_world(0, sim, &[], &[], out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::{TeamId, TerrainQuery, UnitId, Vec2, Vec3};
    use craft_nav::NavGrid;
    use craft_sim::{Formation, Order, SimConfig, UnitKind, UnitState};

    struct FlatTerrain;

    impl TerrainQuery for FlatTerrain {
        fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
            y < 0
        }

        fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
            Some(0.0)
        }

        fn raycast(
            &self,
            _origin: Vec3,
            _dir: Vec3,
            _max_distance: f32,
        ) -> Option<craft_core::RayHit> {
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

    /// 高台（x < 20 高度 10）到低地（高度 0）的地形，用于验证高打低负仰角。
    struct HighLowTerrain;

    impl TerrainQuery for HighLowTerrain {
        fn is_solid(&self, x: i32, y: i32, _z: i32) -> bool {
            y < if x < 20 { 10 } else { 0 }
        }

        fn surface_height(&self, x: i32, _z: i32) -> Option<f32> {
            Some(if x < 20 { 10.0 } else { 0.0 })
        }

        fn raycast(
            &self,
            _origin: Vec3,
            _dir: Vec3,
            _max_distance: f32,
        ) -> Option<craft_core::RayHit> {
            None
        }
    }

    fn high_low_grid() -> NavGrid {
        const GRID: usize = 64;
        let mut heights = vec![Some(0.0); GRID * GRID];
        for z in 0..GRID {
            for x in 0..GRID {
                if x < 20 {
                    heights[z * GRID + x] = Some(10.0);
                }
            }
        }
        NavGrid::from_surface_heights(GRID, GRID, 1.0, Vec2::ZERO, 20.0, heights)
    }

    fn moving_snapshot(id: u32, x: f32, stride: u8, phase: u8) -> SimSnapshot {
        SimSnapshot {
            id: UnitId(id),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::new(x, 0.0, 0.0),
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Moving,
            attack_cooldown: 0.0,
            attack_phase: AttackPhase::Idle,
            windup_progress: 0.0,
            charge: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            lod_stride: stride,
            lod_phase: phase,
        }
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
        projector.project(0, &sim_snap, &proj_snap, &[], &mut out);
        let mut prev_z = out[0].pos.z;
        let mut steps = Vec::new();
        for tick in 1..=28u64 {
            w.tick(&terrain);
            w.units_snapshot(&mut sim_snap);
            w.projectiles_snapshot(&mut proj_snap);
            projector.project(tick, &sim_snap, &proj_snap, &[], &mut out);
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
        let mut events = Vec::new();
        let mut out = Vec::new();
        w.units_snapshot(&mut sim_snap);
        w.projectiles_snapshot(&mut proj_snap);
        projector.project(0, &sim_snap, &proj_snap, &[], &mut out);
        let initial = out.iter().find(|s| s.id == archer).unwrap();
        assert_eq!(initial.aim_pitch, 0.0, "未射击前瞄准角提示应为 0");

        for tick in 1..=240u64 {
            w.tick(&terrain);
            w.drain_events(&mut events);
            w.units_snapshot(&mut sim_snap);
            w.projectiles_snapshot(&mut proj_snap);
            projector.project(tick, &sim_snap, &proj_snap, &events, &mut out);
            if let Some(p) = proj_snap.iter().find(|p| p.owner == archer) {
                let s = out.iter().find(|s| s.id == archer).unwrap();
                let g = 9.8 * p.attacker.default_stats().projectile_gravity;
                let h = (p.velocity.x * p.velocity.x + p.velocity.z * p.velocity.z).sqrt();
                // 快照弹丸已经过一 tick 重力，还原初速竖直分量后反推发射仰角。
                let vy0 = p.velocity.y + g / 32.0;
                let expected = vy0.atan2(h);
                assert!(
                    (p.launch_pitch - expected).abs() < 1e-3,
                    "投射物快照应携带权威发射仰角: got={}, expected={expected}",
                    p.launch_pitch
                );
                assert!(
                    (s.aim_pitch - p.launch_pitch).abs() < 1e-6,
                    "投影层瞄准角应直接采用权威发射仰角: got={}, expected={}",
                    s.aim_pitch,
                    p.launch_pitch
                );
                assert!(
                    s.aim_pitch > 0.15 && s.aim_pitch <= std::f32::consts::FRAC_PI_4 + 0.02,
                    "近距高抛弓手应使用低弧兜底且不超过 45°: {}",
                    s.aim_pitch
                );
                assert!(s.attack_elapsed.is_finite(), "开火后应生成有限攻击计时提示");
                return;
            }
        }
        panic!("高抛弓手应在射程内开火");
    }

    #[test]
    fn projector_preserves_downhill_negative_aim_pitch() {
        let terrain = HighLowTerrain;
        for kind in [UnitKind::Archer, UnitKind::Cannon] {
            let mut w = SimWorld::new(high_low_grid(), SimConfig::default());
            let shooter = w.spawn_unit(kind, TeamId(0), Vec2::new(10.5, 10.5));
            let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(30.5, 10.5));
            w.issue_order(&[shooter], Order::Hold);
            w.issue_order(&[target], Order::Hold);

            let mut projector = SnapshotProjector::new();
            let mut sim_snap = Vec::new();
            let mut proj_snap = Vec::new();
            let mut events = Vec::new();
            let mut out = Vec::new();
            w.units_snapshot(&mut sim_snap);
            projector.project(0, &sim_snap, &[], &[], &mut out);

            let mut saw_shot = false;
            for tick in 1..=240u64 {
                w.tick(&terrain);
                w.drain_events(&mut events);
                w.units_snapshot(&mut sim_snap);
                w.projectiles_snapshot(&mut proj_snap);
                projector.project(tick, &sim_snap, &proj_snap, &events, &mut out);
                let shot_pitch = events.iter().find_map(|e| match e {
                    SimEvent::Shot {
                        owner,
                        launch_pitch,
                    } if *owner == shooter => Some(*launch_pitch),
                    _ => None,
                });
                let snapshot_pitch = proj_snap
                    .iter()
                    .find(|p| p.owner == shooter)
                    .map(|p| p.launch_pitch);
                if let Some(pitch) = shot_pitch.or(snapshot_pitch) {
                    assert!(
                        pitch < -0.05,
                        "{kind:?} 高打低应得到负仰角（下射）: {pitch}"
                    );
                    let s = out.iter().find(|s| s.id == shooter).unwrap();
                    assert!(
                        s.aim_pitch < -0.05,
                        "{kind:?} 投影层应保留下射负号: {}",
                        s.aim_pitch
                    );
                    assert!(
                        (s.aim_pitch - pitch).abs() < 1e-6,
                        "{kind:?} 投影层瞄准角应与权威发射仰角一致: got={}, expected={pitch}",
                        s.aim_pitch
                    );
                    saw_shot = true;
                    break;
                }
            }
            assert!(saw_shot, "{kind:?} 应在射程内开火");
        }
    }

    #[test]
    fn projector_updates_aim_pitch_when_shot_impacts_same_tick() {
        let terrain = FlatTerrain;
        let mut w = SimWorld::new(flat_grid(), SimConfig::default());
        let archer = w.spawn_unit(UnitKind::Archer, TeamId(0), Vec2::new(10.0, 10.0));
        // 目标紧贴射手，弹丸在发射同一 tick 即命中并从活跃列表移除。
        let target = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.6, 10.0));
        w.issue_order(&[archer], Order::Hold);
        w.issue_order(&[target], Order::Hold);

        let mut projector = SnapshotProjector::new();
        let mut sim_snap = Vec::new();
        let mut proj_snap = Vec::new();
        let mut events = Vec::new();
        let mut out = Vec::new();
        w.units_snapshot(&mut sim_snap);
        projector.project(0, &sim_snap, &[], &[], &mut out);

        let mut saw_same_tick_impact = false;
        for tick in 1..=240u64 {
            w.tick(&terrain);
            w.drain_events(&mut events);
            w.units_snapshot(&mut sim_snap);
            w.projectiles_snapshot(&mut proj_snap);
            projector.project(tick, &sim_snap, &proj_snap, &events, &mut out);
            if let Some(pitch) = events.iter().find_map(|e| match e {
                SimEvent::Shot {
                    owner,
                    launch_pitch,
                } if *owner == archer => Some(*launch_pitch),
                _ => None,
            }) {
                assert!(
                    proj_snap.iter().all(|p| p.owner != archer),
                    "首 tick 命中的弹丸不应出现在投射物快照中"
                );
                let s = out.iter().find(|s| s.id == archer).unwrap();
                assert!(
                    (s.aim_pitch - pitch).abs() < 1e-6,
                    "开火事件应覆盖首 tick 命中场景: got={}, expected={pitch}",
                    s.aim_pitch
                );
                saw_same_tick_impact = true;
                break;
            }
        }
        assert!(saw_same_tick_impact, "弓手应在贴脸目标处开火并同 tick 命中");
    }

    #[test]
    fn projector_rebalance_resets_to_authoritative_position_without_regression() {
        let mut projector = SnapshotProjector::new();
        let mut out = Vec::new();
        // 前 5 个 tick 为 L0（stride=1），投影位置应严格跟随权威位置。
        for tick in 0..=4u64 {
            let snap = [moving_snapshot(0, tick as f32, 1, 0)];
            projector.project(tick, &snap, &[], &[], &mut out);
            assert!((out[0].pos.x - tick as f32).abs() < 1e-5);
        }
        // 第 5 tick 起重平衡为 stride=2, phase=1；应重置到当前权威位置并保持连续推进。
        let mut prev_x = out[0].pos.x;
        for tick in 5..=12u64 {
            let snap = [moving_snapshot(0, tick as f32, 2, 1)];
            projector.project(tick, &snap, &[], &[], &mut out);
            let x = out[0].pos.x;
            if tick == 5 {
                assert!(
                    (x - 5.0).abs() < 1e-5,
                    "LOD 重平衡当 tick 应重置到当前权威位置: {x}"
                );
            }
            assert!(
                x >= prev_x - 1e-5,
                "LOD 重平衡前后不应回退: tick={tick}, prev={prev_x}, x={x}"
            );
            assert!(
                x - prev_x <= 1.5,
                "LOD 重平衡前后不应跳变: tick={tick}, prev={prev_x}, x={x}"
            );
            prev_x = x;
        }
        assert!(prev_x > 5.0, "重平衡后应继续平滑推进: {prev_x}");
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
            attack_phase: AttackPhase::Recovery,
            windup_progress: 0.0,
            charge: 0.6,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            lod_stride: 1,
            lod_phase: 0,
        }];
        let mut projector = SnapshotProjector::new();
        let mut out = Vec::new();
        projector.project(1, &sim, &[], &[], &mut out);
        let interval = UnitKind::Cavalry.default_stats().attack_interval;
        let expected = (interval - 0.25).clamp(0.0, interval);
        assert!((out[0].attack_elapsed - expected).abs() < 1e-6);
        assert!((out[0].charge - 0.6).abs() < 1e-6);

        let mut swordsman = sim[0];
        swordsman.kind = UnitKind::Swordsman;
        projector.project(2, &[swordsman], &[], &[], &mut out);
        assert_eq!(out[0].charge, 0.0, "非骑兵/长矛兵不应输出冲锋提示");
    }

    #[test]
    fn projector_maps_windup_progress_to_animation_peak_on_hit_frame() {
        let sim = [SimSnapshot {
            id: UnitId(0),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::ZERO,
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Attacking,
            attack_cooldown: 0.0,
            attack_phase: AttackPhase::Windup,
            windup_progress: 1.0,
            charge: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
            lod_stride: 1,
            lod_phase: 0,
        }];
        let mut projector = SnapshotProjector::new();
        let mut out = Vec::new();
        projector.project(1, &sim, &[], &[], &mut out);
        let duration = UnitKind::Swordsman
            .def()
            .action
            .fixed_attack_duration
            .unwrap();
        assert!(
            (out[0].attack_elapsed - duration * 0.5).abs() < 1e-5,
            "前摇满进度应映射到挥砍包络峰值: elapsed={} peak={}",
            out[0].attack_elapsed,
            duration * 0.5
        );
        // 命中帧后进入 Recovery：冷却=间隔-前摇，攻击经过时间恰好回到前摇时长（峰值帧）。
        let mut recovery = sim[0];
        recovery.attack_phase = AttackPhase::Recovery;
        recovery.windup_progress = 0.0;
        let interval = UnitKind::Swordsman.default_stats().attack_interval;
        recovery.attack_cooldown = interval - duration * 0.5;
        projector.project(2, &[recovery], &[], &[], &mut out);
        assert!(
            (out[0].attack_elapsed - duration * 0.5).abs() < 1e-5,
            "命中帧当 tick 动画应保持在峰值: elapsed={}",
            out[0].attack_elapsed
        );
        // Idle 阶段即使残留冷却也不播放普通攻击动作（起手被取消）。
        let mut idle = recovery;
        idle.attack_phase = AttackPhase::Idle;
        projector.project(3, &[idle], &[], &[], &mut out);
        assert!(
            out[0].attack_elapsed.is_infinite(),
            "Idle 阶段不应从冷却反推攻击动画"
        );
    }
    #[test]
    fn projector_maps_and_clamps_burn_ratio() {
        let base = SimSnapshot {
            id: UnitId(0),
            team: TeamId(0),
            kind: UnitKind::Swordsman,
            pos: Vec3::ZERO,
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Moving,
            attack_cooldown: 0.0,
            attack_phase: AttackPhase::Idle,
            windup_progress: 0.0,
            charge: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 1.4,
            lod_stride: 1,
            lod_phase: 0,
        };
        let mut projector = SnapshotProjector::new();
        let mut out = Vec::new();
        projector.project(1, &[base], &[], &[], &mut out);
        assert!((out[0].burn_ratio - 1.0).abs() < 1e-6);
        let mut cold = base;
        cold.burn_ratio = -0.2;
        projector.project(2, &[cold], &[], &[], &mut out);
        assert_eq!(out[0].burn_ratio, 0.0);
    }
    #[test]
    fn projector_replaces_reused_output_buffer_and_uses_authoritative_stride1_pose() {
        let mut projector = SnapshotProjector::new();
        let mut out = Vec::new();
        let a = moving_snapshot(0, 1.0, 1, 0);
        let b = moving_snapshot(1, 2.0, 1, 0);
        projector.project(1, &[a, b], &[], &[], &mut out);
        assert_eq!(out.len(), 2);

        // Reuse the same output buffer for a tick with only unit 0 alive/moved.
        let moved = moving_snapshot(0, 5.0, 1, 0);
        projector.project(2, &[moved], &[], &[], &mut out);
        assert_eq!(out.len(), 1, "stale UnitSnapshot entries must be cleared");
        assert_eq!(out[0].id, UnitId(0));
        assert_eq!(out[0].pos, Vec3::new(5.0, 0.0, 0.0));
    }

    #[test]
    fn projection_wrap_angle_fast_path_matches_rem_euclid_bitwise() {
        let old = |angle: f32| {
            if !angle.is_finite() {
                return 0.0;
            }
            let tau = std::f32::consts::TAU;
            (angle + std::f32::consts::PI).rem_euclid(tau) - std::f32::consts::PI
        };
        let values = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            std::f32::consts::PI,
            -std::f32::consts::PI,
            std::f32::consts::TAU,
            -std::f32::consts::TAU,
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::FRAC_PI_2 * 3.0,
            -std::f32::consts::FRAC_PI_2 * 3.0,
            100.0,
            -100.0,
            f32::MAX,
            f32::MIN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        for &value in &values {
            assert_eq!(
                wrap_angle(value).to_bits(),
                old(value).to_bits(),
                "angle={value:?}"
            );
        }
        let mut bits = 0u32;
        loop {
            let value = f32::from_bits(bits);
            if value.is_finite() && value.abs() <= 16.0 {
                assert_eq!(
                    wrap_angle(value).to_bits(),
                    old(value).to_bits(),
                    "bits={bits:#x}"
                );
            }
            bits = bits.wrapping_add(0x10001);
            if bits < 0x10001 {
                break;
            }
        }
    }

    #[test]
    fn project_world_matches_snapshot_projection_and_clears_output() {
        let cfg = SimConfig {
            l0_quota: 0,
            l1_quota: 0,
            separation_strength: 0.0,
            ..SimConfig::default()
        };
        let mut w = SimWorld::new(flat_grid(), cfg);
        for i in 0..4 {
            let sq = w.spawn_squad(
                UnitKind::Swordsman,
                TeamId(0),
                Vec2::new(10.0 + i as f32 * 3.0, 10.0),
                1,
                Formation::Line,
            );
            w.issue_squad_order(
                sq,
                Order::Move {
                    target: Vec2::new(10.0 + i as f32 * 3.0, 58.0),
                },
            );
        }
        let archer = w.spawn_unit(UnitKind::Archer, TeamId(1), Vec2::new(32.0, 40.0));
        let target = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(32.0, 48.0));
        w.issue_order(&[archer], Order::Hold);
        w.issue_order(&[target], Order::Hold);
        w.assign_simulation_lod();

        let terrain = FlatTerrain;
        let mut p_snap = SnapshotProjector::new();
        let mut p_world = SnapshotProjector::new();
        let mut sim = Vec::new();
        let mut proj = Vec::new();
        let mut events = Vec::new();
        let mut out_snap = Vec::new();
        // 预先塞入旧条目，验证流式入口同样先清空复用输出缓冲。
        let mut out_world = vec![UnitSnapshot {
            id: UnitId(999),
            team: TeamId(9),
            kind: UnitKind::Swordsman,
            pos: Vec3::new(1.0, 2.0, 3.0),
            yaw: 0.0,
            hp_ratio: 1.0,
            morale: 1.0,
            state: UnitState::Idle,
            attack_elapsed: f32::INFINITY,
            charge: 0.0,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: craft_sim::WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        }];

        for tick in 0..=16u64 {
            if tick > 0 {
                w.tick(&terrain);
                w.drain_events(&mut events);
            }
            w.units_snapshot(&mut sim);
            w.projectiles_snapshot(&mut proj);
            p_snap.project(tick, &sim, &proj, &events, &mut out_snap);
            p_world.project_world(tick, &w, &proj, &events, &mut out_world);
            assert_eq!(
                out_snap, out_world,
                "流式投影输出必须逐字段等于快照投影 (tick {tick})"
            );
        }
        assert!(out_world.iter().all(|u| u.id != UnitId(999)));
    }

}
