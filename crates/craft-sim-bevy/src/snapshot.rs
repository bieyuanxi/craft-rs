use std::time::Instant;

use bevy_ecs::prelude::*;

use crate::components::{BlueprintTag, SimHealth, SimId, SimPose, SimTeam};
use crate::resources::{SnapshotBuffer, SimSnapshotLite, StageDurations};

#[inline]
fn fnv_write_u32(h: &mut u64, value: u32) {
    *h ^= u64::from(value);
    *h = h.wrapping_mul(0x0000_0100_0000_01B3);
}

pub fn snapshot_units(
    query: Query<(&SimId, &SimTeam, &BlueprintTag, &SimPose, &SimHealth)>,
    mut out: ResMut<SnapshotBuffer>,
    mut stages: ResMut<StageDurations>,
) {
    let started = Instant::now();
    out.units.clear();
    out.units.reserve(query.iter().len());
    for (id, team, tag, pose, health) in &query {
        out.units.push(SimSnapshotLite {
            id: id.0,
            team: team.0,
            tag: tag.0,
            pos: pose.pos,
            yaw: pose.yaw,
            hp: health.hp,
        });
    }
    out.units.sort_unstable_by_key(|s| s.id);
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for s in &out.units {
        fnv_write_u32(&mut hash, s.id);
        fnv_write_u32(&mut hash, u32::from(s.team));
        fnv_write_u32(&mut hash, u32::from(s.tag));
        fnv_write_u32(&mut hash, s.pos.x.to_bits());
        fnv_write_u32(&mut hash, s.pos.y.to_bits());
        fnv_write_u32(&mut hash, s.yaw.to_bits());
        fnv_write_u32(&mut hash, s.hp.to_bits());
    }
    out.hash = hash;
    stages.snapshot_ms = started.elapsed().as_secs_f32() * 1000.0;
}
