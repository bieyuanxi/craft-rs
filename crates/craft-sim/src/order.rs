use super::*;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Formation {
    Line,
    Column,
    Square,
    Wedge,
    Loose,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Stance {
    Aggressive,
    Defensive,
    HoldFire,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnitState {
    Idle,
    Moving,
    Attacking,
    Routing,
    Dead,
}

impl UnitState {
    /// 稳定状态哈希 tag。
    #[inline]
    pub fn tag(self) -> u8 {
        match self {
            UnitState::Idle => 0,
            UnitState::Moving => 1,
            UnitState::Attacking => 2,
            UnitState::Routing => 3,
            UnitState::Dead => 4,
        }
    }
}

/// 小队级指令。传给 `issue_order` 时按所选单位所属小队生效。
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Order {
    /// 保持阵型移动到目标点（默认忽略途中敌人，但被攻击时按姿态反应）。
    Move {
        target: Vec2,
    },
    /// 攻击移动：行军中遇敌则停下交战，击溃后继续向目标推进。
    AttackMove {
        target: Vec2,
    },
    /// 集中攻击指定单位；目标死亡后回到自动索敌。
    AttackTarget {
        target: UnitId,
    },
    /// 冲锋：忽略阵型向目标区域/最近敌人高速突击。
    Charge {
        target: Vec2,
    },
    /// 撤退：向目标点撤离，不主动接战。
    Retreat {
        target: Vec2,
    },
    /// 原地坚守，不移动。
    Hold,
    /// 停止当前动作并清空指令。
    Stop,
    SetFormation(Formation),
    SetStance(Stance),
}
