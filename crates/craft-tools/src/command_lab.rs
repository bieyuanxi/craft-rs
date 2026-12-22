//! 指令回归台：用确定性脚本场景验证单位指令的“服从性/隔离性/稳定性”。
//!
//! 与动作回归台（`--anim-lab`）不同，单位指令问题（不听指挥、误控整队、原地左右抽搐）
//! 往往体现在连续多 tick 的时间序列里，静态截图无法观察。本模块用内置微场景逐 tick
//! 采集单位位置/朝向，统计方向反转、朝向抖动、位移隔离等指标，输出 PASS/FAIL 报告，
//! 供 `craft-tools --command-lab` 与自动化测试共用。

use serde::Serialize;

use craft_core::{RayHit, TerrainQuery, Vec2, Vec3};
use craft_nav::NavGrid;

use craft_sim::{
    CampaignOrders, Formation, GroupRole, Order, SimConfig, SimSnapshot, SimWorld, Stance, TeamId,
    UnitId, UnitKind,
};

const LAB_MAP: usize = 64;
/// 位移/转向统计的最小有效步长，过滤静止噪声与击退小数抖动。
const MOTION_EPS: f32 = 0.02;
/// 朝向变化统计的最小有效转角（弧度）。
const YAW_EPS: f32 = 0.01;
/// 连续移动方向滑动窗口长度（显著位移步数），用于识别“原地高频左右摇摆”。
const FLIP_WINDOW: usize = 8;

/// 指令回归台使用的平坦地形。
struct FlatTerrain;

impl TerrainQuery for FlatTerrain {
    fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
        y < 0
    }

    fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
        Some(0.0)
    }

    fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<RayHit> {
        if dir.y >= -1e-6 {
            return None;
        }
        let t = -origin.y / dir.y;
        if !(0.0..=max_distance).contains(&t) {
            return None;
        }
        Some(RayHit {
            distance: t,
            point: origin + dir * t,
            normal: Vec3::Y,
            block: 1,
        })
    }
}

fn lab_world() -> SimWorld {
    let grid = NavGrid::from_surface_heights(
        LAB_MAP,
        LAB_MAP,
        1.0,
        Vec2::ZERO,
        1.0,
        vec![Some(0.0); LAB_MAP * LAB_MAP],
    );
    SimWorld::with_seed(grid, SimConfig::default(), 0xC0FF_EE12_3456_789A)
}

fn snap_of(snap: &[SimSnapshot], id: UnitId) -> Option<SimSnapshot> {
    snap.iter().find(|s| s.id == id).copied()
}

fn xz_dist(a: Vec3, b: Vec3) -> f32 {
    let dx = a.x - b.x;
    let dz = a.z - b.z;
    (dx * dx + dz * dz).sqrt()
}

fn wrap_angle(mut angle: f32) -> f32 {
    const PI: f32 = std::f32::consts::PI;
    const TAU: f32 = std::f32::consts::TAU;
    while angle > PI {
        angle -= TAU;
    }
    while angle < -PI {
        angle += TAU;
    }
    angle
}

/// 单位运动时序统计（方向反转/朝向抖动检测）。
#[derive(Clone, Debug, Default)]
pub struct MotionOscillationTracker {
    pub samples: u32,
    pub direction_flips: u32,
    pub yaw_flips: u32,
    /// 全局最大滑动窗口反转次数。
    pub max_window_flips: u32,
    /// 原地高频往复窗口数（窗口内 ≥5 次反转且净位移 ≤ 路径一半）。
    pub rapid_oscillation_windows: u32,
    pub max_step_m: f32,
    pub path_length_m: f32,
    last_pos: Option<Vec3>,
    first_pos: Option<Vec3>,
    last_dir: Option<Vec2>,
    last_yaw: Option<f32>,
    last_yaw_sign: i8,
    recent_steps: Vec<(Vec2, f32)>,
}

impl MotionOscillationTracker {
    /// 记录一个 tick 后的单位位置与朝向。
    pub fn observe(&mut self, pos: Vec3, yaw: f32) {
        self.samples += 1;
        if self.first_pos.is_none() {
            self.first_pos = Some(pos);
        }
        if let Some(prev) = self.last_pos {
            let delta = Vec2::new(pos.x - prev.x, pos.z - prev.z);
            let len = delta.length();
            if len.is_finite() {
                self.max_step_m = self.max_step_m.max(len);
                if len >= MOTION_EPS {
                    self.path_length_m += len;
                    let dir = delta / len;
                    if let Some(prev_dir) = self.last_dir
                        && prev_dir.dot(dir) < -0.2
                    {
                        self.direction_flips += 1;
                    }
                    self.last_dir = Some(dir);
                    self.push_window_step(dir, len);
                } else {
                    // 停顿会打断连续摆动节奏，避免把相隔较久的正常转向误判为高频抖动。
                    self.recent_steps.clear();
                }
            }
        }
        if let Some(prev_yaw) = self.last_yaw {
            let d = wrap_angle(yaw - prev_yaw);
            if d.abs() >= YAW_EPS {
                let sign = if d > 0.0 { 1 } else { -1 };
                if self.last_yaw_sign != 0 && sign != self.last_yaw_sign {
                    self.yaw_flips += 1;
                }
                self.last_yaw_sign = sign;
            }
        }
        self.last_pos = Some(pos);
        self.last_yaw = Some(yaw);
    }

    /// 首尾净位移（m）。
    pub fn net_displacement_m(&self) -> f32 {
        match (self.first_pos, self.last_pos) {
            (Some(a), Some(b)) => xz_dist(a, b),
            _ => 0.0,
        }
    }

    fn push_window_step(&mut self, dir: Vec2, len: f32) {
        self.recent_steps.push((dir, len));
        if self.recent_steps.len() > FLIP_WINDOW {
            self.recent_steps.remove(0);
        }
        if self.recent_steps.len() < FLIP_WINDOW {
            return;
        }
        let reversals = self
            .recent_steps
            .windows(2)
            .filter(|w| w[0].0.dot(w[1].0) < -0.2)
            .count() as u32;
        self.max_window_flips = self.max_window_flips.max(reversals);
        if reversals >= 5 {
            let total: f32 = self.recent_steps.iter().map(|(_, l)| *l).sum();
            let net = self
                .recent_steps
                .iter()
                .fold(Vec2::ZERO, |acc, (d, l)| acc + *d * *l)
                .length();
            if total > 1e-6 && net <= total * 0.5 {
                self.rapid_oscillation_windows += 1;
            }
        }
    }
}

/// 指令回归台单场景指标（同时写入 JSON 报告便于趋势对比）。
#[derive(Clone, Debug, Default, Serialize)]
pub struct CommandLabMetrics {
    pub ticks: u32,
    /// 被选中单位的位移（m）。
    pub selected_disp_m: f32,
    /// 未被选中同队成员的最大位移（m）。
    pub untouched_max_disp_m: f32,
    /// 选中单位距目标点距离（m）。
    pub selected_target_dist_m: f32,
    /// 方向反转次数（连续位移夹角 > 180° 且反向明显）。
    pub direction_flips: u32,
    /// 朝向抖动次数（转角符号反复切换）。
    pub yaw_flips: u32,
    /// 滑动窗口最大反转次数。
    pub max_window_flips: u32,
    /// 原地高频往复窗口数（核心抖动判定指标）。
    pub rapid_oscillation_windows: u32,
    /// 单 tick 最大位移（m）。
    pub max_step_m: f32,
    /// 累计路径长度（m）。
    pub path_length_m: f32,
    /// 尾迹观察到的目标剩余生命比例（0 表示已阵亡/无目标）。
    pub enemy_hp_ratio: f32,
}

/// 指令回归台单场景结果。
#[derive(Clone, Debug, Serialize)]
pub struct CommandLabResult {
    pub scenario: String,
    pub passed: bool,
    pub failures: Vec<String>,
    pub metrics: CommandLabMetrics,
}

impl CommandLabResult {
    fn new(
        scenario: &str,
        metrics: CommandLabMetrics,
        failures: Vec<String>,
    ) -> Self {
        Self {
            scenario: scenario.to_string(),
            passed: failures.is_empty(),
            failures,
            metrics,
        }
    }
}

/// 运行全部内置指令回归场景，返回逐场景结果。
pub fn run_command_lab() -> Vec<CommandLabResult> {
    vec![
        scenario_partial_selection_control(),
        scenario_individual_order_survives_ai(),
        scenario_cavalry_charge_single_no_oscillation(),
        scenario_cavalry_squad_charge_no_oscillation(),
    ]
}

/// 单兵/部分选中只控制被选中成员；全队选中时恢复整队指令。
fn scenario_partial_selection_control() -> CommandLabResult {
    let terrain = FlatTerrain;
    let mut world = lab_world();
    let squad = world.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        6,
        Formation::Line,
    );
    let members = world.squad_members(squad);
    let selected = members[0];
    let starts: Vec<Vec3> = members
        .iter()
        .filter_map(|&id| world.unit_position(id))
        .collect();
    let target = Vec2::new(20.0, 32.0);
    world.issue_order(&[selected], Order::Move { target });

    let mut tracker = MotionOscillationTracker::default();
    let mut failures = Vec::new();
    let mut snap = Vec::new();
    for _ in 0..140 {
        world.tick(&terrain);
        world.units_snapshot(&mut snap);
        if let Some(s) = snap_of(&snap, selected) {
            tracker.observe(s.pos, s.yaw);
        }
    }
    let selected_pos = world.unit_position(selected);
    let selected_disp = selected_pos.map_or(0.0, |p| xz_dist(p, starts[0]));
    let selected_target_dist = selected_pos.map_or(f32::INFINITY, |p| {
        xz_dist(p, Vec3::new(target.x, 0.0, target.y))
    });
    let untouched_max_disp = members
        .iter()
        .zip(starts.iter())
        .skip(1)
        .filter_map(|(&id, &s)| world.unit_position(id).map(|p| xz_dist(p, s)))
        .fold(0.0_f32, f32::max);

    if selected_target_dist > 0.8 {
        failures.push(format!(
            "仅选中 1 人下达 Move 后该单位未到达目标（距目标 {selected_target_dist:.2}m）"
        ));
    }
    if untouched_max_disp > 0.1 {
        failures.push(format!(
            "仅选中 1 人下令却带动了未选中队员（最大位移 {untouched_max_disp:.2}m）"
        ));
    }
    if world.unit_is_individually_controlled(selected) != Some(true) {
        failures.push("选中单位未进入单兵独立控制状态".to_string());
    }
    if members.iter().skip(1).any(|&id| {
        world.unit_is_individually_controlled(id) == Some(true)
    }) {
        failures.push("未选中队员被误标记为单兵独立控制".to_string());
    }
    if !matches!(world.unit_order(selected), Some(Order::Move { .. })) {
        failures.push("选中单位有效指令不是 Move".to_string());
    }
    if members.iter().skip(1).any(|&id| {
        matches!(world.unit_order(id), Some(Order::Move { .. }))
    }) {
        failures.push("未选中队员被误写入 Move 指令".to_string());
    }

    // 再选中整队存活成员：应恢复整队移动。
    let all = world.squad_members(squad);
    let before_full: Vec<Vec3> = all
        .iter()
        .filter_map(|&id| world.unit_position(id))
        .collect();
    let full_target = Vec2::new(20.0, 42.0);
    world.issue_order(&all, Order::Move { target: full_target });
    for _ in 0..220 {
        world.tick(&terrain);
    }
    let full_orders_ok = all
        .iter()
        .all(|&id| matches!(world.unit_order(id), Some(Order::Move { .. })));
    let full_moved_ok = all
        .iter()
        .zip(before_full.iter())
        .filter_map(|(&id, &before)| world.unit_position(id).map(|p| xz_dist(p, before)))
        .all(|d| d > 2.0);
    if !full_orders_ok {
        failures.push("全队选中下令后有效指令未统一为 Move".to_string());
    }
    if !full_moved_ok {
        failures.push("全队选中下令后仍有队员未随队移动".to_string());
    }

    let trace = tracker;
    CommandLabResult::new(
        "partial_selection_control",
        CommandLabMetrics {
            ticks: trace.samples,
            selected_disp_m: selected_disp,
            untouched_max_disp_m: untouched_max_disp,
            selected_target_dist_m: selected_target_dist,
            direction_flips: trace.direction_flips,
            yaw_flips: trace.yaw_flips,
            max_window_flips: trace.max_window_flips,
            rapid_oscillation_windows: trace.rapid_oscillation_windows,
            max_step_m: trace.max_step_m,
            path_length_m: trace.path_length_m,
            enemy_hp_ratio: 0.0,
        },
        failures,
    )
}

/// 单兵独立指令在分层 AI 持续决策下不被覆盖，同队其他成员仍受 AI 控制。
fn scenario_individual_order_survives_ai() -> CommandLabResult {
    let terrain = FlatTerrain;
    let mut world = lab_world();
    let squad = world.spawn_squad(
        UnitKind::Swordsman,
        TeamId(0),
        Vec2::new(20.0, 10.0),
        8,
        Formation::Line,
    );
    world.set_campaign_orders(TeamId(0), CampaignOrders::advance(Vec2::new(20.0, 44.0)));
    world.create_battle_group(TeamId(0), GroupRole::Assault, vec![squad]);
    for _ in 0..4 {
        world.tick(&terrain);
    }
    let members = world.squad_members(squad);
    let selected = members[0];
    let mut failures = Vec::new();
    if !matches!(world.unit_order(selected), Some(Order::AttackMove { .. })) {
        failures.push("AI 未在场景初始化阶段向战斗群下发 AttackMove".to_string());
    }
    let start_selected = world.unit_position(selected);
    let target = Vec2::new(6.0, 6.0);
    world.issue_order(&[selected], Order::Move { target });

    let mut tracker = MotionOscillationTracker::default();
    let mut snap = Vec::new();
    for _ in 0..180 {
        world.tick(&terrain);
        world.units_snapshot(&mut snap);
        if let Some(s) = snap_of(&snap, selected) {
            tracker.observe(s.pos, s.yaw);
        }
    }
    let target_dist = world.unit_position(selected).map_or(f32::INFINITY, |p| {
        xz_dist(p, Vec3::new(target.x, 0.0, target.y))
    });
    let selected_disp = match (start_selected, world.unit_position(selected)) {
        (Some(a), Some(b)) => xz_dist(a, b),
        _ => 0.0,
    };
    let ok_order = matches!(
        world.unit_order(selected),
        Some(Order::Move { target: t }) if (*t - target).length() < 0.1
    );
    if !ok_order {
        failures.push("单兵 Move 指令在 AI 后续决策周期中被覆盖".to_string());
    }
    if target_dist > 1.2 {
        failures.push(format!(
            "单兵未被 AI 覆盖但未执行到位（距目标 {target_dist:.2}m）"
        ));
    }
    if world.unit_is_individually_controlled(selected) != Some(true) {
        failures.push("单兵独立控制标记丢失".to_string());
    }
    if world.squad_is_ai_controlled(squad) != Some(true) {
        failures.push("单兵下令不应把整支小队从 AI 中摘除".to_string());
    }
    let other_ai_ok = members.iter().skip(1).all(|&id| {
        !matches!(world.unit_is_individually_controlled(id), Some(true))
            && matches!(world.unit_order(id), Some(Order::AttackMove { .. }))
    });
    if !other_ai_ok {
        failures.push("未选中队员的 AI AttackMove 控制被单兵指令破坏".to_string());
    }

    let trace = tracker;
    CommandLabResult::new(
        "individual_order_survives_ai",
        CommandLabMetrics {
            ticks: trace.samples,
            selected_disp_m: selected_disp,
            untouched_max_disp_m: 0.0,
            selected_target_dist_m: target_dist,
            direction_flips: trace.direction_flips,
            yaw_flips: trace.yaw_flips,
            max_window_flips: trace.max_window_flips,
            rapid_oscillation_windows: trace.rapid_oscillation_windows,
            max_step_m: trace.max_step_m,
            path_length_m: trace.path_length_m,
            enemy_hp_ratio: 0.0,
        },
        failures,
    )
}

/// 单骑兵在目标点附近存在敌人时，抵达后应持续追击/交战，不得在目标圈内外往返抽搐。
fn scenario_cavalry_charge_single_no_oscillation() -> CommandLabResult {
    let terrain = FlatTerrain;
    let mut world = lab_world();
    let cav_sq = world.spawn_squad(
        UnitKind::Cavalry,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        1,
        Formation::Line,
    );
    let enemy_sq = world.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(32.0, 20.0),
        1,
        Formation::Line,
    );
    let cav = world.squad_members(cav_sq)[0];
    let enemy = world.squad_members(enemy_sq)[0];
    world.issue_squad_order(enemy_sq, Order::SetStance(Stance::HoldFire));
    world.issue_squad_order(enemy_sq, Order::Hold);
    world.issue_squad_order(cav_sq, Order::Charge { target: Vec2::new(30.0, 20.0) });

    let mut tracker = MotionOscillationTracker::default();
    let mut snap = Vec::new();
    let mut enemy_hp = 1.0_f32;
    for _ in 0..160 {
        world.tick(&terrain);
        world.units_snapshot(&mut snap);
        if let Some(s) = snap_of(&snap, cav) {
            tracker.observe(s.pos, s.yaw);
        }
        enemy_hp = snap_of(&snap, enemy).map_or(0.0, |s| s.hp_ratio);
    }
    let trace = tracker;
    let mut failures = Vec::new();
    if trace.direction_flips > 4 {
        failures.push(format!(
            "骑兵抵达冲锋目标后出现高频往返抽搐（方向反转 {} 次）",
            trace.direction_flips
        ));
    }
    if trace.yaw_flips > 4 {
        failures.push(format!(
            "骑兵抵达冲锋目标后朝向反复摇摆（抖动 {} 次）",
            trace.yaw_flips
        ));
    }
    if trace.rapid_oscillation_windows > 0 {
        failures.push(format!(
            "骑兵抵达冲锋目标后出现原地高频往复（{} 个抖动窗口）",
            trace.rapid_oscillation_windows
        ));
    }
    if enemy_hp >= 0.999 {
        failures.push("骑兵抵达目标后未能攻击附近敌人".to_string());
    }
    CommandLabResult::new(
        "cavalry_charge_single_no_oscillation",
        CommandLabMetrics {
            ticks: trace.samples,
            selected_disp_m: trace.net_displacement_m(),
            untouched_max_disp_m: 0.0,
            selected_target_dist_m: 0.0,
            direction_flips: trace.direction_flips,
            yaw_flips: trace.yaw_flips,
            max_window_flips: trace.max_window_flips,
            rapid_oscillation_windows: trace.rapid_oscillation_windows,
            max_step_m: trace.max_step_m,
            path_length_m: trace.path_length_m,
            enemy_hp_ratio: enemy_hp.max(0.0),
        },
        failures,
    )
}

/// 骑兵小队冲锋：所有成员抵达后均不得出现高频左右摇摆。
fn scenario_cavalry_squad_charge_no_oscillation() -> CommandLabResult {
    let terrain = FlatTerrain;
    let mut world = lab_world();
    let cav_sq = world.spawn_squad(
        UnitKind::Cavalry,
        TeamId(0),
        Vec2::new(20.0, 20.0),
        4,
        Formation::Line,
    );
    let enemy_sq = world.spawn_squad(
        UnitKind::Swordsman,
        TeamId(1),
        Vec2::new(33.0, 20.0),
        4,
        Formation::Line,
    );
    let cavs = world.squad_members(cav_sq);
    world.issue_squad_order(enemy_sq, Order::SetStance(Stance::HoldFire));
    world.issue_squad_order(enemy_sq, Order::Hold);
    world.issue_squad_order(cav_sq, Order::Charge { target: Vec2::new(30.0, 20.0) });

    let mut trackers: Vec<MotionOscillationTracker> =
        (0..cavs.len()).map(|_| MotionOscillationTracker::default()).collect();
    let mut snap = Vec::new();
    let mut enemy_hp_sum = 0.0_f32;
    for _ in 0..200 {
        world.tick(&terrain);
        world.units_snapshot(&mut snap);
        for (i, &id) in cavs.iter().enumerate() {
            if let Some(s) = snap_of(&snap, id) {
                trackers[i].observe(s.pos, s.yaw);
            }
        }
        enemy_hp_sum = snap
            .iter()
            .filter(|s| s.team == TeamId(1))
            .map(|s| s.hp_ratio)
            .sum();
    }
    let max_direction = trackers.iter().map(|t| t.direction_flips).max().unwrap_or(0);
    let max_yaw = trackers.iter().map(|t| t.yaw_flips).max().unwrap_or(0);
    let max_window = trackers.iter().map(|t| t.max_window_flips).max().unwrap_or(0);
    let rapid_windows: u32 = trackers.iter().map(|t| t.rapid_oscillation_windows).sum();
    let max_step = trackers.iter().map(|t| t.max_step_m).fold(0.0_f32, f32::max);
    let path_sum: f32 = trackers.iter().map(|t| t.path_length_m).sum();
    let max_net_disp = trackers
        .iter()
        .map(|t| t.net_displacement_m())
        .fold(0.0_f32, f32::max);
    let ticks = trackers.iter().map(|t| t.samples).max().unwrap_or(0);
    let enemy_hp_ratio = (enemy_hp_sum / 4.0).clamp(0.0, 1.0).max(0.0);
    let mut failures = Vec::new();
    if rapid_windows > 0 {
        failures.push(format!(
            "骑兵小队冲锋后出现原地高频左右摇摆（累计 {rapid_windows} 个抖动窗口，窗口最多 {max_window} 次反转）"
        ));
    }
    if max_window > 5 {
        failures.push(format!(
            "骑兵小队冲锋后单兵窗口反转过多（{max_window}/{}）",
            FLIP_WINDOW
        ));
    }
    if max_yaw > 8 {
        failures.push(format!(
            "骑兵小队冲锋后出现高频左右摇摆（单兵最多朝向抖动 {max_yaw} 次）"
        ));
    }
    if enemy_hp_ratio >= 0.999 {
        failures.push("骑兵小队抵达目标后未能对附近敌人造成伤害".to_string());
    }
    CommandLabResult::new(
        "cavalry_squad_charge_no_oscillation",
        CommandLabMetrics {
            ticks,
            selected_disp_m: max_net_disp,
            untouched_max_disp_m: 0.0,
            selected_target_dist_m: 0.0,
            direction_flips: max_direction,
            yaw_flips: max_yaw,
            max_window_flips: max_window,
            rapid_oscillation_windows: rapid_windows,
            max_step_m: max_step,
            path_length_m: path_sum,
            enemy_hp_ratio,
        },
        failures,
    )
}
