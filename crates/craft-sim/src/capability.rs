use super::*;
use crate::tuning::*;

/// 玫瑰骑士专属技能计时（稀疏存储：仅具备特殊能力的单位有表项）。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RoseKnightState {
    /// 旋转大剑剩余持续时间（秒；0 表示未在旋转）。
    pub(crate) spin_timer: f32,
    /// 旋转大剑冷却剩余秒数。
    pub(crate) spin_cooldown: f32,
    /// 玫瑰重斩冷却剩余秒数。
    pub(crate) heavy_cooldown: f32,
}

/// 弓骑兵双武器/骑射风筝状态（稀疏存储：仅骑射单位有表项）。
#[derive(Clone, Debug)]
pub(crate) struct HorseArcherState {
    /// 当前武器模式（弓/短剑）。
    pub(crate) weapon_mode: WeaponMode,
    /// 换武器剩余锁定秒数；> 0 时不能攻击。
    pub(crate) weapon_swap_timer: f32,
    /// 换武器锁定总时长（用于快照换武器进度）。
    pub(crate) weapon_swap_total: f32,
    /// 骑射威胁缓存（最近 9m 内威胁；脱战/目标死亡后清空）。
    pub(crate) skirmish_threat: Option<UnitId>,
    /// 下次刷新骑射威胁缓存的活跃 tick。
    pub(crate) next_threat_refresh: u64,
    /// 风筝后撤滞回状态（进入 9m 开启，退到 14m 或受阻解除）。
    pub(crate) kite_retreating: bool,
    /// 后撤受阻标记：贴墙/地形阻挡后停止后撤，待脱险或切短剑。
    pub(crate) kite_blocked: bool,
    /// 风筝锚点：未后撤时随当前位置更新，后撤距离不超过 leash_radius。
    pub(crate) kite_anchor: Vec2,
}

impl HorseArcherState {
    fn new(kind: UnitKind, id: UnitId, pos: Vec2) -> Self {
        Self {
            weapon_mode: WeaponMode::Bow,
            weapon_swap_timer: 0.0,
            weapon_swap_total: 0.0,
            skirmish_threat: None,
            next_threat_refresh: (id.0 as u64).wrapping_add(kind.index() as u64) % 4,
            kite_retreating: false,
            kite_blocked: false,
            kite_anchor: pos,
        }
    }
}

/// 单位灼烧状态（稀疏存储：普通单位被点燃时不再分配整块能力状态）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct BurningState {
    /// 灼烧剩余持续时间（整数 tick；0 表示未灼烧）。
    pub(crate) ticks_remaining: u32,
    /// 距下一次灼烧跳伤的剩余 tick（0 表示本 tick 立即跳伤）。
    pub(crate) tick_timer: u32,
    /// 灼烧来源发射者兵种（用于伤害结算与克制口径）。
    pub(crate) attacker: UnitKind,
}

impl SimWorld {
    /// 按兵种能力初始化稀疏状态表项（仅特殊能力/骑射兵种分配）。
    pub(crate) fn init_unit_capabilities(&mut self, kind: UnitKind, id: UnitId, pos: Vec2) {
        if kind.def().special.is_some() {
            self.rose_states.insert(id.0, RoseKnightState::default());
        }
        if kind.def().skirmisher.is_some() {
            self.horse_archer_states
                .insert(id.0, HorseArcherState::new(kind, id, pos));
        }
    }

    #[inline]
    pub(crate) fn rose_knight_state(&self, idx: usize) -> Option<&RoseKnightState> {
        // 目前仅玫瑰骑士具备特殊能力；先按兵种早退，避免普通单位热路径访问稀疏表。
        if self
            .units
            .get(idx)
            .is_none_or(|u| u.kind != UnitKind::RoseKnight)
        {
            return None;
        }
        self.rose_states.get(&(idx as u32))
    }

    #[inline]
    pub(crate) fn rose_knight_state_mut(&mut self, idx: usize) -> Option<&mut RoseKnightState> {
        if self
            .units
            .get(idx)
            .is_none_or(|u| u.kind != UnitKind::RoseKnight)
        {
            return None;
        }
        self.rose_states.get_mut(&(idx as u32))
    }

    #[inline]
    pub(crate) fn horse_archer_state(&self, idx: usize) -> Option<&HorseArcherState> {
        // 目前仅弓骑兵具备骑射/双武器能力；先按兵种早退。
        if self
            .units
            .get(idx)
            .is_none_or(|u| u.kind != UnitKind::HorseArcher)
        {
            return None;
        }
        self.horse_archer_states.get(&(idx as u32))
    }

    #[inline]
    pub(crate) fn horse_archer_state_mut(&mut self, idx: usize) -> Option<&mut HorseArcherState> {
        if self
            .units
            .get(idx)
            .is_none_or(|u| u.kind != UnitKind::HorseArcher)
        {
            return None;
        }
        self.horse_archer_states.get_mut(&(idx as u32))
    }

    #[inline]
    pub(crate) fn weapon_mode(&self, idx: usize) -> WeaponMode {
        self.horse_archer_state(idx)
            .map_or(WeaponMode::Bow, |state| state.weapon_mode)
    }

    #[inline]
    pub(crate) fn spin_timer(&self, idx: usize) -> f32 {
        self.rose_knight_state(idx)
            .map_or(0.0, |state| state.spin_timer)
    }

    #[inline]
    pub(crate) fn avoid_targets_for(&self, idx: usize) -> &[(UnitId, u64)] {
        if !self.units.get(idx).is_some_and(|u| u.has_avoid_targets) {
            return &[];
        }
        self.avoid_targets
            .get(&(idx as u32))
            .map_or(&[], Vec::as_slice)
    }

    #[inline]
    pub(crate) fn mark_target_avoid(
        &mut self,
        idx: usize,
        target: UnitId,
        tick_index: u64,
        ttl: u64,
    ) {
        let expires = tick_index.saturating_add(ttl);
        {
            let entries = self.avoid_targets.entry(idx as u32).or_default();
            if let Some(entry) = entries.iter_mut().find(|(id, _)| *id == target) {
                entry.1 = expires;
            } else {
                if entries.len() >= MAX_AVOID_TARGETS {
                    entries.remove(0);
                }
                entries.push((target, expires));
            }
        }
        if let Some(u) = self.units.get_mut(idx) {
            u.has_avoid_targets = true;
        }
    }

    #[inline]
    pub(crate) fn retain_avoid_targets(&mut self, idx: usize, tick_index: u64) {
        let key = idx as u32;
        if !self.units.get(idx).is_some_and(|u| u.has_avoid_targets) {
            return;
        }
        let empty = match self.avoid_targets.get_mut(&key) {
            Some(entries) => {
                entries.retain(|&(_, expires)| expires > tick_index);
                entries.is_empty()
            }
            None => true,
        };
        if empty {
            self.avoid_targets.remove(&key);
            if let Some(u) = self.units.get_mut(idx) {
                u.has_avoid_targets = false;
            }
        }
    }

    #[inline]
    pub(crate) fn clear_avoid_targets(&mut self, idx: usize) {
        if let Some(u) = self.units.get_mut(idx) {
            u.has_avoid_targets = false;
        }
        self.avoid_targets.remove(&(idx as u32));
    }

    /// 清理骑射风筝状态（新指令/重置时调用；非骑射单位不触碰稀疏表）。
    pub(crate) fn reset_skirmish_state(&mut self, idx: usize) {
        if self
            .units
            .get(idx)
            .is_none_or(|u| u.kind != UnitKind::HorseArcher)
        {
            return;
        }
        let pos = {
            let u = &self.units[idx];
            Vec2::new(u.pos.x, u.pos.z)
        };
        if let Some(state) = self.horse_archer_states.get_mut(&(idx as u32)) {
            state.skirmish_threat = None;
            state.kite_retreating = false;
            state.kite_blocked = false;
            state.kite_anchor = pos;
            state.next_threat_refresh = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_hot_struct_excludes_catalog_stats() {
        let unit_size = std::mem::size_of::<Unit>();
        println!("Unit size_of = {unit_size} bytes");
        assert_eq!(
            std::mem::size_of::<UnitStats>(),
            64,
            "兵种目录数值配置应保持 64B，不被复制进 Unit 热结构"
        );
        assert!(
            unit_size <= 160,
            "Unit 热结构应保持紧凑（已移除 UnitStats 与能力状态指针），实际 {unit_size}B"
        );
    }
}
