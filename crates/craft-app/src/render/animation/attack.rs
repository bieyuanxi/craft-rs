//! 攻击、冲锋与步态部件动作。

use bevy::prelude::*;
use craft_sim::{UnitArchetype, UnitKind, WeaponMode};

use crate::render::models::{
    SPEAR_CHARGE_TILT, SPEAR_GRIP_FRONT_Y, SPEAR_GRIP_REAR_Y, SPEAR_REST_PIVOT,
    SPEAR_SHOULDER_LEFT, SPEAR_SHOULDER_RIGHT, SPEAR_THRUST_TILT,
};

use super::pose::AttackAnim;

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
pub(crate) const GREATSWORD_LEFT_ARM: usize = 10;
pub(crate) const GREATSWORD_RIGHT_ARM: usize = 11;
const GREATSWORD_LEFT_LEG: usize = 0;
const GREATSWORD_RIGHT_LEG: usize = 12;
pub(crate) const GREATSWORD_REST_PIVOT: Vec3 = Vec3::new(0.46, 1.06, 0.16);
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
