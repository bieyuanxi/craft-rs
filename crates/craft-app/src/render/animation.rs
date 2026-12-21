//! 单位姿态与动作计算：GPU 实例化与 CPU 回退路径共用同一套公式。

use bevy::prelude::*;
use craft_sim::{AttackEnvelope, UnitActionDef, UnitArchetype, UnitKind, UnitState, WeaponMode};

use crate::presentation::UnitSnapshot;

use super::models::{
    SPEAR_CHARGE_TILT, SPEAR_GRIP_FRONT_Y, SPEAR_GRIP_REAR_Y, SPEAR_REST_PIVOT,
    SPEAR_SHOULDER_LEFT, SPEAR_SHOULDER_RIGHT, SPEAR_THRUST_TILT, unit_visual_def,
};
use crate::game::{DEATH_FX_LIFE, DeathFx};
/// 最短路径角度插值（处理 -π/π 跨界）。
pub(crate) fn lerp_yaw(a: f32, b: f32, t: f32) -> f32 {
    let mut delta = b - a;
    while delta > std::f32::consts::PI {
        delta -= std::f32::consts::TAU;
    }
    while delta < -std::f32::consts::PI {
        delta += std::f32::consts::TAU;
    }
    a + delta * t
}

/// 一次攻击动作的进度与包络（弓手按完整攻击间隔播放“拉弓→放箭”循环）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct AttackAnim {
    /// 0..=1 的动作进度。
    pub(crate) progress: f32,
    /// 0..=1 的躯干动作强度。
    pub(crate) envelope: f32,
}

/// 当前武器动作参数（双武器单位按 weapon_mode 选择短剑动作）。
fn active_action(kind: UnitKind, weapon_mode: WeaponMode) -> UnitActionDef {
    kind.active_weapon(weapon_mode).action
}

/// 各兵种攻击动作周期（秒）：弓手与真实攻击间隔对齐，放箭时刻正好在周期回绕处。
fn attack_duration(kind: UnitKind, weapon_mode: WeaponMode) -> f32 {
    let action = active_action(kind, weapon_mode);
    if let Some(duration) = action.fixed_attack_duration {
        return duration;
    }
    let interval = kind.active_weapon(weapon_mode).interval;
    if interval.is_finite() && interval > 0.0 {
        interval
    } else {
        2.2
    }
}

/// 攻击动作：不在攻击动作时间内返回 None。
pub(crate) fn attack_anim(
    kind: UnitKind,
    weapon_mode: WeaponMode,
    attack_elapsed: f32,
) -> Option<AttackAnim> {
    let duration = attack_duration(kind, weapon_mode);
    if !attack_elapsed.is_finite() || attack_elapsed < 0.0 || attack_elapsed >= duration {
        return None;
    }
    let progress = (attack_elapsed / duration).clamp(0.0, 1.0);
    let envelope = if active_action(kind, weapon_mode).envelope == AttackEnvelope::Decay {
        (1.0 - progress).powi(2)
    } else {
        (std::f32::consts::PI * progress).sin()
    };
    Some(AttackAnim {
        progress,
        envelope,
    })
}

fn smooth01(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 弓手一次射击循环：`aim` 抬弓瞄准、`draw` 拉弦程度、`recoil` 放箭瞬间回弹。
/// 周期回绕（p≈0）对应放箭时刻，随后收弓；中段重新抬弓并逐渐拉满弦。
fn archer_pose(p: f32) -> (f32, f32, f32) {
    let aim = if p < 0.12 {
        1.0
    } else if p < 0.38 {
        1.0 - smooth01((p - 0.12) / 0.26)
    } else if p < 0.45 {
        0.0
    } else {
        smooth01((p - 0.45) / 0.35)
    };
    let draw = if p < 0.45 {
        0.0
    } else {
        smooth01((p - 0.45) / 0.45)
    };
    let recoil = if p < 0.10 {
        1.0 - p / 0.10
    } else {
        0.0
    };
    (aim, draw, recoil)
}

/// 由已求得的攻击动作包络计算躯干前冲/前倾，避免同一单位重复求值。
pub(crate) fn attack_body_pose_from_anim(
    kind: UnitKind,
    weapon_mode: WeaponMode,
    anim: Option<AttackAnim>,
) -> (f32, f32) {
    let Some(anim) = anim else {
        return (0.0, 0.0);
    };
    let env = anim.envelope;
    let action = active_action(kind, weapon_mode);
    (action.body_lunge * env, action.body_lean * env)
}

/// 绕枢轴旋转部件：同时更新局部偏移与朝向。
fn rotate_part_about(offset: &mut Vec3, rot: &mut Quat, pivot: Vec3, delta: Quat) {
    *offset = pivot + delta * (*offset - pivot);
    *rot = delta * *rot;
}

/// 长矛兵竖持时沿矛轴（+Y）的握点位置（x/z 取枢轴平面）。
fn spear_grip_point(y: f32) -> Vec3 {
    Vec3::new(SPEAR_REST_PIVOT.x, y, SPEAR_REST_PIVOT.z)
}

/// 弓手肩部俯仰枢轴（局部空间）：弓与持弓/拉弦手臂绕此点随实际发射俯仰角转动。
const ARCHER_AIM_PIVOT: Vec3 = Vec3::new(0.0, 0.93, 0.0);
/// 弓手表现层仰俯角下限/上限（弧度）：高抛弓手实际弹道可接近垂直，
/// 表现层限制在 60° 内，避免弓与手臂绕肩翻转过度导致穿模/姿势失真。
const AIM_PITCH_MIN: f32 = -0.6;
const AIM_PITCH_MAX: f32 = 1.05;

/// 玫瑰骑士（双手大剑）模型部件索引与握持枢轴，需与 `models.rs` 中部件布局保持一致。
const GREATSWORD_SWORD_START: usize = 13;
const GREATSWORD_SWORD_END: usize = 19;
const GREATSWORD_LEFT_ARM: usize = 10;
const GREATSWORD_RIGHT_ARM: usize = 11;
const GREATSWORD_LEFT_LEG: usize = 0;
const GREATSWORD_RIGHT_LEG: usize = 12;
const GREATSWORD_REST_PIVOT: Vec3 = Vec3::new(0.46, 1.06, 0.16);
const GREATSWORD_GRIP_HAND_L: Vec3 = Vec3::new(0.42, 0.90, 0.20);
const GREATSWORD_GRIP_HAND_R: Vec3 = Vec3::new(0.46, 1.06, 0.20);
const GREATSWORD_SHOULDER_L: Vec3 = Vec3::new(-0.30, 1.24, 0.0);
const GREATSWORD_SHOULDER_R: Vec3 = Vec3::new(0.30, 1.24, 0.0);
/// 旋转大剑时双手握点：大剑已转为水平外展（剑柄朝身体内侧，剑身向 +X 伸出）。
const GREATSWORD_SPIN_HAND_L: Vec3 = Vec3::new(0.24, 1.06, 0.22);
const GREATSWORD_SPIN_HAND_R: Vec3 = Vec3::new(0.40, 1.06, 0.22);

/// 玫瑰骑士普通攻击：双手大剑绕右肩前挥下劈，双臂随握点前送。
fn apply_greatsword_slash(
    index: usize,
    offset: &mut Vec3,
    rot: &mut Quat,
    size: &mut Vec3,
    anim: AttackAnim,
) {
    let env = anim.envelope;
    if env <= 0.0 {
        return;
    }
    let delta = Quat::from_rotation_x(env * 1.55) * Quat::from_rotation_z(env * -0.28);
    let pivot = Vec3::new(0.36, 1.20, 0.02);
    let shift = Vec3::new(0.0, 0.0, 0.16 * env);
    let point = |pt: Vec3| pivot + shift + delta * (pt - pivot);
    match index {
        GREATSWORD_SWORD_START..=GREATSWORD_SWORD_END => {
            *offset = point(*offset);
            *rot = delta * *rot;
        }
        GREATSWORD_LEFT_ARM => place_segment_between(
            offset,
            rot,
            size,
            GREATSWORD_SHOULDER_L,
            point(GREATSWORD_GRIP_HAND_L),
        ),
        GREATSWORD_RIGHT_ARM => place_segment_between(
            offset,
            rot,
            size,
            GREATSWORD_SHOULDER_R,
            point(GREATSWORD_GRIP_HAND_R),
        ),
        _ => {}
    }
}

/// 玫瑰骑士「旋转大剑」：大剑由竖持转为水平外展并双手握持；
/// 旋转由 `compute_unit_pose` 把整周角度叠加到角色 yaw 上实现，使角色整体绕竖轴旋转两周（0.65s）。
fn apply_greatsword_spin(index: usize, offset: &mut Vec3, rot: &mut Quat, size: &mut Vec3) {
    // 绕护手局部 Z 轴 -90°：剑身从 +Y 转为径向 +X 外展，剑柄朝向身体内侧。
    let tilt = Quat::from_rotation_z(-std::f32::consts::FRAC_PI_2);
    match index {
        GREATSWORD_SWORD_START..=GREATSWORD_SWORD_END => {
            *offset = GREATSWORD_REST_PIVOT + tilt * (*offset - GREATSWORD_REST_PIVOT);
            *rot = tilt * *rot;
        }
        GREATSWORD_LEFT_ARM => place_segment_between(
            offset,
            rot,
            size,
            GREATSWORD_SHOULDER_L,
            GREATSWORD_SPIN_HAND_L,
        ),
        GREATSWORD_RIGHT_ARM => place_segment_between(
            offset,
            rot,
            size,
            GREATSWORD_SHOULDER_R,
            GREATSWORD_SPIN_HAND_R,
        ),
        _ => {}
    }
}

/// 把长条盒体摆放到 from ↔ to 之间（长度随两点距离伸缩），用于弓弦与手臂。
fn place_segment_between(
    offset: &mut Vec3,
    rot: &mut Quat,
    size: &mut Vec3,
    from: Vec3,
    to: Vec3,
) {
    let diff = to - from;
    let len = diff.length().max(0.001);
    *offset = (from + to) * 0.5;
    *rot = Quat::from_rotation_arc(Vec3::Y, diff / len);
    size.y = len;
}

/// 部件攻击/技能表现参数：普通攻击包络、弓手俯仰角与玫瑰骑士旋转进度。
#[derive(Clone, Copy, Debug)]
pub(crate) struct AttackMotion {
    pub(crate) anim: Option<AttackAnim>,
    pub(crate) aim_pitch: f32,
    pub(crate) spin_progress: f32,
    pub(crate) weapon_mode: WeaponMode,
    pub(crate) weapon_swap_progress: f32,
}

/// 按兵种对武器/弓弦/炮管等部件叠加攻击动作（弓手为拉弓放箭，骑兵为平端骑枪突刺，
/// 玫瑰骑士为双手大剑下劈或旋转大剑技能）。
pub(crate) fn apply_part_attack(
    kind: UnitKind,
    index: usize,
    offset: &mut Vec3,
    rot: &mut Quat,
    size: &mut Vec3,
    motion: AttackMotion,
) {
    let aim_pitch = motion.aim_pitch;
    let spin_progress = motion.spin_progress;
    if kind.def().archetype == UnitArchetype::InfantryGreatsword && spin_progress > 0.0 {
        apply_greatsword_spin(index, offset, rot, size);
        return;
    }
    let Some(anim) = motion.anim else {
        return;
    };
    let env = anim.envelope;
    let p = anim.progress;
    let pitch = if aim_pitch.is_finite() {
        aim_pitch.clamp(AIM_PITCH_MIN, AIM_PITCH_MAX)
    } else {
        0.0
    };
    match kind.def().archetype {
        UnitArchetype::InfantrySword => {
            // 仅剑刃（6）与剑柄（7）绕右肩前挥下劈；腿/臂由步态逻辑控制，
            // 不能随剑一起旋转，否则会出现腿向后甩、双臂乱摆。
            if (index == 6 || index == 7) && env > 0.0 {
                let delta = Quat::from_rotation_x(env * 1.35);
                rotate_part_about(offset, rot, Vec3::new(0.30, 0.72, 0.05), delta);
            }
        }
        UnitArchetype::InfantrySpear => {
            // 竖持长矛（4/5）快速前倒至接近水平并向前戳刺，末段收回竖持；
            // 双臂（7/8）以肩为支点随握点前伸，保持双手贴矛且不穿入躯干。
            let level = {
                let lower = smooth01((p / 0.22).min(1.0));
                let recover = if p > 0.72 {
                    1.0 - smooth01((p - 0.72) / 0.28)
                } else {
                    1.0
                };
                lower * recover
            };
            let rot_delta = Quat::from_rotation_x(SPEAR_THRUST_TILT * level);
            let thrust = Vec3::new(0.0, 0.02, 0.52) * env;
            let point = |pt: Vec3| SPEAR_REST_PIVOT + thrust + rot_delta * (pt - SPEAR_REST_PIVOT);
            match index {
                4 | 5 => {
                    *offset = point(*offset);
                    *rot = rot_delta * *rot;
                }
                7 => place_segment_between(
                    offset,
                    rot,
                    size,
                    SPEAR_SHOULDER_LEFT,
                    point(spear_grip_point(SPEAR_GRIP_FRONT_Y)),
                ),
                8 => place_segment_between(
                    offset,
                    rot,
                    size,
                    SPEAR_SHOULDER_RIGHT,
                    point(spear_grip_point(SPEAR_GRIP_REAR_Y)),
                ),
                _ => {}
            }
        }
        UnitArchetype::RangedBow => {
            // 握把 4、上/下弓弦 5/6、弓臂 7..=10、搭箭 11/12；手臂 16/17。
            let (aim, draw, recoil) = archer_pose(p);
            if (4..=12).contains(&index) {
                let nock = Vec3::new(0.30, 0.84, 0.12 - 0.15 * draw);
                match index {
                    5 => place_segment_between(
                        offset,
                        rot,
                        size,
                        Vec3::new(0.30, 1.33, 0.12),
                        nock,
                    ),
                    6 => place_segment_between(
                        offset,
                        rot,
                        size,
                        Vec3::new(0.30, 0.35, 0.12),
                        nock,
                    ),
                    11 | 12 => {
                        if p < 0.10 {
                            // 放箭瞬间搭箭已离弦（实际飞行由弹丸渲染表现）。
                            *size = Vec3::splat(0.001);
                        } else {
                            offset.z -= 0.15 * draw;
                        }
                    }
                    _ => {}
                }
                // 弓移到身前略偏右（左手持弓），并前伸瞄准 + 放箭后坐回弹。
                offset.x -= 0.16 * aim;
                offset.y += 0.09 * aim;
                offset.z += 0.20 * aim - 0.035 * recoil;
            }
            // 按实际发射俯仰角（高抛大仰角 / 低伸小仰角/俯射）旋转弓与搭箭。
            let bow_offset = Vec3::new(-0.16 * aim, 0.09 * aim, 0.20 * aim - 0.035 * recoil);
            let pitch_delta = Quat::from_rotation_x(-pitch * aim);
            let bow_point = |point: Vec3| {
                ARCHER_AIM_PIVOT + pitch_delta * (point + bow_offset - ARCHER_AIM_PIVOT)
            };
            if (4..=12).contains(&index) {
                rotate_part_about(offset, rot, ARCHER_AIM_PIVOT, pitch_delta);
            }
            // 左臂（16）持弓：左肩向前略偏右连到握把；右臂（17）拉弦：右肩连到搭箭点（随 draw 后拉）。
            match index {
                16 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(-0.25, 0.93, 0.0),
                    bow_point(Vec3::new(0.30, 0.84, 0.26)),
                ),
                17 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(0.24, 0.93, -0.10),
                    bow_point(Vec3::new(0.30, 0.84, 0.12 - 0.15 * draw)),
                ),
                _ => {}
            }
        }
        UnitArchetype::RangedHighArc => {
            // 握把 5、上/下弓弦 6/7、弓臂 8..=11、搭箭 12/13；手臂 17/18。
            let (aim, draw, recoil) = archer_pose(p);
            if (5..=13).contains(&index) {
                let nock = Vec3::new(0.30, 0.84, 0.10 - 0.14 * draw);
                match index {
                    6 => place_segment_between(
                        offset,
                        rot,
                        size,
                        Vec3::new(0.30, 1.48, 0.10),
                        nock,
                    ),
                    7 => place_segment_between(
                        offset,
                        rot,
                        size,
                        Vec3::new(0.30, 0.20, 0.10),
                        nock,
                    ),
                    12 | 13 => {
                        if p < 0.10 {
                            *size = Vec3::splat(0.001);
                        } else {
                            offset.z -= 0.14 * draw;
                        }
                    }
                    _ => {}
                }
                // 长弓同样移到身前略偏右（左手持弓），并前伸瞄准 + 放箭后坐回弹。
                offset.x -= 0.16 * aim;
                offset.y += 0.09 * aim;
                offset.z += 0.20 * aim - 0.035 * recoil;
            }
            // 高抛弓手按表现层仰角抬弓搭箭（角度已由 AIM_PITCH_MAX 限制）。
            let bow_offset = Vec3::new(-0.16 * aim, 0.09 * aim, 0.20 * aim - 0.035 * recoil);
            let pitch_delta = Quat::from_rotation_x(-pitch * aim);
            let bow_point = |point: Vec3| {
                ARCHER_AIM_PIVOT + pitch_delta * (point + bow_offset - ARCHER_AIM_PIVOT)
            };
            if (5..=13).contains(&index) {
                rotate_part_about(offset, rot, ARCHER_AIM_PIVOT, pitch_delta);
            }
            // 左臂（17）持长弓：左肩向前略偏右连到握把；右臂（18）拉弦：右肩连到搭箭点。
            match index {
                17 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(-0.25, 0.93, 0.0),
                    bow_point(Vec3::new(0.30, 0.84, 0.28)),
                ),
                18 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(0.24, 0.93, -0.10),
                    bow_point(Vec3::new(0.30, 0.84, 0.10 - 0.14 * draw)),
                ),
                _ => {}
            }
        }
        UnitArchetype::Cavalry => {
            // 骑枪与枪尖：先由竖直持枪转为接近水平前指，再向前突刺。
            if (index == 12 || index == 13) && env > 0.0 {
                let c0 = Vec3::new(0.30, 1.20, 0.06);
                let c1 = Vec3::new(0.30, 1.22, 0.26);
                let delta = Quat::from_rotation_x(1.15 * env);
                *offset = c0
                    + (c1 - c0) * env
                    + Vec3::new(0.0, -0.04 * env, 0.34 * env)
                    + delta * (*offset - c0);
                *rot = delta * *rot;
            }
        }
        UnitArchetype::Artillery => {
            // 炮管、炮口与炮尾整体后坐并轻微上抬。
            if (3..=5).contains(&index) && env > 0.0 {
                offset.z -= 0.24 * env;
                offset.y += 0.015 * env;
                *rot = Quat::from_rotation_x(-0.06 * env) * *rot;
            }
        }
        UnitArchetype::InfantryGreatsword => {
            apply_greatsword_slash(index, offset, rot, size, anim);
        }
        UnitArchetype::MountedArcher => {
            apply_mounted_archer_attack(
                index,
                offset,
                rot,
                size,
                motion,
                anim,
                pitch,
            );
        }
        UnitArchetype::FirePotThrower => {
            // 右臂 7 与手中火油罐 8 绕右肩先后拉蓄力再前抛，末段收回；释放后隐藏手中罐。
            let swing = if p < 0.30 {
                -smooth01(p / 0.30)
            } else if p < 0.55 {
                -1.0 + 2.0 * smooth01((p - 0.30) / 0.25)
            } else {
                1.0 - smooth01((p - 0.55) / 0.45)
            };
            let delta = Quat::from_rotation_x(swing * 1.15);
            let pivot = Vec3::new(0.25, 0.90, 0.0);
            match index {
                7 => rotate_part_about(offset, rot, pivot, delta),
                8 => {
                    rotate_part_about(offset, rot, pivot, delta);
                    if p >= 0.50 {
                        *size = Vec3::splat(0.001);
                    }
                }
                _ => {}
            }
        }
    }
}

/// 弓骑兵双武器动作：弓模式拉弓搭箭（含发射仰角与换弓过渡），短剑模式右臂挥砍。
#[allow(clippy::too_many_arguments)]
fn apply_mounted_archer_attack(
    index: usize,
    offset: &mut Vec3,
    rot: &mut Quat,
    size: &mut Vec3,
    motion: AttackMotion,
    anim: AttackAnim,
    pitch: f32,
) {
    let env = anim.envelope;
    let p = anim.progress;
    let swap = motion.weapon_swap_progress.clamp(0.0, 1.0);
    match motion.weapon_mode {
        WeaponMode::Sword => {
            // 短剑（18/19）：绕右肩前挥下劈，双臂随握点前送；弓收起不动。
            let pivot = Vec3::new(0.24, 1.42, 0.02);
            let delta = Quat::from_rotation_x(env * 1.45 + swap * 0.35);
            let shift = Vec3::new(0.0, 0.0, 0.18 * env);
            let point = |pt: Vec3| pivot + shift + delta * (pt - pivot);
            match index {
                18 | 19 => {
                    *offset = point(*offset);
                    *rot = delta * *rot;
                }
                14 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(-0.24, 1.46, 0.0),
                    point(Vec3::new(0.30, 1.30, 0.20)),
                ),
                15 => place_segment_between(
                    offset,
                    rot,
                    size,
                    Vec3::new(0.24, 1.46, 0.0),
                    point(Vec3::new(0.36, 1.36, 0.20)),
                ),
                _ => {}
            }
        }
        WeaponMode::Bow => {
            let (aim, draw, recoil) = archer_pose(p);
            // 换武器过渡使用半周正弦，起止均为 0，避免过渡结束瞬间跳变。
            let lift = (std::f32::consts::PI * swap).sin();
            let shoulder_l = Vec3::new(-0.24, 1.46, 0.0);
            let shoulder_r = Vec3::new(0.24, 1.46, 0.0);
            let grip = Vec3::new(0.28, 1.40 + 0.06 * lift, 0.30 + 0.08 * aim - 0.05 * lift);
            let nock = grip + Vec3::new(0.0, 0.0, -0.18 * draw);
            let pitch_delta = Quat::from_rotation_x(-pitch * aim);
            let pivot = Vec3::new(0.24, 1.42, 0.0);
            let point = |pt: Vec3| pivot + pitch_delta * (pt - pivot);
            match index {
                16 => {
                    // 弓始终抬在右手前方；放箭时后坐，换武器时轻微抬弓过渡。
                    *offset = point(grip) - Vec3::new(0.0, 0.0, 0.04 * recoil);
                    *rot = Quat::from_rotation_z(0.25 * lift)
                        * Quat::from_rotation_x(-pitch * aim)
                        * *rot;
                    *size = Vec3::new(0.06, 0.86 + 0.16 * aim, 0.06);
                }
                17 => {
                    // 搭箭：瞄准时放在弦上，放箭瞬间（p<0.10）隐藏离弦箭。
                    if p < 0.10 {
                        *size = Vec3::splat(0.001);
                    } else {
                        *offset = point(nock);
                        *size = Vec3::new(0.026, 0.52, 0.026);
                        *offset = Vec3::new(point(nock).x, point(nock).y, point(nock).z + 0.12);
                    }
                }
                14 => place_segment_between(offset, rot, size, shoulder_l, point(grip)),
                15 => place_segment_between(offset, rot, size, shoulder_r, point(nock)),
                _ => {}
            }
        }
    }
}

/// 冲锋姿态：随冲锋值增加，骑兵把骑枪/枪尖从竖直持握转到水平前指；
/// 长矛兵把前置长矛进一步压低至接近水平，双臂随握点前移，形成平端长矛冲锋姿态。
pub(crate) fn apply_charge_pose(
    kind: UnitKind,
    index: usize,
    offset: &mut Vec3,
    rot: &mut Quat,
    size: &mut Vec3,
    charge: f32,
) {
    if charge <= 0.0 {
        return;
    }
    let c = charge.clamp(0.0, 1.0);
    match kind.def().archetype {
        UnitArchetype::Cavalry => {
            if index == 12 || index == 13 {
                let c0 = Vec3::new(0.30, 1.20, 0.06);
                // 冲锋时压低并前移枪身，长枪几乎水平略向下压，形成平端冲锋姿态。
                let c1 = Vec3::new(0.30, 1.16, 0.34);
                let delta = Quat::from_rotation_x(1.30 * c);
                *offset = c0 + (c1 - c0) * c + delta * (*offset - c0);
                *rot = delta * *rot;
            }
        }
        UnitArchetype::InfantrySpear => {
            // 冲锋时把竖持长矛前倒至高于戳刺角度的前指姿态（叠加身体前倾后仍高于水平），
            // 同时略向前送矛；双臂随握点前伸贴矛。
            let delta = Quat::from_rotation_x(SPEAR_CHARGE_TILT * c);
            let shift = Vec3::new(0.0, 0.0, 0.15) * c;
            let point = |pt: Vec3| SPEAR_REST_PIVOT + shift + delta * (pt - SPEAR_REST_PIVOT);
            match index {
                4 | 5 => {
                    *offset = point(*offset);
                    *rot = delta * *rot;
                }
                7 => place_segment_between(
                    offset,
                    rot,
                    size,
                    SPEAR_SHOULDER_LEFT,
                    point(spear_grip_point(SPEAR_GRIP_FRONT_Y)),
                ),
                8 => place_segment_between(
                    offset,
                    rot,
                    size,
                    SPEAR_SHOULDER_RIGHT,
                    point(spear_grip_point(SPEAR_GRIP_REAR_Y)),
                ),
                _ => {}
            }
        }
        UnitArchetype::MountedArcher => {}
        _ => {}
    }
}

/// 移动时的四肢摆动：双腿交替迈步、双臂反向摆动；盾牌/武器随持握手臂联动，
/// 骑兵同时摆动马腿与骑手四肢（冲锋时马腿摆幅更大、骑手压稳双臂）。
pub(crate) fn apply_walk_limbs(
    kind: UnitKind,
    index: usize,
    offset: &mut Vec3,
    rot: &mut Quat,
    swing: f32,
    charge: f32,
    attacking: bool,
) {
    if swing.abs() < 1e-5 {
        return;
    }
    match kind.def().archetype {
        UnitArchetype::InfantrySword => match index {
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.09, 0.46, 0.0),
                Quat::from_rotation_x(swing * 0.55),
            ),
            8 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.09, 0.46, 0.0),
                Quat::from_rotation_x(-swing * 0.55),
            ),
            9 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.27, 0.94, 0.0),
                Quat::from_rotation_x(-swing * 0.42),
            ),
            10 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.27, 0.94, 0.0),
                Quat::from_rotation_x(swing * 0.42),
            ),
            4 | 5 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.27, 0.94, 0.0),
                Quat::from_rotation_x(-swing * 0.42),
            ),
            6 | 7 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.27, 0.94, 0.0),
                Quat::from_rotation_x(swing * 0.42),
            ),
            _ => {}
        },
        UnitArchetype::InfantrySpear => match index {
            // 仅双腿交替迈步；长矛与双臂保持前置持握，不随步态摆动。
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.09, 0.46, 0.0),
                Quat::from_rotation_x(swing * 0.52),
            ),
            6 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.09, 0.46, 0.0),
                Quat::from_rotation_x(-swing * 0.52),
            ),
            _ => {}
        },
        UnitArchetype::RangedBow => match index {
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.08, 0.44, 0.0),
                Quat::from_rotation_x(swing * 0.52),
            ),
            15 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.08, 0.44, 0.0),
                Quat::from_rotation_x(-swing * 0.52),
            ),
            16 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.25, 0.93, 0.0),
                Quat::from_rotation_x(-swing * 0.40),
            ),
            17 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.93, 0.0),
                Quat::from_rotation_x(swing * 0.40),
            ),
            4..=12 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.93, 0.0),
                Quat::from_rotation_x(swing * 0.32),
            ),
            _ => {}
        },
        UnitArchetype::RangedHighArc => match index {
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.08, 0.44, 0.0),
                Quat::from_rotation_x(swing * 0.52),
            ),
            16 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.08, 0.44, 0.0),
                Quat::from_rotation_x(-swing * 0.52),
            ),
            17 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.25, 0.93, 0.0),
                Quat::from_rotation_x(-swing * 0.40),
            ),
            18 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.93, 0.0),
                Quat::from_rotation_x(swing * 0.40),
            ),
            5..=13 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.93, 0.0),
                Quat::from_rotation_x(swing * 0.32),
            ),
            _ => {}
        },
        UnitArchetype::Cavalry => {
            let horse_amp = 0.72 * (1.0 + 0.35 * charge);
            let steady = (1.0 - 0.7 * charge).max(0.15);
            match index {
                // 马腿对角步态：左前+右后 与 右前+左后 反相摆动。
                4 | 7 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(offset.x, 0.60, offset.z),
                    Quat::from_rotation_x(swing * horse_amp),
                ),
                5 | 6 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(offset.x, 0.60, offset.z),
                    Quat::from_rotation_x(-swing * horse_amp),
                ),
                // 骑手双腿夹紧微动、双臂小幅摆动。
                14 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(-0.28, 1.25, 0.04),
                    Quat::from_rotation_x(swing * 0.10),
                ),
                15 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(0.28, 1.25, 0.04),
                    Quat::from_rotation_x(-swing * 0.10),
                ),
                16 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(-0.24, 1.46, 0.0),
                    Quat::from_rotation_x(-swing * 0.18 * steady),
                ),
                17 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(0.24, 1.46, 0.0),
                    Quat::from_rotation_x(swing * 0.18 * steady),
                ),
                _ => {}
            }
        }
        UnitArchetype::Artillery => {}
        UnitArchetype::FirePotThrower => match index {
            0 => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.09, 0.44, 0.0),
                Quat::from_rotation_x(swing * 0.50),
            ),
            5 => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.09, 0.44, 0.0),
                Quat::from_rotation_x(-swing * 0.50),
            ),
            6 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.25, 0.90, 0.0),
                Quat::from_rotation_x(-swing * 0.38),
            ),
            7 | 8 if !attacking => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.25, 0.90, 0.0),
                Quat::from_rotation_x(swing * 0.38),
            ),
            _ => {}
        },
        UnitArchetype::MountedArcher => {
            let horse_amp = 0.72;
            match index {
                4 | 7 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(offset.x, 0.60, offset.z),
                    Quat::from_rotation_x(swing * horse_amp),
                ),
                5 | 6 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(offset.x, 0.60, offset.z),
                    Quat::from_rotation_x(-swing * horse_amp),
                ),
                12 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(-0.28, 1.25, 0.04),
                    Quat::from_rotation_x(swing * 0.10),
                ),
                13 => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(0.28, 1.25, 0.04),
                    Quat::from_rotation_x(-swing * 0.10),
                ),
                14 if !attacking => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(-0.24, 1.46, 0.0),
                    Quat::from_rotation_x(-swing * 0.18),
                ),
                15 if !attacking => rotate_part_about(
                    offset,
                    rot,
                    Vec3::new(0.24, 1.46, 0.0),
                    Quat::from_rotation_x(swing * 0.18),
                ),
                _ => {}
            }
        }
        UnitArchetype::InfantryGreatsword => match index {
            // 仅双腿交替迈步；大剑与双臂保持双手持握姿态，不随步态摆动。
            GREATSWORD_LEFT_LEG => rotate_part_about(
                offset,
                rot,
                Vec3::new(-0.14, 0.62, 0.0),
                Quat::from_rotation_x(swing * 0.50),
            ),
            GREATSWORD_RIGHT_LEG => rotate_part_about(
                offset,
                rot,
                Vec3::new(0.14, 0.62, 0.0),
                Quat::from_rotation_x(-swing * 0.50),
            ),
            _ => {}
        },
    }
}
/// 单位本 tick 的共享姿态结果：GPU 实例化与 CPU 回退都由此读取，
/// 保证插值、步态起伏、攻击前冲/前倾与冲锋加成只有一份实现。
#[derive(Clone, Copy, Debug)]
pub(crate) struct UnitPose {
    pub pos: Vec3,
    pub yaw: f32,
    pub charge: f32,
    pub walk_swing: f32,
    pub bob: f32,
    pub lunge: f32,
    pub lean: f32,
    pub attack: Option<AttackAnim>,
    pub spin_progress: f32,
}

/// 根据当前快照与上一 tick 快照计算单位渲染姿态。
pub(crate) fn compute_unit_pose(
    s: &UnitSnapshot,
    prev: Option<&UnitSnapshot>,
    alpha: f32,
    elapsed: f32,
) -> UnitPose {
    let (pos, mut yaw) = match prev {
        Some(p) => (p.pos.lerp(s.pos, alpha), lerp_yaw(p.yaw, s.yaw, alpha)),
        None => (s.pos, s.yaw),
    };
    let spin_progress = if s.spin_progress.is_finite() {
        s.spin_progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // 旋转大剑：角色整体随技能进度绕竖轴旋转两周（首尾均回到原朝向，衔接无跳变）。
    if spin_progress > 0.0 {
        yaw += spin_progress * std::f32::consts::TAU * 2.0;
    }
    // 溃逃单位同样在持续移动，应继续播放行走/奔跑摆动动画；旋转大剑期间原地不动。
    let moving = spin_progress <= 0.0 && matches!(s.state, UnitState::Moving | UnitState::Routing);
    // 骑兵/长矛兵移动时按冲锋值额外前倾/前冲，形成“提速冲锋”的视觉姿态。
    let charge = if s.kind.def().can_charge && moving {
        s.charge.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // 冲锋时步频加快、起伏加大，表现战马加速奔跑；静止单位无需计算三角摆动。
    let (walk_sin, walk_swing, bob) = if moving {
        let phase = elapsed * (9.0 + 2.5 * charge) + s.id.0 as f32 * 0.37;
        let sin = phase.sin();
        (sin, sin, sin * (0.06 + 0.05 * charge))
    } else {
        (0.0, 0.0, 0.0)
    };
    // 旋转大剑期间由技能姿态接管武器与双臂，屏蔽普通攻击包络。
    let attack = if spin_progress > 0.0 {
        None
    } else {
        attack_anim(s.kind, s.weapon_mode, s.attack_elapsed)
    };
    let (mut lunge, mut lean) = attack_body_pose_from_anim(s.kind, s.weapon_mode, attack);
    if spin_progress > 0.0 {
        lean += 0.06 * (spin_progress * std::f32::consts::TAU * 2.0).sin().abs();
    }
    if charge > 0.0 {
        lunge += 0.14 * charge;
        lean += 0.18 * charge + walk_sin * 0.035 * charge;
    }
    UnitPose {
        pos,
        yaw,
        charge,
        walk_swing,
        bob,
        lunge,
        lean,
        attack,
        spin_progress,
    }
}

/// 死亡动画分段（秒）：
/// 受击后仰 `0..DEATH_HIT_TIME` → 失力倒地 `DEATH_FALL_START..0.60` →
/// 落地回弹 `0.60..0.82` → 沉入地面 `DEATH_SINK_START..life`。
const DEATH_HIT_TIME: f32 = 0.16;
const DEATH_FALL_START: f32 = 0.12;
const DEATH_FALL_TIME: f32 = 0.48;
const DEATH_SETTLE_TIME: f32 = 0.22;
const DEATH_SINK_START: f32 = 0.82;

/// 死亡动画的共享姿态：GPU 实例化与 CPU 回退都从同一结果计算根节点平移/旋转/缩放。
#[derive(Clone, Copy, Debug)]
pub(crate) struct DeathPose {
    /// 局部原点（脚底）的世界位置；已包含绕倒地枢轴的补偿、受击弹起与沉入位移。
    pub(crate) base: Vec3,
    /// 世界旋转：单位朝向 × 倒地旋转（含倒地时的轻微扭转）。
    pub(crate) rotation: Quat,
    /// 沉入阶段轻微收缩，配合下沉让尸体彻底没入地面。
    pub(crate) scale: f32,
}

fn death_hash01(x: u32, index: u32) -> f32 {
    let mut h = x ^ index.wrapping_mul(0x9E37_79B9);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7FEB_352D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846C_A68B);
    h ^= h >> 16;
    (h & 0x00FF_FFFF) as f32 / 16_777_215.0
}

/// 计算单个阵亡单位的尸体姿态（纯表现层）：
/// 1. 受击瞬间轻微向倒地反方向仰起并小跳；
/// 2. 随后失力向一侧/后方加速倒下，倒地时伴随轻微水平扭转；
/// 3. 触地后小幅回弹一次再稳定躺平；
/// 4. 最后阶段下沉并略收缩，彻底沉入地面后由调用方移除。
///
/// 倒地方向由确定性种子决定（多数向后倒，其余向侧方/前方），同一对局回放画面一致。
pub(crate) fn death_pose(fx: &DeathFx) -> DeathPose {
    let life = if fx.life.is_finite() && fx.life > 0.0 {
        fx.life
    } else {
        DEATH_FX_LIFE
    };
    let age = if fx.age.is_finite() {
        fx.age.clamp(0.0, life)
    } else {
        0.0
    };
    let yaw = if fx.yaw.is_finite() { fx.yaw } else { 0.0 };

    let hit_t = (age / DEATH_HIT_TIME).clamp(0.0, 1.0);
    let hit_lean = if age < DEATH_HIT_TIME {
        (std::f32::consts::PI * hit_t).sin() * -0.16
    } else {
        0.0
    };
    let hit_hop = if age < DEATH_HIT_TIME {
        (std::f32::consts::PI * hit_t).sin() * 0.06
    } else {
        0.0
    };

    // 多数单位被正面命中后向后倒（相对朝向 π），少数向侧/前方倒，增加混战层次。
    let fall_dir_local = match fx.seed % 10 {
        0..=5 => std::f32::consts::PI,
        6 | 7 => std::f32::consts::FRAC_PI_2,
        8 => -std::f32::consts::FRAC_PI_2,
        _ => 0.0,
    } + (death_hash01(fx.seed, 11) - 0.5) * 0.6;
    let target_angle = 1.40 + death_hash01(fx.seed, 37) * 0.14;
    let twist = (death_hash01(fx.seed, 23) - 0.5) * 0.35;

    let fall_t = ((age - DEATH_FALL_START) / DEATH_FALL_TIME).clamp(0.0, 1.0);
    // 加速下落（t^1.85）比匀速更接近失力倒地的重力感。
    let fall_curve = fall_t.powf(1.85);
    let settle_start = DEATH_FALL_START + DEATH_FALL_TIME;
    let settle_t = ((age - settle_start) / DEATH_SETTLE_TIME).clamp(0.0, 1.0);
    let bounce_wave = if settle_t > 0.0 && settle_t < 1.0 {
        (std::f32::consts::PI * settle_t).sin() * (1.0 - settle_t)
    } else {
        0.0
    };
    let angle = hit_lean + fall_curve * target_angle - bounce_wave * 0.13;
    let hop = hit_hop + bounce_wave * 0.035;

    let sink_span = (life - DEATH_SINK_START).max(0.05);
    let sink_t = ((age - DEATH_SINK_START) / sink_span).clamp(0.0, 1.0);
    let sink_ease = sink_t * sink_t * (3.0 - 2.0 * sink_t);
    let visual = unit_visual_def(fx.kind);
    let model_height = visual.lod2_size.y.max(1.0);
    let sink_depth = (0.45 + model_height * 0.35) * sink_ease;
    let scale = 1.0 - 0.08 * sink_ease;

    // 绕脚踝上方的枢轴倒地：枢轴高度按模型厚度估算，使躺平后身体贴近地面。
    let pivot = Vec3::new(
        0.0,
        (visual.lod2_size.z * 0.45).clamp(0.16, 0.42),
        0.0,
    );
    let dir_local = Vec3::new(fall_dir_local.sin(), 0.0, fall_dir_local.cos());
    let axis_local = Vec3::Y.cross(dir_local).normalize_or_zero();
    let fall_rot = Quat::from_rotation_y(twist * fall_curve)
        * Quat::from_axis_angle(axis_local, angle);
    let yaw_q = Quat::from_rotation_y(yaw);
    let rotation = yaw_q * fall_rot;
    let base = fx.pos
        + yaw_q * (pivot - fall_rot * pivot)
        + Vec3::new(0.0, hop - sink_depth, 0.0);
    DeathPose {
        base,
        rotation,
        scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::{TeamId, UnitId};

    fn snapshot(kind: UnitKind, x: f32, state: UnitState, charge: f32, attack_elapsed: f32) -> UnitSnapshot {
        UnitSnapshot {
            id: UnitId(1),
            team: TeamId(0),
            kind,
            pos: Vec3::new(x, 0.0, 0.0),
            yaw: 0.5,
            hp_ratio: 1.0,
            morale: 1.0,
            state,
            attack_elapsed,
            charge,
            aim_pitch: 0.0,
            spin_progress: 0.0,
            weapon_mode: WeaponMode::Bow,
            weapon_swap_progress: 0.0,
            burn_ratio: 0.0,
        }
    }

    #[test]
    fn shared_pose_interpolates_and_applies_charge() {
        let prev = snapshot(UnitKind::Cavalry, 0.0, UnitState::Moving, 0.5, f32::INFINITY);
        let cur = snapshot(UnitKind::Cavalry, 2.0, UnitState::Moving, 0.5, f32::INFINITY);
        let pose = compute_unit_pose(&cur, Some(&prev), 0.5, 1.0);
        assert!((pose.pos.x - 1.0).abs() < 1e-6, "位置应按 alpha 线性插值");
        assert!((pose.charge - 0.5).abs() < 1e-6);
        assert!(pose.walk_swing.abs() <= 1.0);
        assert!(
            (pose.lunge - 0.14 * 0.5).abs() < 1e-6,
            "冲锋应叠加前冲"
        );
        let expected_lean = 0.18 * 0.5 + pose.walk_swing * 0.035 * 0.5;
        assert!(
            (pose.lean - expected_lean).abs() < 1e-6,
            "冲锋应叠加前倾与步态摆动"
        );
        assert!(pose.attack.is_none());

        let idle = snapshot(UnitKind::Cavalry, 2.0, UnitState::Idle, 0.5, f32::INFINITY);
        let idle_pose = compute_unit_pose(&idle, None, 0.5, 1.0);
        assert_eq!(idle_pose.charge, 0.0, "静止单位不应应用冲锋姿态");
        assert_eq!(idle_pose.bob, 0.0);
    }

    #[test]
    fn pose_and_attack_cover_all_catalog_kinds() {
        for kind in UnitKind::ALL {
            let attacking = snapshot(kind, 0.0, UnitState::Attacking, 0.5, 0.05);
            let pose = compute_unit_pose(&attacking, None, 0.0, 0.0);
            assert!(
                pose.attack.is_some(),
                "{kind:?} 攻击计时应产生攻击动作包络"
            );
            let idle = snapshot(kind, 0.0, UnitState::Idle, 0.0, f32::INFINITY);
            let idle_pose = compute_unit_pose(&idle, None, 0.0, 0.0);
            assert!(
                idle_pose.attack.is_none(),
                "{kind:?} 未攻击时不应产生攻击动作包络"
            );
        }
    }

    #[test]
    fn shared_pose_exposes_attack_anim() {
        let s = snapshot(UnitKind::Swordsman, 0.0, UnitState::Attacking, 0.0, 0.08);
        let pose = compute_unit_pose(&s, None, 0.0, 0.0);
        assert!(pose.attack.is_some(), "攻击计时应产生攻击动作包络");
        let (lunge, lean) = attack_body_pose_from_anim(s.kind, s.weapon_mode, pose.attack);
        assert!((pose.lunge - lunge).abs() < 1e-6);
        assert!((pose.lean - lean).abs() < 1e-6);
    }

    #[test]
    fn rose_knight_spin_rotates_whole_body_with_sword_held_out() {
        use crate::render::models::{part_rotation, unit_visual_def};
        let def = unit_visual_def(UnitKind::RoseKnight);
        // 剑身（13）在技能姿态下转为水平外展（+X），双手重定位到剑柄/护手握点。
        let part = &def.parts[13];
        let mut sword_offset = part.offset;
        let mut sword_rot = part_rotation(part.rot);
        let mut sword_size = part.size;
        apply_part_attack(
            UnitKind::RoseKnight,
            13,
            &mut sword_offset,
            &mut sword_rot,
            &mut sword_size,
            AttackMotion {
                anim: None,
                aim_pitch: 0.0,
                spin_progress: 0.25,
                weapon_mode: WeaponMode::Bow,
                weapon_swap_progress: 0.0,
            },
        );
        assert!(
            (sword_offset.y - GREATSWORD_REST_PIVOT.y).abs() < 1e-4
                && sword_offset.x > GREATSWORD_REST_PIVOT.x + 0.5,
            "旋转大剑应水平外展到角色右侧: {sword_offset:?}"
        );
        let blade_dir = sword_rot * Vec3::Y;
        assert!(
            blade_dir.x > 0.95,
            "剑身朝向应从竖直转为指向 +X: {blade_dir:?}"
        );
        for index in [GREATSWORD_LEFT_ARM, GREATSWORD_RIGHT_ARM] {
            let arm = &def.parts[index];
            let mut o = arm.offset;
            let mut r = part_rotation(arm.rot);
            let mut s = arm.size;
            apply_part_attack(
                UnitKind::RoseKnight,
                index,
                &mut o,
                &mut r,
                &mut s,
                AttackMotion {
                    anim: None,
                    aim_pitch: 0.0,
                    spin_progress: 0.25,
                    weapon_mode: WeaponMode::Bow,
                    weapon_swap_progress: 0.0,
                },
            );
            assert!(
                (o - arm.offset).length() > 0.1,
                "旋转大剑时手臂 {index} 应随握点移动"
            );
        }
        // 姿态计算应把旋转角度叠加到角色 yaw 上，使整个角色一起旋转。
        let mut snap = snapshot(
            UnitKind::RoseKnight,
            0.0,
            UnitState::Attacking,
            0.0,
            f32::INFINITY,
        );
        snap.yaw = 0.5;
        snap.spin_progress = 0.25;
        let pose = compute_unit_pose(&snap, None, 0.0, 0.0);
        assert!((pose.spin_progress - 0.25).abs() < 1e-6);
        let expected_yaw = 0.5 + 0.25 * std::f32::consts::TAU * 2.0;
        assert!(
            (pose.yaw - expected_yaw).abs() < 1e-5,
            "旋转大剑应驱动整个角色旋转: yaw={} expected={expected_yaw}",
            pose.yaw
        );
        assert!(pose.attack.is_none(), "旋转大剑期间不应叠加普通攻击包络");
        assert_eq!(pose.walk_swing, 0.0, "旋转大剑期间应原地不动");
        // 进度从 0 到 1 恰好转两周，首尾朝向一致（循环无缝）。
        snap.spin_progress = 1.0;
        let end_pose = compute_unit_pose(&snap, None, 0.0, 0.0);
        let end_q = Quat::from_rotation_y(end_pose.yaw);
        let base_q = Quat::from_rotation_y(0.5);
        assert!(
            (end_q.dot(base_q).abs() - 1.0).abs() < 1e-4,
            "旋转结束应回到起始朝向"
        );
    }

    fn death_fx(kind: UnitKind, age: f32, seed: u32, yaw: f32) -> DeathFx {
        DeathFx {
            key: 1,
            team: TeamId(0),
            kind,
            pos: Vec3::new(2.0, 10.0, 3.0),
            yaw,
            age,
            life: DEATH_FX_LIFE,
            seed,
        }
    }

    #[test]
    fn death_pose_topples_settles_and_sinks_deterministically() {
        let start_fx = death_fx(UnitKind::Swordsman, 0.0, 42, 0.6);
        let start = death_pose(&start_fx);
        assert!((start.base - start_fx.pos).length() < 1e-6, "0 时刻应保持原位直立");
        assert!((start.scale - 1.0).abs() < 1e-6);
        let start_q = Quat::from_rotation_y(start_fx.yaw);
        assert!(
            (start.rotation.dot(start_q).abs() - 1.0).abs() < 1e-5,
            "起始旋转应只包含单位朝向"
        );

        let mid_fx = death_fx(UnitKind::Swordsman, 0.45, 42, 0.6);
        let mid = death_pose(&mid_fx);
        let mid_up = mid.rotation * Vec3::Y;
        assert!(mid_up.y < 0.9, "0.45s 时应明显向一侧倾倒: {mid_up:?}");

        let settle_fx = death_fx(UnitKind::Swordsman, 0.80, 42, 0.6);
        let settle = death_pose(&settle_fx);
        let settle_up = settle.rotation * Vec3::Y;
        assert!(settle_up.y < 0.2, "0.80s 时应基本躺平: {settle_up:?}");

        let sink_fx = death_fx(UnitKind::Swordsman, DEATH_FX_LIFE - 0.05, 42, 0.6);
        let sink = death_pose(&sink_fx);
        assert!(
            sink.base.y < settle.base.y - 0.2,
            "末段应明显沉入地面: settle={} sink={}",
            settle.base.y,
            sink.base.y
        );
        assert!(sink.scale < 1.0, "沉入阶段应轻微收缩");
        let sink_up = sink.rotation * Vec3::Y;
        assert!(sink_up.y < 0.3, "末段仍应保持躺平姿态");

        // 相同输入产生逐位一致的姿态，保证回放画面稳定。
        let repeat = death_pose(&mid_fx);
        assert_eq!(repeat.base.to_array(), mid.base.to_array());
        assert_eq!(repeat.rotation.to_array(), mid.rotation.to_array());
        assert_eq!(repeat.scale.to_bits(), mid.scale.to_bits());

        // 不同种子产生不同倒地方向，同时所有兵种姿态均为有限值。
        let mut distinct = Vec::new();
        for seed in 0..8u32 {
            let fx = death_fx(UnitKind::RoseKnight, 0.5, seed, -0.4);
            let pose = death_pose(&fx);
            assert!(pose.base.is_finite() && pose.scale.is_finite());
            let dir = (pose.rotation * Vec3::Y).to_array();
            if !distinct.iter().any(|d: &[f32; 3]| {
                d.iter().zip(dir).all(|(a, b)| (a - b).abs() < 1e-3)
            }) {
                distinct.push(dir);
            }
        }
        assert!(distinct.len() >= 2, "死亡种子应带来可见的倒地方向差异");
        for kind in UnitKind::ALL {
            let fx = death_fx(kind, 0.5, 7, 1.0);
            let pose = death_pose(&fx);
            assert!(pose.base.is_finite(), "{kind:?} 死亡姿态平移应为有限值");
            assert!(pose.rotation.is_finite(), "{kind:?} 死亡姿态旋转应为有限值");
            assert!(pose.scale > 0.0 && pose.scale <= 1.0);
        }
    }

    #[test]
    fn horse_archer_bow_and_sword_use_distinct_attack_actions_and_cycles() {
        let kind = UnitKind::HorseArcher;
        // 弓模式 1.5s 周期（拉弓循环），短剑 0.32s 固定动作（0.16s 前摇）。
        assert!(attack_anim(kind, WeaponMode::Bow, 0.5).is_some());
        assert!(attack_anim(kind, WeaponMode::Sword, 0.2).is_some());
        assert!(
            attack_anim(kind, WeaponMode::Sword, 0.5).is_none(),
            "短剑动作应在 0.32s 结束，不应沿用弓的 1.5s 周期"
        );
        let bow = attack_anim(kind, WeaponMode::Bow, 0.5).unwrap();
        let sword = attack_anim(kind, WeaponMode::Sword, 0.16).unwrap();
        let (bow_lunge, _) = attack_body_pose_from_anim(kind, WeaponMode::Bow, Some(bow));
        let (sword_lunge, _) = attack_body_pose_from_anim(kind, WeaponMode::Sword, Some(sword));
        assert!(
            sword.envelope > 0.95 && sword_lunge > bow_lunge,
            "短剑命中帧前冲应大于拉弓动作: sword={sword_lunge}, bow={bow_lunge}"
        );
        // 弓/短剑部件应分别被动画驱动。
        let mut bow_offset = Vec3::new(0.0, 1.18, -0.30);
        let mut rot = Quat::IDENTITY;
        let mut size = Vec3::new(0.06, 0.86, 0.06);
        apply_part_attack(
            kind,
            16,
            &mut bow_offset,
            &mut rot,
            &mut size,
            AttackMotion {
                anim: Some(bow),
                aim_pitch: 0.2,
                spin_progress: 0.0,
                weapon_mode: WeaponMode::Bow,
                weapon_swap_progress: 0.0,
            },
        );
        assert!(
            bow_offset.z > 0.0,
            "弓模式应把弓从背负抬到身前: offset={bow_offset:?}"
        );
        let mut sword_offset = Vec3::new(0.34, 0.96, -0.04);
        let mut rot = Quat::IDENTITY;
        let mut size = Vec3::new(0.055, 0.74, 0.085);
        apply_part_attack(
            kind,
            18,
            &mut sword_offset,
            &mut rot,
            &mut size,
            AttackMotion {
                anim: Some(sword),
                aim_pitch: 0.0,
                spin_progress: 0.0,
                weapon_mode: WeaponMode::Sword,
                weapon_swap_progress: 0.0,
            },
        );
        assert_ne!(
            sword_offset,
            Vec3::new(0.34, 0.96, -0.04),
            "短剑模式应驱动剑身挥砍"
        );
    }

    #[test]
    fn melee_attack_animation_peaks_at_windup_hit_frame() {
        for kind in [
            UnitKind::Swordsman,
            UnitKind::Cavalry,
            UnitKind::Spearman,
            UnitKind::RoseKnight,
        ] {
            let windup = kind.windup_time();
            let duration = kind
                .def()
                .action
                .fixed_attack_duration
                .expect("近战兵种应有固定攻击动作周期");
            assert!(windup > 0.0);
            let at_hit = attack_anim(kind, WeaponMode::Bow, windup).expect("命中帧应仍在动作周期内");
            assert!(
                (at_hit.envelope - 1.0).abs() < 1e-4,
                "{kind:?} 命中帧应对应挥砍包络峰值: envelope={}",
                at_hit.envelope
            );
            assert!(
                (at_hit.progress - 0.5).abs() < 1e-4,
                "{kind:?} 命中帧应位于动作中点: progress={}",
                at_hit.progress
            );
            // 前摇开始（elapsed=0）与动作收尾（elapsed=duration）包络应回到 0。
            assert!(attack_anim(kind, WeaponMode::Bow, 0.0).unwrap().envelope.abs() < 1e-4);
            assert!(attack_anim(kind, WeaponMode::Bow, duration).is_none());
        }
    }
}