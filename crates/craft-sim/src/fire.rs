//! 火油罐落点火场与持续灼烧（#43）：整数 tick 计时，独立于地形/导航破坏。

use craft_core::{Vec2, Vec3};

use crate::SimWorld;
use crate::capability::BurningState;
use crate::projectile::ImpactSpec;
use crate::tuning::*;
use crate::{SimEvent, TeamId, UnitKind, effective_damage};

#[derive(Debug)]
pub(crate) struct FirePatch {
    pub(crate) pos: Vec3,
    pub(crate) radius: f32,
    pub(crate) remaining_ticks: u32,
    pub(crate) refresh_countdown: u32,
    pub(crate) owner_team: TeamId,
    pub(crate) attacker: UnitKind,
    pub(crate) seed: u32,
}

fn seconds_to_ticks(seconds: f32, hz: u32) -> u32 {
    (seconds * hz.max(1) as f32).round().max(1.0) as u32
}

fn is_mounted_fire_kind(kind: UnitKind) -> bool {
    matches!(kind, UnitKind::Cavalry | UnitKind::HorseArcher)
}

impl SimWorld {
    pub(crate) fn fire_burn_linger_ticks(&self) -> u32 {
        seconds_to_ticks(FIRE_BURN_LINGER_SECONDS, self.config.tick_hz.max(1))
    }

    /// 火油罐落地：初始 1.5m 爆燃（不走爆炸/开坑），随后生成 2.8m 火场。
    pub(crate) fn handle_fire_pot_impact(
        &mut self,
        impact: ImpactSpec,
        hit_unit: Option<u32>,
        scratch: &mut Vec<u32>,
    ) {
        let pos = match hit_unit {
            Some(uid) => match self.units.get(uid as usize) {
                Some(u) if u.alive => self.hot_units.pos[uid as usize],
                _ => impact.pos,
            },
            None => impact.pos,
        };
        if !pos.is_finite() {
            return;
        }
        // 初始爆燃：1.5m 内按敌方/友伤规则结算 6 点远程伤害。
        let center = Vec2::new(pos.x, pos.z);
        self.query_units_radius(center, FIRE_IMPACT_RADIUS, scratch);
        let mut targets: Vec<u32> = Vec::new();
        for &uid in scratch.iter() {
            let Some(u) = self.units.get(uid as usize) else {
                continue;
            };
            if !u.alive {
                continue;
            }
            if !self.config.fire_friendly_fire && u.team == impact.team {
                continue;
            }
            let upos = self.hot_units.pos[uid as usize];
            let dx = upos.x - pos.x;
            let dz = upos.z - pos.z;
            if dx * dx + dz * dz > FIRE_IMPACT_RADIUS * FIRE_IMPACT_RADIUS + 1e-4 {
                continue;
            }
            if (upos.y - pos.y).abs() > FIRE_VERTICAL_TOLERANCE {
                continue;
            }
            targets.push(uid);
        }
        let base_damage = if impact.damage.is_finite() && impact.damage >= 0.0 {
            impact.damage
        } else {
            FIRE_IMPACT_DAMAGE
        };
        for uid in targets {
            let Some(kind) = self.units.get(uid as usize).map(|u| u.kind) else {
                continue;
            };
            let damage = effective_damage(impact.attacker, kind, base_damage, true);
            self.apply_damage_to_unit(uid, damage);
        }

        // 火场上限：超限丢弃新火场但仍已结算初始爆燃（不淘汰旧火场）。
        if self.fire_patches.len() >= self.config.max_fire_patches {
            return;
        }
        let hz = self.config.tick_hz.max(1);
        let seed = self.fire_patch_seq;
        self.fire_patch_seq = self.fire_patch_seq.wrapping_add(1);
        self.fire_patches.push(FirePatch {
            pos,
            radius: FIRE_PATCH_RADIUS,
            remaining_ticks: seconds_to_ticks(FIRE_PATCH_SECONDS, hz),
            refresh_countdown: 0,
            owner_team: impact.team,
            attacker: impact.attacker,
            seed,
        });
        self.events.push(SimEvent::FireIgnited {
            pos,
            radius: FIRE_PATCH_RADIUS,
        });
    }

    /// 推进火场生命周期（每 0.125s 刷新范围内灼烧计时）并结算所有灼烧单位的固定 0.5s 跳伤。
    /// 按真实 tick 推进，不受模拟 LOD 降频影响。
    pub(crate) fn update_fire(&mut self, scratch: &mut Vec<u32>) {
        if self.fire_patches.is_empty() && self.burning_units.is_empty() {
            return;
        }
        let hz = self.config.tick_hz.max(1);
        let refresh_interval = seconds_to_ticks(FIRE_PATCH_REFRESH_SECONDS, hz);
        let linger_ticks = seconds_to_ticks(FIRE_BURN_LINGER_SECONDS, hz);
        let burn_interval = seconds_to_ticks(FIRE_BURN_TICK_SECONDS, hz);

        let need_query = self
            .fire_patches
            .iter()
            .any(|p| p.remaining_ticks > 0 && p.refresh_countdown == 0);
        if need_query {
            self.rebuild_spatial();
        }
        let mut targets: Vec<u32> = Vec::new();
        let patch_count = self.fire_patches.len();
        for pi in 0..patch_count {
            let (pos, radius, owner_team, attacker, do_refresh) = {
                let p = &self.fire_patches[pi];
                if p.remaining_ticks == 0 {
                    continue;
                }
                (
                    p.pos,
                    p.radius,
                    p.owner_team,
                    p.attacker,
                    p.refresh_countdown == 0,
                )
            };
            if do_refresh {
                targets.clear();
                self.query_units_radius(Vec2::new(pos.x, pos.z), radius, scratch);
                let radius2 = radius * radius;
                for &uid in scratch.iter() {
                    let Some(u) = self.units.get(uid as usize) else {
                        continue;
                    };
                    if !u.alive {
                        continue;
                    }
                    if !self.config.fire_friendly_fire && u.team == owner_team {
                        continue;
                    }
                    let upos = self.hot_units.pos[uid as usize];
                    let dx = upos.x - pos.x;
                    let dz = upos.z - pos.z;
                    if dx * dx + dz * dz > radius2 + 1e-4 {
                        continue;
                    }
                    if (upos.y - pos.y).abs() > FIRE_VERTICAL_TOLERANCE {
                        continue;
                    }
                    targets.push(uid);
                }
                for uid in targets.drain(..) {
                    self.ignite_unit(uid, linger_ticks, attacker);
                }
                self.fire_patches[pi].refresh_countdown = refresh_interval;
            }
            let p = &mut self.fire_patches[pi];
            p.refresh_countdown = p.refresh_countdown.saturating_sub(1);
            p.remaining_ticks = p.remaining_ticks.saturating_sub(1);
        }
        self.fire_patches.retain(|p| p.remaining_ticks > 0);

        // 灼烧结算：按 UnitId 升序的 burning_units 列表逐 tick 推进。
        let mut i = 0usize;
        while i < self.burning_units.len() {
            let uid = self.burning_units[i];
            let Some(unit_info) = self
                .units
                .get(uid as usize)
                .map(|u| (u.kind, u.alive))
            else {
                self.burning_states.remove(&uid);
                self.burning_units.remove(i);
                continue;
            };
            let (kind, alive) = unit_info;
            let Some(state) = self.burning_states.get(&uid).copied() else {
                self.burning_units.remove(i);
                continue;
            };
            if !alive || state.ticks_remaining == 0 {
                self.burning_states.remove(&uid);
                self.burning_units.remove(i);
                continue;
            }
            let should_damage = state.tick_timer == 0;
            let attacker = state.attacker;
            if should_damage {
                let damage = effective_damage(attacker, kind, FIRE_BURN_DAMAGE, true);
                self.apply_damage_to_unit(uid, damage);
                if self.units.get(uid as usize).is_some_and(|u| u.alive) {
                    let mult = if is_mounted_fire_kind(kind) {
                        MOUNTED_FIRE_MORALE_MULT
                    } else {
                        1.0
                    };
                    self.apply_morale_damage_to_unit(uid, FIRE_BURN_MORALE * mult);
                }
            }
            let still_burning = if !self.units.get(uid as usize).is_some_and(|u| u.alive) {
                false
            } else if let Some(s) = self.burning_states.get_mut(&uid) {
                if should_damage {
                    s.tick_timer = burn_interval;
                }
                s.tick_timer = s.tick_timer.saturating_sub(1);
                s.ticks_remaining = s.ticks_remaining.saturating_sub(1);
                if s.ticks_remaining == 0 {
                    s.tick_timer = 0;
                    false
                } else {
                    true
                }
            } else {
                false
            };
            if still_burning {
                i += 1;
            } else {
                self.burning_states.remove(&uid);
                self.burning_units.remove(i);
            }
        }
    }

    fn ignite_unit(&mut self, uid: u32, linger_ticks: u32, attacker: UnitKind) {
        if !self.units.get(uid as usize).is_some_and(|u| u.alive) {
            return;
        }
        let was_burning = self
            .burning_states
            .get(&uid)
            .is_some_and(|s| s.ticks_remaining > 0);
        if was_burning {
            if let Some(s) = self.burning_states.get_mut(&uid) {
                s.ticks_remaining = linger_ticks;
            }
        } else {
            self.burning_states.insert(
                uid,
                BurningState {
                    ticks_remaining: linger_ticks,
                    tick_timer: 0,
                    attacker,
                },
            );
            match self.burning_units.binary_search(&uid) {
                Ok(_) => {}
                Err(pos) => self.burning_units.insert(pos, uid),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Formation, ProjectileKind, SimConfig, UnitKind, effective_damage, projectile::ImpactSpec,
    };
    use craft_nav::NavGrid;

    fn test_world(config: SimConfig) -> SimWorld {
        let grid =
            NavGrid::from_surface_heights(64, 64, 1.0, Vec2::ZERO, 1.0, vec![Some(0.0); 64 * 64]);
        SimWorld::new(grid, config)
    }

    fn impact_at(pos: Vec3, team: TeamId) -> ImpactSpec {
        ImpactSpec {
            pos,
            kind: ProjectileKind::FirePot,
            attacker: UnitKind::FirePotThrower,
            team,
            damage: 6.0,
            splash_radius: 0.0,
            impact_speed: 18.0,
        }
    }

    fn snap_hp(w: &SimWorld, uid: u32) -> f32 {
        let mut snaps = Vec::new();
        w.units_snapshot(&mut snaps);
        snaps.iter().find(|s| s.id.0 == uid).unwrap().hp_ratio
    }

    #[test]
    fn fire_patch_full_stay_is_eleven_ticks_and_lod_independent() {
        let mut w = test_world(SimConfig::default());
        let uid = w
            .spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 10.0))
            .0;
        // 模拟 LOD2（步长 4），灼烧仍须按真实 tick 推进。
        w.units[uid as usize].lod_stride = 4;
        w.rebuild_spatial();
        let mut scratch = Vec::new();
        let pos = w.hot_units.pos[uid as usize];
        w.handle_fire_pot_impact(impact_at(pos, TeamId(0)), Some(uid), &mut scratch);
        assert_eq!(w.fire_patch_count(), 1);
        w.update_fire(&mut scratch);
        let eff =
            |raw: f32| effective_damage(UnitKind::FirePotThrower, UnitKind::Swordsman, raw, true);
        let hp_after_ignite = w.units[uid as usize].hp;
        assert!(
            ((100.0 - eff(6.0) - eff(4.0)) - hp_after_ignite).abs() < 0.05,
            "落点爆燃 6 + 首跳灼烧 4 应立即结算: hp={hp_after_ignite}"
        );
        let mut burn_hits = 1u32;
        let mut last_hp = hp_after_ignite;
        for _ in 0..220 {
            w.update_fire(&mut scratch);
            let hp = w.units[uid as usize].hp;
            if hp < last_hp - 1e-4 {
                burn_hits += 1;
                last_hp = hp;
            }
        }
        assert_eq!(burn_hits, 11, "站满 4s 火场 + 1.5s 余烬应结算 11 跳灼烧");
        assert!(
            ((100.0 - eff(6.0) - 11.0 * eff(4.0)) - last_hp).abs() < 0.05,
            "完整灼烧总伤害应匹配 11 跳: hp={last_hp}"
        );
        assert_eq!(w.fire_patch_count(), 0, "火场 4s 后应过期");
        let mut snaps = Vec::new();
        w.units_snapshot(&mut snaps);
        let s = snaps.iter().find(|s| s.id.0 == uid).unwrap();
        assert_eq!(s.burn_ratio, 0.0, "灼烧结束后 burn_ratio 应归零");
    }

    #[test]
    fn overlapping_patches_refresh_single_burn_timer() {
        let run = |two_patches: bool| -> (f32, f32) {
            let mut w = test_world(SimConfig::default());
            let uid = w
                .spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 10.0))
                .0;
            w.rebuild_spatial();
            let mut scratch = Vec::new();
            let pos = w.hot_units.pos[uid as usize];
            w.handle_fire_pot_impact(impact_at(pos, TeamId(0)), Some(uid), &mut scratch);
            if two_patches {
                w.handle_fire_pot_impact(impact_at(pos, TeamId(0)), Some(uid), &mut scratch);
            }
            let hp_before = w.units[uid as usize].hp;
            for _ in 0..200 {
                w.update_fire(&mut scratch);
            }
            let hp_after = w.units[uid as usize].hp;
            let burn_ratio_start = {
                // 重叠火场不叠加灼烧频率：同一单位只保留一个灼烧计时器。
                w.rebuild_spatial();
                w.handle_fire_pot_impact(impact_at(pos, TeamId(0)), Some(uid), &mut scratch);
                w.update_fire(&mut scratch);
                let mut snaps = Vec::new();
                w.units_snapshot(&mut snaps);
                snaps.iter().find(|s| s.id.0 == uid).unwrap().burn_ratio
            };
            (hp_before - hp_after, burn_ratio_start)
        };
        let (single_burn, single_ratio) = run(false);
        let (double_burn, double_ratio) = run(true);
        assert!(
            (single_burn - double_burn).abs() < 0.05,
            "重叠火场不应叠加灼烧跳伤: single={single_burn}, double={double_burn}"
        );
        assert!((single_ratio - double_ratio).abs() < 1e-4);
        assert!(single_burn > 30.0);
    }

    #[test]
    fn friendly_fire_switch_and_cavalry_fire_morale() {
        let run_friendly = |friendly: bool| -> f32 {
            let w_cfg = SimConfig {
                fire_friendly_fire: friendly,
                ..SimConfig::default()
            };
            let mut w = test_world(w_cfg);
            let friend = w
                .spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(10.0, 10.0))
                .0;
            let _thrower = w
                .spawn_unit(UnitKind::FirePotThrower, TeamId(0), Vec2::new(14.0, 10.0))
                .0;
            w.rebuild_spatial();
            let mut scratch = Vec::new();
            let pos = Vec3::new(10.0, 0.0, 10.0);
            w.handle_fire_pot_impact(impact_at(pos, TeamId(0)), None, &mut scratch);
            for _ in 0..24 {
                w.update_fire(&mut scratch);
            }
            snap_hp(&w, friend)
        };
        assert_eq!(run_friendly(false), 1.0, "默认友伤关闭时火焰不伤友军");
        let friend_hp = run_friendly(true);
        assert!(friend_hp < 0.9, "友伤开启时友军应被点燃受伤: {friend_hp}");
        let self_hp = {
            let w_cfg = SimConfig {
                fire_friendly_fire: true,
                ..SimConfig::default()
            };
            let mut w = test_world(w_cfg);
            let thrower = w
                .spawn_unit(UnitKind::FirePotThrower, TeamId(0), Vec2::new(10.0, 10.0))
                .0;
            w.rebuild_spatial();
            let mut scratch = Vec::new();
            w.handle_fire_pot_impact(
                impact_at(Vec3::new(10.0, 0.0, 10.0), TeamId(0)),
                None,
                &mut scratch,
            );
            for _ in 0..24 {
                w.update_fire(&mut scratch);
            }
            snap_hp(&w, thrower)
        };
        assert!(
            self_hp < 0.9,
            "友伤开启时释放者自身站火场也会受伤: {self_hp}"
        );

        // 骑兵惧火：仅士气伤害 ×1.5，不改灼烧伤害。
        let mut w = test_world(SimConfig::default());
        let sid = w.spawn_squad(
            UnitKind::Cavalry,
            TeamId(1),
            Vec2::new(12.0, 10.0),
            1,
            Formation::Line,
        );
        let uid = w.squad_members(sid)[0].0;
        w.hot_units.pos[uid as usize] = Vec3::new(12.0, 0.0, 10.0);
        w.rebuild_spatial();
        let mut scratch = Vec::new();
        // 爆心 (10,10)，骑兵距 2.0m：不吃 1.5m 爆燃，仅进入 2.8m 火场灼烧。
        w.handle_fire_pot_impact(
            impact_at(Vec3::new(10.0, 0.0, 10.0), TeamId(0)),
            None,
            &mut scratch,
        );
        w.update_fire(&mut scratch);
        let stats = UnitKind::Cavalry.default_stats();
        let dmg = effective_damage(
            UnitKind::FirePotThrower,
            UnitKind::Cavalry,
            FIRE_BURN_DAMAGE,
            true,
        );
        let hit_loss = 0.08 * (dmg / stats.max_hp).clamp(0.0, 1.0) / 8.0;
        let expected = 1.0 - (hit_loss + FIRE_BURN_MORALE * MOUNTED_FIRE_MORALE_MULT);
        let morale = w.squads[sid.0 as usize].morale;
        assert!(
            (morale - expected).abs() < 1e-4,
            "骑兵灼烧士气伤害应为普通 ×1.5: morale={morale}, expected={expected}"
        );
    }

    #[test]
    fn fire_patch_cap_discards_new_patch_but_keeps_initial_impact_damage() {
        let w_cfg = SimConfig {
            max_fire_patches: 1,
            ..SimConfig::default()
        };
        let mut w = test_world(w_cfg);
        let first = w
            .spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 10.0))
            .0;
        let second = w
            .spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 10.0))
            .0;
        w.rebuild_spatial();
        let mut scratch = Vec::new();
        w.handle_fire_pot_impact(
            impact_at(Vec3::new(10.0, 0.0, 10.0), TeamId(0)),
            None,
            &mut scratch,
        );
        w.update_fire(&mut scratch);
        let mut events = Vec::new();
        w.drain_events(&mut events);
        w.handle_fire_pot_impact(
            impact_at(Vec3::new(20.0, 0.0, 10.0), TeamId(0)),
            None,
            &mut scratch,
        );
        w.drain_events(&mut events);
        assert_eq!(w.fire_patch_count(), 1, "超限应丢弃新火场");
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, SimEvent::FireIgnited { .. }))
                .count(),
            0,
            "丢弃新火场时不发 FireIgnited"
        );
        let eff6 = effective_damage(UnitKind::FirePotThrower, UnitKind::Swordsman, 6.0, true);
        assert!(
            ((100.0 - eff6) - w.units[second as usize].hp).abs() < 0.05,
            "即使丢弃新火场，初始 1.5m 爆燃仍须结算"
        );
        assert!(w.units[first as usize].hp < 100.0);
        let _ = snap_hp(&w, first);
    }

    #[test]
    fn leaving_patch_lingers_about_one_and_half_seconds() {
        let mut w = test_world(SimConfig::default());
        let uid = w
            .spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 10.0))
            .0;
        w.rebuild_spatial();
        let mut scratch = Vec::new();
        let pos = w.hot_units.pos[uid as usize];
        w.handle_fire_pot_impact(impact_at(pos, TeamId(0)), Some(uid), &mut scratch);
        for _ in 0..8 {
            w.update_fire(&mut scratch);
        }
        // 离开火场并持续观察：余烬应继续 1.5s 内跳伤后停止。
        w.hot_units.pos[uid as usize] = Vec3::new(30.0, 0.0, 10.0);
        let hp_leave = w.units[uid as usize].hp;
        let mut hits_after_leave = 0u32;
        let mut last_hp = hp_leave;
        for _ in 0..120 {
            w.update_fire(&mut scratch);
            let hp = w.units[uid as usize].hp;
            if hp < last_hp - 1e-4 {
                hits_after_leave += 1;
                last_hp = hp;
            }
        }
        assert!(
            (1..=3).contains(&hits_after_leave),
            "离开火场后 1.5s 余烬应约 1–3 跳: {hits_after_leave}"
        );
        assert!(
            last_hp
                > 100.0
                    - effective_damage(UnitKind::FirePotThrower, UnitKind::Swordsman, 50.0, true)
        );
    }

    #[test]
    fn burning_state_is_sparse_for_regular_units() {
        let mut w = test_world(SimConfig::default());
        let uid = w
            .spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(10.0, 10.0))
            .0;
        assert!(
            w.rose_states.is_empty()
                && w.horse_archer_states.is_empty()
                && w.avoid_targets.is_empty()
                && w.burning_states.is_empty(),
            "普通单位生成时不应占用任何能力稀疏表"
        );
        w.ignite_unit(uid, 10, UnitKind::FirePotThrower);
        assert!(w.burning_states.contains_key(&uid));
        assert!(
            w.rose_states.is_empty() && w.horse_archer_states.is_empty() && w.avoid_targets.is_empty(),
            "普通单位被灼烧不应连带分配玫瑰/骑射/避让状态"
        );
        let mut snaps = Vec::new();
        w.units_snapshot(&mut snaps);
        let snap = snaps.iter().find(|s| s.id.0 == uid).expect("单位快照");
        assert!(snap.burn_ratio > 0.0, "灼烧中的普通单位应输出 burn_ratio");
    }

    #[test]
    fn fire_state_is_deterministic_between_worlds() {
        type FireRunState = (Vec<crate::FirePatchSnapshot>, Vec<(f32, f32, f32, f32)>);
        let run = || -> FireRunState {
            let mut w = SimWorld::with_seed(
                NavGrid::from_surface_heights(
                    64,
                    64,
                    1.0,
                    Vec2::ZERO,
                    1.0,
                    vec![Some(0.0); 64 * 64],
                ),
                SimConfig::default(),
                4242,
            );
            let grid = NavGrid::from_surface_heights(
                64,
                64,
                1.0,
                Vec2::ZERO,
                1.0,
                vec![Some(0.0); 64 * 64],
            );
            let thrower = w.spawn_squad(
                UnitKind::FirePotThrower,
                TeamId(0),
                Vec2::new(20.0, 20.0),
                4,
                Formation::Line,
            );
            let enemy = w.spawn_squad(
                UnitKind::Swordsman,
                TeamId(1),
                Vec2::new(20.0, 37.0),
                12,
                Formation::Square,
            );
            w.issue_squad_order(thrower, crate::Order::Hold);
            w.issue_squad_order(
                enemy,
                crate::Order::AttackMove {
                    target: Vec2::new(20.0, 25.0),
                },
            );
            let terrain = FlatTerrain;
            for _ in 0..300 {
                w.tick(&terrain);
            }
            let mut patches = Vec::new();
            w.fire_patches_snapshot(&mut patches);
            let mut snaps = Vec::new();
            w.units_snapshot(&mut snaps);
            let states = snaps
                .iter()
                .map(|s| (s.id.0 as f32, s.hp_ratio, s.burn_ratio, s.pos.x + s.pos.z))
                .collect();
            let _ = grid;
            (patches, states)
        };
        let (pa, sa) = run();
        let (pb, sb) = run();
        assert_eq!(pa, pb, "相同种子火场快照应一致");
        assert!(
            !pa.is_empty() || sa.iter().any(|s| s.2 > 0.0),
            "场景应产生火场或灼烧"
        );
        assert_eq!(sa, sb, "相同种子单位状态应一致");
    }

    struct FlatTerrain;
    impl craft_core::TerrainQuery for FlatTerrain {
        fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
            y < 0
        }
        fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
            Some(0.0)
        }
        fn raycast(
            &self,
            origin: Vec3,
            dir: Vec3,
            max_distance: f32,
        ) -> Option<craft_core::RayHit> {
            let len = dir.length();
            if len < 1e-6 || origin.y <= 0.0 {
                return None;
            }
            let d = dir / len;
            if d.y >= 0.0 {
                return None;
            }
            let t = -origin.y / d.y;
            if t <= max_distance {
                Some(craft_core::RayHit {
                    distance: t,
                    point: origin + d * t,
                    normal: Vec3::Y,
                    block: 1,
                })
            } else {
                None
            }
        }
    }
}
