//! 单位模型部件、LOD 简化模型与共享配色表。
//!
//! GPU 实例化与 CPU 回退路径都从这里读取模型部件与线性配色，避免两份数据漂移。

use std::sync::OnceLock;

use bevy::prelude::*;
use craft_sim::{ProjectileKind, UnitKind};

use crate::presentation::UnitSnapshot;

/// 兵种索引（CPU 回退网格与渲染统计共用）。
pub(crate) fn kind_index(kind: UnitKind) -> usize {
    kind.index()
}

/// 阵营 sRGB 基础配色（GPU 实例化与 CPU 顶点色网格共用，按线性空间参与光照）。
pub(crate) fn team_linear_color(team: usize) -> [f32; 3] {
    match team {
        0 => [0.20, 0.42, 0.92],
        _ => [0.90, 0.22, 0.18],
    }
}

/// 投射物类型索引（CPU 回退网格材质与 GPU 实例形状共用）。
pub(crate) fn projectile_index(kind: ProjectileKind) -> usize {
    match kind {
        ProjectileKind::Arrow => 0,
        ProjectileKind::Bullet => 1,
        ProjectileKind::Cannonball => 2,
        ProjectileKind::Shell => 3,
        ProjectileKind::LongArrow => 4,
        ProjectileKind::FirePot => 5,
    }
}

/// 投射物 sRGB 基色（CPU 回退材质与 GPU 实例化配色唯一来源）。
pub(crate) fn projectile_srgb(kind: ProjectileKind) -> [f32; 3] {
    match kind {
        ProjectileKind::Arrow => [0.98, 0.82, 0.32],
        ProjectileKind::Bullet => [1.0, 0.95, 0.7],
        ProjectileKind::Cannonball => [0.12, 0.12, 0.14],
        ProjectileKind::Shell => [1.0, 0.42, 0.1],
        ProjectileKind::LongArrow => [0.72, 0.95, 0.42],
        ProjectileKind::FirePot => [0.95, 0.46, 0.14],
    }
}

/// 投射物线性空间 RGBA（自发光实例颜色）。
pub(crate) fn projectile_color_linear(kind: ProjectileKind) -> [f32; 4] {
    let c = linear_rgb(projectile_srgb(kind));
    [c[0], c[1], c[2], 1.0]
}
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_rgb(rgb: [f32; 3]) -> [f32; 3] {
    [
        srgb_to_linear(rgb[0]),
        srgb_to_linear(rgb[1]),
        srgb_to_linear(rgb[2]),
    ]
}

/// 模型部件配色类别（按阵营套用调色板，保证敌我识别与兵种细节区分）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PartColor {
    Team,
    TeamDark,
    TeamLight,
    Skin,
    Metal,
    MetalDark,
    Wood,
    Leather,
    Horse,
    Gold,
    /// 玫瑰红（玫瑰骑士的玫瑰饰物、胸前缎带）。
    Rose,
    /// 银蓝发色（玫瑰骑士长发与银色饰边）。
    Hair,
}

/// 单位模型部件：偏移/尺寸均为局部空间（原点在脚底、+Z 朝向正面），
/// `rot` 为 XYZ 欧拉角（弧度），可组合出倾斜武器、炮管等细节。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ModelPart {
    pub offset: Vec3,
    pub size: Vec3,
    pub rot: Vec3,
    pub color: PartColor,
}

const ZERO_ROT: Vec3 = Vec3::ZERO;

const SWORDSMAN_PARTS: [ModelPart; 11] = [
    // 左腿（右腿/双臂追加在末尾，避免影响既有武器部件索引）。
    ModelPart {
        offset: Vec3::new(-0.09, 0.23, 0.0),
        size: Vec3::new(0.15, 0.46, 0.22),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.72, 0.0),
        size: Vec3::new(0.52, 0.50, 0.36),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.08, 0.01),
        size: Vec3::new(0.26, 0.26, 0.26),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.21, 0.0),
        size: Vec3::new(0.32, 0.14, 0.32),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(-0.34, 0.76, 0.08),
        size: Vec3::new(0.10, 0.52, 0.42),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    ModelPart {
        offset: Vec3::new(-0.40, 0.76, 0.08),
        size: Vec3::new(0.06, 0.18, 0.18),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.34, 0.88, 0.20),
        size: Vec3::new(0.06, 0.66, 0.09),
        rot: Vec3::new(0.35, 0.0, 0.10),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.34, 0.57, 0.09),
        size: Vec3::new(0.07, 0.12, 0.16),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 右腿、左臂、右臂（行走摆动）。
    ModelPart {
        offset: Vec3::new(0.09, 0.23, 0.0),
        size: Vec3::new(0.15, 0.46, 0.22),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.27, 0.78, 0.0),
        size: Vec3::new(0.12, 0.38, 0.15),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.27, 0.78, 0.0),
        size: Vec3::new(0.12, 0.38, 0.15),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
];

/// 长矛兵待机/移动竖持长矛基准：矛身中心、旋转枢轴（双手握持高度）与前后握点高度。
const SPEAR_REST_CENTER: Vec3 = Vec3::new(0.0, 1.30, 0.50);
pub(crate) const SPEAR_REST_PIVOT: Vec3 = Vec3::new(0.0, 0.98, 0.50);
pub(crate) const SPEAR_GRIP_FRONT_Y: f32 = 1.12;
pub(crate) const SPEAR_GRIP_REAR_Y: f32 = 0.82;
/// 双臂前伸握矛时的肩部锚点（位于躯干前表面之外，避免手臂穿入躯干）。
pub(crate) const SPEAR_SHOULDER_LEFT: Vec3 = Vec3::new(-0.24, 0.94, 0.22);
pub(crate) const SPEAR_SHOULDER_RIGHT: Vec3 = Vec3::new(0.24, 0.94, 0.22);
/// 戳刺倾角（距竖直方向，接近水平略向上）与冲锋倾角（高于戳刺角度）。
pub(crate) const SPEAR_THRUST_TILT: f32 = 1.45;
pub(crate) const SPEAR_CHARGE_TILT: f32 = 1.12;

/// 长矛兵（“叉”）：待机/移动竖持长矛，双手在身前握持（左臂前伸避免穿入躯干），无盾牌。
/// 部件索引：0 左腿、1 躯干、2 头、3 头盔、4 矛杆、5 矛尖、6 右腿、7 左臂、8 右臂、9 羽饰。
const SPEARMAN_PARTS: [ModelPart; 10] = [
    ModelPart {
        offset: Vec3::new(-0.09, 0.23, 0.0),
        size: Vec3::new(0.15, 0.46, 0.22),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.72, 0.0),
        size: Vec3::new(0.46, 0.50, 0.32),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.08, 0.01),
        size: Vec3::new(0.25, 0.25, 0.25),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.21, 0.0),
        size: Vec3::new(0.30, 0.14, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    // 长矛竖直持握于身前（z=0.46，位于躯干前表面之外）；攻击时才前倒戳刺。
    ModelPart {
        offset: SPEAR_REST_CENTER,
        size: Vec3::new(0.055, 2.30, 0.055),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.0, 2.50, 0.50),
        size: Vec3::new(0.10, 0.28, 0.07),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    // 右腿。
    ModelPart {
        offset: Vec3::new(0.09, 0.23, 0.0),
        size: Vec3::new(0.15, 0.46, 0.22),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 左臂前伸握矛（左肩前侧 → 前握点，整条手臂位于躯干前方）。
    ModelPart {
        offset: Vec3::new(-0.12, 1.03, 0.36),
        size: Vec3::new(0.11, 0.4104, 0.11),
        rot: Vec3::new(0.7898, -0.2811, -0.6545),
        color: PartColor::TeamDark,
    },
    // 右臂前伸握矛（右肩前侧 → 后握点）。
    ModelPart {
        offset: Vec3::new(0.12, 0.88, 0.36),
        size: Vec3::new(0.11, 0.3878, 0.11),
        rot: Vec3::new(1.2435, 0.7037, 0.9469),
        color: PartColor::TeamDark,
    },
    // 头盔羽饰。
    ModelPart {
        offset: Vec3::new(0.0, 1.33, 0.0),
        size: Vec3::new(0.10, 0.12, 0.34),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
];

/// 玫瑰骑士（传说双手大剑）：参考银蓝长发、白/蓝灰兜帽与十字纹、两侧红玫瑰、
/// 重甲披风与超长深色大剑。模型整体比普通步兵高大，突出传说单位体量。
/// 部件索引：0 左腿、1 躯干、2 脸、3 长发、4 兜帽、5 兜帽十字竖条、6/7 两侧玫瑰、
/// 8 胸前玫瑰、9 披风、10 左臂、11 右臂、12 右腿、13 剑身、14 剑刃高光、15 护手、
/// 16 剑柄、17 剑首、18 剑身十字竖条、19 剑身十字横条、20 腰甲金边、21/22 肩甲、
/// 23 裙甲、24 兜帽十字横条、25 刘海、26/27 两侧鬓发。
const ROSE_KNIGHT_PARTS: [ModelPart; 28] = [
    // 0 左腿（深色钢甲长靴）。
    ModelPart {
        offset: Vec3::new(-0.15, 0.36, 0.0),
        size: Vec3::new(0.20, 0.68, 0.26),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
    // 1 躯干（阵营色战袍胸甲）。
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.0),
        size: Vec3::new(0.58, 0.66, 0.40),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    // 2 脸。
    ModelPart {
        offset: Vec3::new(0.0, 1.48, 0.06),
        size: Vec3::new(0.30, 0.30, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    // 3 银蓝长发（后发垂至肩背）。
    ModelPart {
        offset: Vec3::new(0.0, 1.46, -0.08),
        size: Vec3::new(0.42, 0.50, 0.32),
        rot: ZERO_ROT,
        color: PartColor::Hair,
    },
    // 4 兜帽/头盔（白蓝灰布面，包住头顶与后脑）。
    ModelPart {
        offset: Vec3::new(0.0, 1.68, -0.04),
        size: Vec3::new(0.48, 0.20, 0.42),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    // 5 兜帽十字纹竖条（金）。
    ModelPart {
        offset: Vec3::new(0.0, 1.78, 0.19),
        size: Vec3::new(0.07, 0.24, 0.05),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 6 左侧玫瑰饰物。
    ModelPart {
        offset: Vec3::new(-0.32, 1.56, 0.02),
        size: Vec3::new(0.18, 0.18, 0.18),
        rot: ZERO_ROT,
        color: PartColor::Rose,
    },
    // 7 右侧玫瑰饰物。
    ModelPart {
        offset: Vec3::new(0.32, 1.56, 0.02),
        size: Vec3::new(0.18, 0.18, 0.18),
        rot: ZERO_ROT,
        color: PartColor::Rose,
    },
    // 8 胸前玫瑰/缎带。
    ModelPart {
        offset: Vec3::new(0.0, 1.12, 0.22),
        size: Vec3::new(0.24, 0.13, 0.08),
        rot: ZERO_ROT,
        color: PartColor::Rose,
    },
    // 9 白色披风（垂至小腿，背后）。
    ModelPart {
        offset: Vec3::new(0.0, 0.98, -0.25),
        size: Vec3::new(0.66, 1.04, 0.10),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    // 10 左臂（待机自然下垂，攻击/旋转时由动画逻辑重定位到握点）。
    ModelPart {
        offset: Vec3::new(-0.37, 1.02, 0.04),
        size: Vec3::new(0.15, 0.46, 0.17),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 11 右臂。
    ModelPart {
        offset: Vec3::new(0.37, 1.02, 0.06),
        size: Vec3::new(0.15, 0.46, 0.17),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 12 右腿。
    ModelPart {
        offset: Vec3::new(0.15, 0.36, 0.0),
        size: Vec3::new(0.20, 0.68, 0.26),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
    // 13 大剑剑身（深色钢，长度超过普通剑士身高）。
    ModelPart {
        offset: Vec3::new(0.46, 1.81, 0.16),
        size: Vec3::new(0.17, 1.38, 0.09),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
    // 14 剑刃高光/开刃线。
    ModelPart {
        offset: Vec3::new(0.46, 1.81, 0.21),
        size: Vec3::new(0.06, 1.30, 0.03),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    // 15 护手（宽大金色十字护手）。
    ModelPart {
        offset: Vec3::new(0.46, 1.06, 0.16),
        size: Vec3::new(0.52, 0.11, 0.14),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 16 剑柄。
    ModelPart {
        offset: Vec3::new(0.46, 0.84, 0.16),
        size: Vec3::new(0.10, 0.36, 0.10),
        rot: ZERO_ROT,
        color: PartColor::Leather,
    },
    // 17 剑首。
    ModelPart {
        offset: Vec3::new(0.46, 0.61, 0.16),
        size: Vec3::new(0.16, 0.16, 0.16),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 18 剑身十字纹竖条。
    ModelPart {
        offset: Vec3::new(0.46, 1.80, 0.215),
        size: Vec3::new(0.065, 0.36, 0.025),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 19 剑身十字纹横条。
    ModelPart {
        offset: Vec3::new(0.46, 1.90, 0.215),
        size: Vec3::new(0.22, 0.065, 0.025),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 20 腰甲金边。
    ModelPart {
        offset: Vec3::new(0.0, 0.72, 0.02),
        size: Vec3::new(0.60, 0.12, 0.44),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 21 左肩甲。
    ModelPart {
        offset: Vec3::new(-0.36, 1.27, 0.02),
        size: Vec3::new(0.24, 0.18, 0.34),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    // 22 右肩甲。
    ModelPart {
        offset: Vec3::new(0.36, 1.27, 0.02),
        size: Vec3::new(0.24, 0.18, 0.34),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    // 23 裙甲。
    ModelPart {
        offset: Vec3::new(0.0, 0.70, 0.0),
        size: Vec3::new(0.54, 0.34, 0.42),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 24 兜帽十字纹横条（金）。
    ModelPart {
        offset: Vec3::new(0.0, 1.85, 0.195),
        size: Vec3::new(0.22, 0.065, 0.05),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 25 银蓝刘海（露在兜帽前缘，遮住额头上部）。
    ModelPart {
        offset: Vec3::new(0.0, 1.65, 0.14),
        size: Vec3::new(0.30, 0.12, 0.10),
        rot: ZERO_ROT,
        color: PartColor::Hair,
    },
    // 26 左侧鬓发（垂在脸侧，参考图银蓝长发特征）。
    ModelPart {
        offset: Vec3::new(-0.18, 1.42, 0.12),
        size: Vec3::new(0.08, 0.38, 0.12),
        rot: ZERO_ROT,
        color: PartColor::Hair,
    },
    // 27 右侧鬓发。
    ModelPart {
        offset: Vec3::new(0.18, 1.42, 0.12),
        size: Vec3::new(0.08, 0.38, 0.12),
        rot: ZERO_ROT,
        color: PartColor::Hair,
    },
];

const ARCHER_PARTS: [ModelPart; 18] = [
    ModelPart {
        offset: Vec3::new(-0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.66, 0.0),
        size: Vec3::new(0.38, 0.46, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.00, 0.01),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.14, -0.01),
        size: Vec3::new(0.34, 0.12, 0.34),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 短弓：握把 + 上下各两段折线弓臂 + 弓弦 + 搭箭，组成可辨识的弧线轮廓。
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.26),
        size: Vec3::new(0.06, 0.16, 0.08),
        rot: ZERO_ROT,
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.085, 0.12),
        size: Vec3::new(0.016, 0.49, 0.016),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.595, 0.12),
        size: Vec3::new(0.016, 0.49, 0.016),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.035, 0.225),
        size: Vec3::new(0.045, 0.22, 0.06),
        rot: Vec3::new(-0.234, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.235, 0.16),
        size: Vec3::new(0.04, 0.21, 0.055),
        rot: Vec3::new(-0.398, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.645, 0.225),
        size: Vec3::new(0.045, 0.22, 0.06),
        rot: Vec3::new(0.234, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.445, 0.16),
        size: Vec3::new(0.04, 0.21, 0.055),
        rot: Vec3::new(0.398, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.48),
        size: Vec3::new(0.028, 0.028, 0.64),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.83),
        size: Vec3::new(0.06, 0.06, 0.14),
        rot: Vec3::new(0.0, 0.0, std::f32::consts::FRAC_PI_4),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.84, -0.15),
        size: Vec3::new(0.13, 0.44, 0.13),
        rot: Vec3::new(0.22, 0.0, 0.22),
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(-0.22, 1.07, -0.10),
        size: Vec3::new(0.10, 0.08, 0.10),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 右腿、左臂、右臂（行走摆动）。
    ModelPart {
        offset: Vec3::new(0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.25, 0.77, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.25, 0.77, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
];

/// 抛射弓手：宽檐软帽 + 长弓（更长弓臂/弓弦/搭箭）+ 高箭袋，轮廓明显区别于普通弓手。
const HIGH_ARC_ARCHER_PARTS: [ModelPart; 19] = [
    ModelPart {
        offset: Vec3::new(-0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.66, 0.0),
        size: Vec3::new(0.38, 0.46, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.00, 0.01),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.125, 0.0),
        size: Vec3::new(0.46, 0.06, 0.46),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.20, 0.0),
        size: Vec3::new(0.26, 0.14, 0.26),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 长弓：金色握把 + 四段弓臂 + 长弓弦 + 搭箭。
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.28),
        size: Vec3::new(0.065, 0.18, 0.08),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.16, 0.10),
        size: Vec3::new(0.016, 0.64, 0.016),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.52, 0.10),
        size: Vec3::new(0.016, 0.64, 0.016),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.075, 0.23),
        size: Vec3::new(0.045, 0.30, 0.058),
        rot: Vec3::new(-0.332, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.35, 0.14),
        size: Vec3::new(0.04, 0.27, 0.052),
        rot: Vec3::new(-0.298, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.605, 0.23),
        size: Vec3::new(0.045, 0.30, 0.058),
        rot: Vec3::new(0.332, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.33, 0.14),
        size: Vec3::new(0.04, 0.27, 0.052),
        rot: Vec3::new(0.298, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.50),
        size: Vec3::new(0.028, 0.028, 0.78),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.93),
        size: Vec3::new(0.065, 0.065, 0.15),
        rot: Vec3::new(0.0, 0.0, std::f32::consts::FRAC_PI_4),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.86, -0.16),
        size: Vec3::new(0.14, 0.56, 0.14),
        rot: Vec3::new(0.22, 0.0, 0.22),
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(-0.23, 1.14, -0.09),
        size: Vec3::new(0.12, 0.10, 0.12),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    // 右腿、左臂、右臂（行走摆动）。
    ModelPart {
        offset: Vec3::new(0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.25, 0.77, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.25, 0.77, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
];

// ---- 渲染 LOD：中景 2 盒简化体、远景 1 盒代理 ----
const SWORDSMAN_LOD1: [ModelPart; 2] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.62, 0.0),
        size: Vec3::new(0.55, 1.05, 0.45),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.05, 0.0),
        size: Vec3::new(0.30, 0.28, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
];

const SPEARMAN_LOD1: [ModelPart; 3] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.62, 0.0),
        size: Vec3::new(0.50, 1.05, 0.38),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.05, 0.0),
        size: Vec3::new(0.26, 0.26, 0.26),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.25, 0.40),
        size: Vec3::new(0.055, 2.10, 0.055),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
];

const ROSE_KNIGHT_LOD1: [ModelPart; 5] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.96, 0.0),
        size: Vec3::new(0.62, 1.52, 0.50),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.62, 0.04),
        size: Vec3::new(0.30, 0.30, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.10, -0.24),
        size: Vec3::new(0.56, 0.96, 0.12),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    ModelPart {
        offset: Vec3::new(0.46, 1.70, 0.16),
        size: Vec3::new(0.17, 1.46, 0.10),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.46, 1.02, 0.16),
        size: Vec3::new(0.50, 0.12, 0.15),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
];

const ARCHER_LOD1: [ModelPart; 3] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.60, 0.0),
        size: Vec3::new(0.45, 1.05, 0.40),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.0),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.14),
        size: Vec3::new(0.05, 0.95, 0.06),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
];

const HIGH_ARC_LOD1: [ModelPart; 4] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.62, 0.0),
        size: Vec3::new(0.38, 1.10, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.0),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.12, 0.0),
        size: Vec3::new(0.42, 0.10, 0.42),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.84, 0.12),
        size: Vec3::new(0.05, 1.24, 0.06),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
];

const CAVALRY_LOD1: [ModelPart; 2] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.65, 0.0),
        size: Vec3::new(0.80, 0.90, 1.30),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.25, 0.0),
        size: Vec3::new(0.44, 0.55, 0.44),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
];

/// 弓骑兵：马匹 + 轻甲骑手 + 背负短弓/箭袋 + 腰间短剑（双武器切换由动画驱动）。
const HORSE_ARCHER_PARTS: [ModelPart; 21] = [
    // 0..=7 马匹（与骑兵相同的马体/马颈/马头/马尾与四腿）。
    ModelPart {
        offset: Vec3::new(0.0, 0.78, 0.0),
        size: Vec3::new(0.48, 0.44, 0.98),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.46),
        size: Vec3::new(0.24, 0.46, 0.30),
        rot: Vec3::new(0.35, 0.0, 0.0),
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.21, 0.68),
        size: Vec3::new(0.22, 0.24, 0.38),
        rot: Vec3::new(0.10, 0.0, 0.0),
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.86, -0.53),
        size: Vec3::new(0.10, 0.34, 0.12),
        rot: Vec3::new(-0.45, 0.0, 0.0),
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.30, 0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.17, 0.30, 0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.30, -0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.17, 0.30, -0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    // 8..=11 鞍具与轻甲骑手躯干/头/皮帽。
    ModelPart {
        offset: Vec3::new(0.0, 0.99, 0.0),
        size: Vec3::new(0.58, 0.14, 0.52),
        rot: ZERO_ROT,
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.22, -0.02),
        size: Vec3::new(0.38, 0.42, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.53, -0.02),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.67, -0.02),
        size: Vec3::new(0.30, 0.12, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Leather,
    },
    // 12..=15 双腿与双臂（骑乘/挥砍/拉弓动画驱动）。
    ModelPart {
        offset: Vec3::new(-0.28, 1.04, 0.04),
        size: Vec3::new(0.12, 0.42, 0.18),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.28, 1.04, 0.04),
        size: Vec3::new(0.12, 0.42, 0.18),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.24, 1.29, 0.0),
        size: Vec3::new(0.11, 0.34, 0.13),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.24, 1.29, 0.0),
        size: Vec3::new(0.11, 0.34, 0.13),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 16 复合短弓（初始背负）、17 搭箭、18/19 短剑与护手、20 箭袋。
    ModelPart {
        offset: Vec3::new(0.0, 1.18, -0.30),
        size: Vec3::new(0.06, 0.86, 0.06),
        rot: Vec3::new(0.0, 0.0, 0.35),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.12, 1.30, -0.28),
        size: Vec3::new(0.026, 0.50, 0.026),
        rot: Vec3::new(0.0, 0.0, 0.35),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.34, 0.96, -0.04),
        size: Vec3::new(0.055, 0.74, 0.085),
        rot: Vec3::new(0.0, 0.0, 0.22),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.36, 1.34, -0.04),
        size: Vec3::new(0.14, 0.06, 0.15),
        rot: Vec3::new(0.0, 0.0, 0.22),
        color: PartColor::Gold,
    },
    ModelPart {
        offset: Vec3::new(-0.16, 1.28, -0.29),
        size: Vec3::new(0.14, 0.40, 0.14),
        rot: Vec3::new(0.15, 0.0, -0.20),
        color: PartColor::Leather,
    },
];

const HORSE_ARCHER_LOD1: [ModelPart; 3] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.65, 0.0),
        size: Vec3::new(0.80, 0.90, 1.30),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.25, 0.0),
        size: Vec3::new(0.44, 0.55, 0.44),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.28, 1.20, 0.0),
        size: Vec3::new(0.06, 0.85, 0.06),
        rot: Vec3::new(0.0, 0.0, 0.30),
        color: PartColor::Wood,
    },
];

const FIRE_POT_THROWER_PARTS: [ModelPart; 13] = [
    // 0 左腿、1 躯干、2 头、3 兜帽
    ModelPart {
        offset: Vec3::new(-0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.66, 0.0),
        size: Vec3::new(0.38, 0.46, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.00, 0.01),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.14, -0.01),
        size: Vec3::new(0.34, 0.12, 0.34),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 4 皮围裙、5 右腿、6 左臂、7 右臂（抛投手）
    ModelPart {
        offset: Vec3::new(0.0, 0.60, 0.16),
        size: Vec3::new(0.36, 0.46, 0.08),
        rot: ZERO_ROT,
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(0.08, 0.21, 0.0),
        size: Vec3::new(0.13, 0.42, 0.20),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.25, 0.84, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.25, 0.84, 0.0),
        size: Vec3::new(0.11, 0.36, 0.14),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    // 8 手持火油罐（陶罐 + 火芯）；9 背后木架；10/11 备用火油罐；12 头巾。
    ModelPart {
        offset: Vec3::new(0.30, 0.80, 0.30),
        size: Vec3::new(0.17, 0.19, 0.17),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.78, -0.21),
        size: Vec3::new(0.36, 0.36, 0.18),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(-0.15, 0.78, -0.32),
        size: Vec3::new(0.15, 0.17, 0.15),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    ModelPart {
        offset: Vec3::new(0.15, 0.66, -0.32),
        size: Vec3::new(0.15, 0.17, 0.15),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.99, 0.10),
        size: Vec3::new(0.26, 0.08, 0.10),
        rot: ZERO_ROT,
        color: PartColor::TeamLight,
    },
];

const FIRE_POT_THROWER_LOD1: [ModelPart; 4] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.62, 0.0),
        size: Vec3::new(0.42, 1.08, 0.34),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.0),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.78, -0.22),
        size: Vec3::new(0.36, 0.36, 0.18),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 0.82, 0.24),
        size: Vec3::new(0.20, 0.22, 0.20),
        rot: ZERO_ROT,
        color: PartColor::Gold,
    },
];

const CANNON_LOD1: [ModelPart; 2] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.40, 0.0),
        size: Vec3::new(0.80, 0.60, 1.25),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.75, 0.10),
        size: Vec3::new(0.35, 0.30, 0.90),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
];

pub(crate) fn unit_lod1_parts(kind: UnitKind) -> &'static [ModelPart] {
    unit_visual_def(kind).lod1_parts
}

/// 远景单盒代形的 (尺寸, 局部中心偏移)。
pub(crate) fn unit_lod2_shape(kind: UnitKind) -> (Vec3, Vec3) {
    let def = unit_visual_def(kind);
    (def.lod2_size, def.lod2_offset)
}

const CAVALRY_PARTS: [ModelPart; 18] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.78, 0.0),
        size: Vec3::new(0.48, 0.44, 0.98),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.02, 0.46),
        size: Vec3::new(0.24, 0.46, 0.30),
        rot: Vec3::new(0.35, 0.0, 0.0),
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.21, 0.68),
        size: Vec3::new(0.22, 0.24, 0.38),
        rot: Vec3::new(0.10, 0.0, 0.0),
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.86, -0.53),
        size: Vec3::new(0.10, 0.34, 0.12),
        rot: Vec3::new(-0.45, 0.0, 0.0),
        color: PartColor::Leather,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.30, 0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.17, 0.30, 0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(-0.17, 0.30, -0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.17, 0.30, -0.34),
        size: Vec3::new(0.13, 0.60, 0.13),
        rot: ZERO_ROT,
        color: PartColor::Horse,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.99, 0.0),
        size: Vec3::new(0.58, 0.14, 0.52),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.22, -0.02),
        size: Vec3::new(0.38, 0.42, 0.28),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.55, -0.02),
        size: Vec3::new(0.24, 0.24, 0.24),
        rot: ZERO_ROT,
        color: PartColor::Skin,
    },
    ModelPart {
        offset: Vec3::new(0.0, 1.68, -0.02),
        size: Vec3::new(0.30, 0.12, 0.30),
        rot: ZERO_ROT,
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.20, 0.06),
        size: Vec3::new(0.05, 1.45, 0.05),
        rot: Vec3::new(0.30, 0.0, 0.0),
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(0.30, 1.94, 0.29),
        size: Vec3::new(0.07, 0.18, 0.07),
        rot: Vec3::new(0.30, 0.0, 0.0),
        color: PartColor::Gold,
    },
    // 骑手双腿、双臂（追加在末尾，不影响骑枪索引）。
    ModelPart {
        offset: Vec3::new(-0.28, 1.04, 0.04),
        size: Vec3::new(0.12, 0.42, 0.18),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.28, 1.04, 0.04),
        size: Vec3::new(0.12, 0.42, 0.18),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(-0.24, 1.29, 0.0),
        size: Vec3::new(0.11, 0.34, 0.13),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
    ModelPart {
        offset: Vec3::new(0.24, 1.29, 0.0),
        size: Vec3::new(0.11, 0.34, 0.13),
        rot: ZERO_ROT,
        color: PartColor::TeamDark,
    },
];

const CANNON_PARTS: [ModelPart; 8] = [
    ModelPart {
        offset: Vec3::new(0.0, 0.40, 0.0),
        size: Vec3::new(0.62, 0.26, 1.00),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
    ModelPart {
        offset: Vec3::new(-0.39, 0.26, -0.10),
        size: Vec3::new(0.12, 0.46, 0.46),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.39, 0.26, -0.10),
        size: Vec3::new(0.12, 0.46, 0.46),
        rot: ZERO_ROT,
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.72, 0.16),
        size: Vec3::new(0.24, 0.24, 1.08),
        rot: Vec3::new(-0.20, 0.0, 0.0),
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.83, 0.69),
        size: Vec3::new(0.30, 0.30, 0.14),
        rot: Vec3::new(-0.20, 0.0, 0.0),
        color: PartColor::Metal,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.63, -0.31),
        size: Vec3::new(0.28, 0.28, 0.22),
        rot: Vec3::new(-0.20, 0.0, 0.0),
        color: PartColor::MetalDark,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.48, 0.43),
        size: Vec3::new(0.66, 0.24, 0.10),
        rot: ZERO_ROT,
        color: PartColor::Team,
    },
    ModelPart {
        offset: Vec3::new(0.0, 0.30, -0.62),
        size: Vec3::new(0.10, 0.10, 0.32),
        rot: ZERO_ROT,
        color: PartColor::Wood,
    },
];

/// 兵种表现层模型定义（按兵种目录索引注册；GPU 实例化与 CPU 回退共用）。
pub(crate) struct UnitVisualDef {
    pub(crate) parts: &'static [ModelPart],
    pub(crate) lod1_parts: &'static [ModelPart],
    pub(crate) lod2_size: Vec3,
    pub(crate) lod2_offset: Vec3,
}

/// 视觉目录：下标与 `UnitKind::index()` 一致，由完整性测试校验。
static UNIT_VISUALS: [UnitVisualDef; UnitKind::COUNT] = [
    UnitVisualDef {
        parts: &SWORDSMAN_PARTS,
        lod1_parts: &SWORDSMAN_LOD1,
        lod2_size: Vec3::new(0.60, 1.30, 0.50),
        lod2_offset: Vec3::new(0.0, 0.65, 0.0),
    },
    UnitVisualDef {
        parts: &ARCHER_PARTS,
        lod1_parts: &ARCHER_LOD1,
        lod2_size: Vec3::new(0.48, 1.20, 0.42),
        lod2_offset: Vec3::new(0.0, 0.60, 0.0),
    },
    UnitVisualDef {
        parts: &CAVALRY_PARTS,
        lod1_parts: &CAVALRY_LOD1,
        lod2_size: Vec3::new(0.85, 1.55, 1.40),
        lod2_offset: Vec3::new(0.0, 0.78, 0.0),
    },
    UnitVisualDef {
        parts: &CANNON_PARTS,
        lod1_parts: &CANNON_LOD1,
        lod2_size: Vec3::new(0.85, 0.90, 1.35),
        lod2_offset: Vec3::new(0.0, 0.45, 0.0),
    },
    UnitVisualDef {
        parts: &HIGH_ARC_ARCHER_PARTS,
        lod1_parts: &HIGH_ARC_LOD1,
        lod2_size: Vec3::new(0.50, 1.25, 0.46),
        lod2_offset: Vec3::new(0.0, 0.63, 0.0),
    },
    UnitVisualDef {
        parts: &SPEARMAN_PARTS,
        lod1_parts: &SPEARMAN_LOD1,
        lod2_size: Vec3::new(0.55, 1.35, 0.46),
        lod2_offset: Vec3::new(0.0, 0.68, 0.0),
    },
    UnitVisualDef {
        parts: &ROSE_KNIGHT_PARTS,
        lod1_parts: &ROSE_KNIGHT_LOD1,
        lod2_size: Vec3::new(0.78, 1.95, 0.62),
        lod2_offset: Vec3::new(0.0, 0.98, 0.0),
    },
    UnitVisualDef {
        parts: &HORSE_ARCHER_PARTS,
        lod1_parts: &HORSE_ARCHER_LOD1,
        lod2_size: Vec3::new(0.85, 1.55, 1.40),
        lod2_offset: Vec3::new(0.0, 0.78, 0.0),
    },
    UnitVisualDef {
        parts: &FIRE_POT_THROWER_PARTS,
        lod1_parts: &FIRE_POT_THROWER_LOD1,
        lod2_size: Vec3::new(0.55, 1.25, 0.48),
        lod2_offset: Vec3::new(0.0, 0.62, 0.0),
    },
];

pub(crate) fn unit_visual_def(kind: UnitKind) -> &'static UnitVisualDef {
    &UNIT_VISUALS[kind.index()]
}

/// 按兵种返回模型部件表（GPU 实例化与 CPU 回退共用同一数据源）。
pub(crate) fn unit_parts(kind: UnitKind) -> &'static [ModelPart] {
    unit_visual_def(kind).parts
}

fn part_color_index(color: PartColor) -> usize {
    match color {
        PartColor::Team => 0,
        PartColor::TeamDark => 1,
        PartColor::TeamLight => 2,
        PartColor::Skin => 3,
        PartColor::Metal => 4,
        PartColor::MetalDark => 5,
        PartColor::Wood => 6,
        PartColor::Leather => 7,
        PartColor::Horse => 8,
        PartColor::Gold => 9,
        PartColor::Rose => 10,
        PartColor::Hair => 11,
    }
}

/// 预计算的线性颜色调色板：`[阵营][PartColor]`。
/// 避免每帧为数十万实例重复做 sRGB→linear 的 `powf` 转换。
pub(crate) fn color_palette() -> &'static [[[f32; 3]; 12]; 2] {
    static PALETTE: OnceLock<[[[f32; 3]; 12]; 2]> = OnceLock::new();
    PALETTE.get_or_init(|| {
        std::array::from_fn(|team| {
            let base = linear_rgb(team_linear_color(team));
            [
                base,
                [base[0] * 0.55, base[1] * 0.55, base[2] * 0.62],
                [
                    (base[0] * 1.25 + 0.04).min(1.0),
                    (base[1] * 1.25 + 0.04).min(1.0),
                    (base[2] * 1.25 + 0.04).min(1.0),
                ],
                linear_rgb([0.93, 0.76, 0.60]),
                linear_rgb([0.82, 0.84, 0.88]),
                linear_rgb([0.28, 0.30, 0.34]),
                linear_rgb([0.48, 0.32, 0.18]),
                linear_rgb([0.30, 0.21, 0.13]),
                linear_rgb([0.38, 0.26, 0.17]),
                linear_rgb([0.88, 0.70, 0.28]),
                // 玫瑰红与银蓝发色（固定材质色，不随阵营变化）。
                linear_rgb([0.78, 0.13, 0.26]),
                linear_rgb([0.68, 0.78, 0.90]),
            ]
        })
    })
}

/// 解析部件线性颜色：阵营色由场景蓝/红基色派生深浅，其余为材质固定色。
pub(crate) fn part_color_linear(team: usize, color: PartColor) -> [f32; 3] {
    color_palette()[team.min(1)][part_color_index(color)]
}

/// 部件局部欧拉角转四元数。
pub(crate) fn part_rotation(euler: Vec3) -> Quat {
    if euler == Vec3::ZERO {
        Quat::IDENTITY
    } else if euler.y == 0.0 && euler.z == 0.0 {
        Quat::from_rotation_x(euler.x)
    } else if euler.x == 0.0 && euler.z == 0.0 {
        Quat::from_rotation_y(euler.y)
    } else if euler.x == 0.0 && euler.y == 0.0 {
        Quat::from_rotation_z(euler.z)
    } else {
        Quat::from_euler(EulerRot::XYZ, euler.x, euler.y, euler.z)
    }
}

/// 预计算的部件静态模板：避免每帧对每个部件重复做欧拉角转四元数与颜色索引映射。
#[derive(Clone, Copy)]
pub(crate) struct PartTemplate {
    pub(crate) offset: Vec3,
    pub(crate) size: Vec3,
    pub(crate) rot: Quat,
    pub(crate) color: usize,
}

fn build_part_templates(parts: &[ModelPart]) -> Vec<PartTemplate> {
    parts
        .iter()
        .map(|part| PartTemplate {
            offset: part.offset,
            size: part.size,
            rot: part_rotation(part.rot),
            color: part_color_index(part.color),
        })
        .collect()
}

/// 按兵种返回 LOD0 完整模型的预计算模板。
pub(crate) fn unit_part_templates(kind: UnitKind) -> &'static [PartTemplate] {
    static TEMPLATES: OnceLock<[Vec<PartTemplate>; UnitKind::COUNT]> = OnceLock::new();
    let all = TEMPLATES.get_or_init(|| {
        std::array::from_fn(|slot| build_part_templates(unit_parts(UnitKind::ALL[slot])))
    });
    &all[kind.index()]
}

/// 按兵种返回 LOD1 简化模型的预计算模板。
pub(crate) fn unit_lod1_templates(kind: UnitKind) -> &'static [PartTemplate] {
    static TEMPLATES: OnceLock<[Vec<PartTemplate>; UnitKind::COUNT]> = OnceLock::new();
    let all = TEMPLATES.get_or_init(|| {
        std::array::from_fn(|slot| build_part_templates(unit_lod1_parts(UnitKind::ALL[slot])))
    });
    &all[kind.index()]
}

pub(crate) fn unit_instance_count_for_kind(kind: UnitKind, lod: usize) -> usize {
    match lod {
        0 => unit_part_templates(kind).len(),
        1 => unit_lod1_templates(kind).len(),
        _ => 1,
    }
}

pub(crate) fn unit_instance_count(s: &UnitSnapshot, lod: usize) -> usize {
    unit_instance_count_for_kind(s.kind, lod)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_catalog_covers_all_unit_kinds() {
        assert_eq!(UNIT_VISUALS.len(), UnitKind::COUNT);
        assert_eq!(UnitKind::ALL.len(), UnitKind::COUNT);
        assert_eq!(crate::anim_lab::LAB_KINDS, UnitKind::ALL);
        for (index, kind) in UnitKind::ALL.into_iter().enumerate() {
            let def = unit_visual_def(kind);
            assert_eq!(kind.index(), index);
            assert_eq!(kind_index(kind), index);
            assert!(!def.parts.is_empty(), "{kind:?} 缺少 LOD0 模型部件");
            assert!(!def.lod1_parts.is_empty(), "{kind:?} 缺少 LOD1 模型部件");
            assert!(
                def.lod2_size.x > 0.0 && def.lod2_size.y > 0.0 && def.lod2_size.z > 0.0,
                "{kind:?} LOD2 代形尺寸必须为正"
            );
            assert!(std::ptr::eq(unit_parts(kind), def.parts));
            assert!(std::ptr::eq(unit_lod1_parts(kind), def.lod1_parts));
            assert_eq!(
                unit_lod2_shape(kind),
                (def.lod2_size, def.lod2_offset)
            );
            assert!(!unit_part_templates(kind).is_empty());
            assert!(!unit_lod1_templates(kind).is_empty());
        }
    }

    #[test]
    fn rose_knight_visual_matches_greatsword_layout() {
        let def = unit_visual_def(UnitKind::RoseKnight);
        assert_eq!(def.parts.len(), 28, "玫瑰骑士部件索引布局应与动画常量一致");
        // 大剑 13..=19、双臂 10/11、双腿 0/12。
        assert_eq!(def.parts[13].color, PartColor::MetalDark);
        assert_eq!(def.parts[15].color, PartColor::Gold);
        assert_eq!(def.parts[10].color, PartColor::TeamDark);
        assert_eq!(def.parts[11].color, PartColor::TeamDark);
        assert_eq!(def.parts[0].color, PartColor::MetalDark);
        assert_eq!(def.parts[12].color, PartColor::MetalDark);
        // 参考图特征：红玫瑰、银蓝长发、白/阵营色披风与兜帽十字纹。
        assert!(def.parts.iter().any(|p| p.color == PartColor::Rose));
        assert!(def.parts.iter().any(|p| p.color == PartColor::Hair));
        assert!(def.parts.iter().any(|p| p.color == PartColor::TeamLight));
        assert!(def.parts.iter().any(|p| p.color == PartColor::Gold));
        // 传说单位模型应明显高于普通步兵。
        let max_y = def
            .parts
            .iter()
            .map(|p| p.offset.y + p.size.y * 0.5)
            .fold(0.0_f32, f32::max);
        assert!(max_y > 2.2, "玫瑰骑士应携带超过 2.2m 高的大剑轮廓: {max_y}");
    }
}
