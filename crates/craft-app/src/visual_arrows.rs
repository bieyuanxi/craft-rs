//! 视觉层普通箭矢存储：由模拟层开火事件流驱动，只保存解析弹道参数，
//! 位置/朝向在渲染打包时按当前渲染时间计算，不参与任何权威模拟或状态哈希。

use std::collections::BTreeMap;

use craft_core::Vec3;
use craft_sim::ProjectileKind;

/// 单支视觉箭矢的解析弹道描述。
#[derive(Clone, Copy, Debug)]
pub struct VisualArrow {
    pub kind: ProjectileKind,
    pub origin: Vec3,
    pub velocity: Vec3,
    /// 向下加速度（m/s²，正值）。
    pub gravity: f32,
    pub launch_tick: u64,
    /// 精确飞行时间（秒）；到点后停在落点并等待命中 tick 清理。
    pub flight_time: f32,
}

/// 按过期 tick 分桶存储的活跃视觉箭矢；清理过期项为 O(过期桶)，不扫描全部活跃箭矢。
#[derive(Default)]
pub struct VisualArrowStore {
    buckets: BTreeMap<u64, Vec<VisualArrow>>,
    active: usize,
}

impl VisualArrowStore {
    pub fn insert(&mut self, expire_tick: u64, arrow: VisualArrow) {
        self.buckets.entry(expire_tick).or_default().push(arrow);
        self.active = self.active.saturating_add(1);
    }

    /// 清理所有 `expire_tick <= tick` 的箭矢（在应用新模拟快照时调用）。
    pub fn expire_through(&mut self, tick: u64) {
        while let Some((&key, _)) = self.buckets.first_key_value() {
            if key > tick {
                break;
            }
            if let Some(removed) = self.buckets.remove(&key) {
                self.active = self.active.saturating_sub(removed.len());
            }
        }
    }

    /// 遍历当前活跃视觉箭矢（按过期 tick 桶顺序确定）。
    pub fn iter(&self) -> impl Iterator<Item = &VisualArrow> {
        self.buckets.values().flat_map(|bucket| bucket.iter())
    }

    pub fn len(&self) -> usize {
        self.active
    }

    pub fn is_empty(&self) -> bool {
        self.active == 0
    }

    pub fn clear(&mut self) {
        self.buckets.clear();
        self.active = 0;
    }
}

/// 计算箭矢在给定渲染时刻的位置与速度；超过飞行时间后钳制到落点。
pub fn arrow_pose_at(
    arrow: &VisualArrow,
    tick_count: u64,
    tick_dt: f32,
    interp_time: f32,
) -> Option<(Vec3, Vec3)> {
    if !tick_dt.is_finite() || tick_dt <= 0.0 || !interp_time.is_finite() {
        return None;
    }
    let age =
        (tick_count.saturating_sub(arrow.launch_tick)) as f32 * tick_dt + interp_time.max(0.0);
    if !age.is_finite() || arrow.flight_time <= 0.0 {
        return None;
    }
    let t = age.min(arrow.flight_time);
    let gravity = if arrow.gravity.is_finite() {
        arrow.gravity
    } else {
        0.0
    };
    let gvec = Vec3::new(0.0, -gravity, 0.0);
    let pos = arrow.origin + arrow.velocity * t + gvec * (0.5 * t * t);
    let velocity = arrow.velocity + gvec * t;
    if !pos.is_finite() || !velocity.is_finite() {
        return None;
    }
    Some((pos, velocity))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_expires_by_tick_bucket_without_scanning_active() {
        let mut store = VisualArrowStore::default();
        let arrow = VisualArrow {
            kind: ProjectileKind::Arrow,
            origin: Vec3::ZERO,
            velocity: Vec3::new(0.0, 0.0, 10.0),
            gravity: 9.8,
            launch_tick: 1,
            flight_time: 0.5,
        };
        store.insert(11, arrow);
        store.insert(13, arrow);
        assert_eq!(store.len(), 2);
        store.expire_through(10);
        assert_eq!(store.len(), 2);
        store.expire_through(11);
        assert_eq!(store.len(), 1);
        assert_eq!(store.iter().count(), 1);
        store.expire_through(13);
        assert!(store.is_empty());
    }

    #[test]
    fn analytic_pose_respects_gravity_and_clamps_at_flight_end() {
        let arrow = VisualArrow {
            kind: ProjectileKind::LongArrow,
            origin: Vec3::new(1.0, 2.0, 3.0),
            velocity: Vec3::new(4.0, 6.0, 0.0),
            gravity: 2.0,
            launch_tick: 10,
            flight_time: 2.0,
        };
        // tick_dt=0.5，tick_count=11、interp=0.25 => age=0.75s
        let (pos, vel) = arrow_pose_at(&arrow, 11, 0.5, 0.25).expect("有效弹道");
        assert!((pos.x - (1.0 + 3.0)).abs() < 1e-5);
        assert!((pos.y - (2.0 + 4.5 - 0.5 * 2.0 * 0.5625)).abs() < 1e-5);
        assert!((pos.z - 3.0).abs() < 1e-6);
        assert!((vel.y - (6.0 - 2.0 * 0.75)).abs() < 1e-5);
        // 超过飞行时间后钳制到落点。
        let (end_pos, _) = arrow_pose_at(&arrow, 20, 0.5, 0.0).expect("有效落点");
        assert!((end_pos.x - (1.0 + 8.0)).abs() < 1e-5);
        assert!((end_pos.y - (2.0 + 12.0 - 4.0)).abs() < 1e-5);
    }
}
