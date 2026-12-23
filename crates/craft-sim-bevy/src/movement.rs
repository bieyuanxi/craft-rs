use std::time::Instant;

use bevy_ecs::prelude::*;

use crate::components::{SimMoveStats, SimOrder, SimPose};
use crate::resources::{ParallelOptions, SimConfig, SimNav, StageDurations};

/// 确定性移动系统：远距离采样共享流场方向，近距离直达目标；每实体独立更新。
/// 该阶段不依赖查询迭代顺序（单位之间无交叉写），后续 Phase 1 将接入完整 steering kernel。
#[inline]
fn move_one(pose: &mut SimPose, order: &SimOrder, stats: &SimMoveStats, nav: &SimNav, dt: f32) {
    let to_target = order.target - pose.pos;
    let dist = to_target.length();
    if !dist.is_finite() || dist <= 0.001 {
        return;
    }
    let direct = to_target / dist;
    let dir = if dist > 8.0 {
        let flow_dir = nav.flow.sample_world(pose.pos);
        if flow_dir.length_squared() > 1e-8 {
            flow_dir.normalize()
        } else {
            direct
        }
    } else {
        direct
    };
    let step = (stats.speed.max(0.0) * dt).min(dist);
    if step > 0.0 {
        pose.pos += dir * step;
        pose.yaw = dir.x.atan2(dir.y);
    }
}

pub fn move_units(
    mut poses: Query<(&mut SimPose, &SimOrder, &SimMoveStats)>,
    nav: Res<SimNav>,
    cfg: Res<SimConfig>,
    options: Res<ParallelOptions>,
    mut stages: ResMut<StageDurations>,
) {
    let started = Instant::now();
    let dt = 1.0 / cfg.tick_hz.max(1) as f32;
    if options.workers > 1 {
        let nav_ref = &*nav;
        poses
            .par_iter_mut()
            .for_each(move |(mut pose, order, stats)| {
                move_one(&mut pose, order, stats, nav_ref, dt);
            });
    } else {
        for (mut pose, order, stats) in &mut poses {
            move_one(&mut pose, order, stats, &nav, dt);
        }
    }
    stages.movement_ms = started.elapsed().as_secs_f32() * 1000.0;
}
