//! 状态哈希 schema v8：完整覆盖快照单位/物理弹丸/延迟箭矢队列/火场 + 指令/姿态/移动/稀疏能力/小队/AI/
//! 流场缓存/地形摘要与模拟参数。
//!
//! 仅逻辑状态进入权威 digest；`StageTimings` 等墙钟遥测、`Entity` 分配号与调度顺序
//! 不进入哈希。哈希在基准/测试末尾显式计算，不进入每 tick 热路径。

use bevy_ecs::prelude::*;
use craft_sim_kernel::GroupRole;

use crate::ai::{SimAiState, SimGroupOrder};
use crate::arrows::SimArrowShots;
use crate::combat::SimProjectiles;
use crate::components::{
    Burning, HorseArcherState, ManualAttackTarget, RoseKnightSkill, SimCombat, SimHealth,
    SimIdentity, SimMotion, SimOrderState, SkirmisherState,
};
use crate::resources::{
    EcsSnapshotBuffer, SimClock, SimFireState, SimNav, SimParams, SimSquads, SimTerrain,
    SimTerrainDigest, SimTerrainEvents, StateHasher, write_world_base,
};

#[inline]
fn hash_opt_unit(h: &mut StateHasher, value: Option<craft_core::UnitId>) {
    h.write_option_u32(value.map(|id| id.0));
}

#[inline]
fn hash_opt_squad(h: &mut StateHasher, value: Option<craft_core::SquadId>) {
    h.write_option_u32(value.map(|id| id.0));
}

fn hash_ai(h: &mut StateHasher, ai: &SimAiState) {
    h.write_u8(0xA1);
    h.write_u32(ai.decisions);
    h.write_u32(ai.orders_issued);
    h.write_u32(ai.campaigns.len() as u32);
    for (team, campaign) in &ai.campaigns {
        h.write_u8(team.0);
        h.write_vec2(campaign.advance_to);
        h.write_vec2(campaign.start_centroid);
        h.write_vec2(campaign.axis_dir);
        h.write_vec2(campaign.axis_perp);
        h.write_vec2(campaign.assault_objective);
        h.write_vec2(campaign.support_objective);
        h.write_vec2(campaign.flank_objective);
        h.write_f32(campaign.flank_side);
        h.write_bool(campaign.focus_active);
        h.write_option_vec2(campaign.focus_area);
        h.write_option_vec2(campaign.flank_target);
        h.write_option_vec2(campaign.reserve_point);
        h.write_option_vec2(campaign.defend_point);
        h.write_u64(campaign.next_decision_tick);
    }
    h.write_u32(ai.groups.len() as u32);
    for group in &ai.groups {
        h.write_u8(group.team.0);
        h.write_u8(match group.role {
            GroupRole::Assault => 0,
            GroupRole::Flank => 1,
            GroupRole::RangedSupport => 2,
            GroupRole::Reserve => 3,
            GroupRole::Defend => 4,
        });
        h.write_u32(group.squads.len() as u32);
        for squad in &group.squads {
            h.write_u32(squad.0);
        }
        h.write_vec2(group.objective);
        h.write_vec2(group.home);
        h.write_u32(group.offsets.len() as u32);
        for offset in &group.offsets {
            h.write_vec2(*offset);
        }
        h.write_u64(group.next_decision_tick);
        h.write_bool(group.committed);
        h.write_u64(group.hold_until);
        match group.last_order {
            None => h.write_u8(0),
            Some(SimGroupOrder::Hold) => h.write_u8(1),
            Some(SimGroupOrder::AttackMove(target)) => {
                h.write_u8(2);
                h.write_vec2(target);
            }
        }
    }
}

pub fn update_state_hash(world: &mut World) -> u64 {
    let mut h = StateHasher::new();
    {
        let out = world.resource::<EcsSnapshotBuffer>();
        let projectiles = world.resource::<SimProjectiles>();
        let fire = world.resource::<SimFireState>();
        write_world_base(&mut h, &out.units, &projectiles.items, &fire.patches);
        let arrows = world.resource::<SimArrowShots>();
        h.write_u8(0xA7);
        h.write_u32(arrows.pending_count() as u32);
        for (&impact_tick, bucket) in &arrows.pending {
            h.write_u64(impact_tick);
            h.write_u32(bucket.len() as u32);
            for a in bucket {
                h.write_u8(a.kind.tag());
                h.write_u8(a.attacker.tag());
                h.write_u8(a.team.0);
                h.write_u32(a.owner.0);
                h.write_u32(a.target.0);
                h.write_f32(a.raw_damage);
                h.write_vec3(a.impact_pos);
            }
        }
    }
    {
        let clock = world.resource::<SimClock>();
        h.write_u64(clock.tick);
        h.write_f32(clock.dt);
        let params = world.resource::<SimParams>();
        h.write_u64(params.seed);
        h.write_f32(params.gravity);
        h.write_f32(params.max_projectile_time);
        h.write_u32(params.tick_hz);
        let fire = world.resource::<SimFireState>();
        h.write_u32(fire.next_seed);
        h.write_bool(fire.burning_active);
        let digest = world.resource::<SimTerrainDigest>();
        h.write_u64(digest.hash);
        h.write_u64(digest.version);
        h.write_u64(digest.removed_blocks);
        let terrain = world.resource::<SimTerrain>();
        h.write_u64(terrain.0.solid_count() as u64);
        let events = world.resource::<SimTerrainEvents>();
        h.write_u32(events.explosions.len() as u32);
        for (pos, radius) in &events.explosions {
            h.write_vec3(*pos);
            h.write_f32(*radius);
        }
    }

    // 每单位补充指令/运动/战斗状态（存活单位稠密顺序；基础字段见快照哈希）。
    {
        let mut query = world.query_filtered::<(
            &SimIdentity,
            &SimHealth,
            &SimOrderState,
            &SimMotion,
            &SimCombat,
        ), ()>();
        h.write_u8(0xE1);
        if let Ok(iter) = query.contiguous_iter(world) {
            for (identities, healths, orders, motions, combats) in iter {
                for i in 0..identities.len() {
                    if healths[i].hp <= 0.0 {
                        continue;
                    }
                    h.write_u32(identities[i].sim_id.0);
                    let order = &orders[i];
                    h.write_option_vec2(order.order_target);
                    h.write_u16(order.flow_slot);
                    h.write_vec2(order.slot_offset);
                    hash_opt_unit(&mut h, order.target);
                    hash_opt_squad(&mut h, order.squad);
                    h.write_bool(order.manual_order);
                    h.write_u8(order.stance.tag());
                    h.write_u8(order.order_mode.tag());
                    let motion = &motions[i];
                    h.write_vec2(motion.momentum);
                    h.write_vec2(motion.knockback);
                    h.write_f32(motion.stagger);
                    h.write_f32(motion.charge);
                    h.write_u32(motion.stuck_ticks);
                    let combat = &combats[i];
                    h.write_f32(combat.windup_timer);
                    h.write_f32(combat.windup_total);
                    hash_opt_unit(&mut h, combat.windup_target);
                    h.write_u32(combat.blocked_ticks);
                }
            }
        }
    }

    // 稀疏能力/避让/手动目标组件（按 SimId 排序保证确定性）。
    {
        let mut query = world.query_filtered::<(&SimIdentity, &Burning), ()>();
        let mut entries: Vec<(u32, f32, f32, u32, u32, u8)> = query
            .iter(world)
            .map(|(id, b)| {
                (
                    id.sim_id.0,
                    b.remaining,
                    b.burn_ratio,
                    b.tick_timer,
                    b.ticks_remaining,
                    b.attacker.tag(),
                )
            })
            .collect();
        entries.sort_unstable_by_key(|entry| entry.0);
        h.write_u8(0xF1);
        h.write_u32(entries.len() as u32);
        for (id, remaining, ratio, timer, ticks, attacker) in entries {
            h.write_u32(id);
            h.write_f32(remaining);
            h.write_f32(ratio);
            h.write_u32(timer);
            h.write_u32(ticks);
            h.write_u8(attacker);
        }
    }
    {
        let mut query = world.query_filtered::<(&SimIdentity, &RoseKnightSkill), ()>();
        let mut entries: Vec<(u32, RoseKnightSkill)> = query
            .iter(world)
            .map(|(id, skill)| (id.sim_id.0, *skill))
            .collect();
        entries.sort_unstable_by_key(|entry| entry.0);
        h.write_u8(0xF3);
        h.write_u32(entries.len() as u32);
        for (id, skill) in entries {
            h.write_u32(id);
            h.write_f32(skill.spin_progress);
            h.write_bool(skill.heavy_strike_ready);
            h.write_f32(skill.spin_timer);
            h.write_f32(skill.spin_cooldown);
            h.write_f32(skill.heavy_cooldown);
        }
    }
    {
        let mut query = world.query_filtered::<(&SimIdentity, &HorseArcherState), ()>();
        let mut entries: Vec<(u32, HorseArcherState)> = query
            .iter(world)
            .map(|(id, state)| (id.sim_id.0, *state))
            .collect();
        entries.sort_unstable_by_key(|entry| entry.0);
        h.write_u8(0xF4);
        h.write_u32(entries.len() as u32);
        for (id, state) in entries {
            h.write_u32(id);
            h.write_u8(state.weapon_mode.tag());
            h.write_f32(state.weapon_swap_progress);
            h.write_f32(state.weapon_swap_timer);
            h.write_f32(state.weapon_swap_total);
            hash_opt_unit(&mut h, state.kite_target);
            h.write_u64(state.next_threat_refresh);
            h.write_bool(state.kite_retreating);
            h.write_bool(state.kite_blocked);
            h.write_vec2(state.kite_anchor);
        }
    }
    {
        let mut query = world.query_filtered::<(&SimIdentity, &SkirmisherState), ()>();
        let mut entries: Vec<(u32, Option<u32>, u64)> = query
            .iter(world)
            .map(|(id, state)| {
                (
                    id.sim_id.0,
                    state.avoid_target.map(|target| target.0),
                    state.avoid_until_tick,
                )
            })
            .collect();
        entries.sort_unstable_by_key(|entry| entry.0);
        h.write_u8(0xF5);
        h.write_u32(entries.len() as u32);
        for (id, target, until) in entries {
            h.write_u32(id);
            h.write_option_u32(target);
            h.write_u64(until);
        }
    }
    {
        let mut query = world.query_filtered::<(&SimIdentity, &ManualAttackTarget), ()>();
        let mut entries: Vec<(u32, u32)> = query
            .iter(world)
            .map(|(id, manual)| (id.sim_id.0, manual.target.0))
            .collect();
        entries.sort_unstable_by_key(|entry| entry.0);
        h.write_u8(0xF6);
        h.write_u32(entries.len() as u32);
        for (id, target) in entries {
            h.write_u32(id);
            h.write_u32(target);
        }
    }

    // 小队级状态（目标/士气/溃逃/姿态/阵型/手动覆盖/清剿状态）。
    {
        let squads = world.resource::<SimSquads>();
        h.write_u8(0x5A);
        h.write_u32(squads.states.len() as u32);
        for state in &squads.states {
            h.write_u8(state.team.0);
            hash_opt_unit(&mut h, state.target);
            h.write_u64(state.next_refresh);
            h.write_u32(state.leader_dense);
            h.write_u32(state.first_dense);
            h.write_u32(state.member_count);
            h.write_f32(state.morale);
            h.write_bool(state.routing);
            h.write_vec2(state.rout_target);
            h.write_u64(state.rout_next_retarget);
            h.write_u64(state.last_damage_tick);
            h.write_u32(state.calm_ticks);
            h.write_option_vec2(state.order_target);
            h.write_u16(state.flow_slot);
            h.write_vec2(state.order_offset);
            h.write_bool(state.reached_dest);
            h.write_option_vec2(state.cleanup_sweep);
            h.write_bool(state.attack_move);
            h.write_bool(state.manual_control);
            h.write_u8(state.stance.tag());
            h.write_u8(state.order_mode.tag());
            h.write_u8(state.formation.tag());
            hash_opt_unit(&mut h, state.attack_target);
            h.write_f32(state.radius);
        }
    }

    // AI 战役/战斗群状态。
    if let Some(ai) = world.get_resource::<SimAiState>() {
        hash_ai(&mut h, ai);
    }

    // 流场缓存/请求队列状态（槽位就绪情况影响后续移动采样）。
    if let Some(nav) = world.get_resource::<SimNav>() {
        h.write_u8(0xF7);
        h.write_u64(nav.flow_epoch);
        h.write_u32(nav.flows.len() as u32);
        for flow in &nav.flows {
            match flow {
                Some(field) => {
                    h.write_u8(1);
                    let (cx, cz) = field.target_cell();
                    h.write_i32(cx);
                    h.write_i32(cz);
                    h.write_bool(field.is_reachable());
                }
                None => h.write_u8(0),
            }
        }
        h.write_u32(nav.flow_cells.len() as u32);
        for (&(cx, cz), &slot) in &nav.flow_cells {
            h.write_i32(cx);
            h.write_i32(cz);
            h.write_u16(slot);
        }
        h.write_u32(nav.flow_requests.len() as u32);
        for request in &nav.flow_requests {
            h.write_u16(request.slot);
            h.write_i32(request.cell.0);
            h.write_i32(request.cell.1);
            h.write_u64(request.due_tick);
        }
    }

    let hash = h.finish();
    world.resource_mut::<EcsSnapshotBuffer>().state_hash = hash;
    hash
}
