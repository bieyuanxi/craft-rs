use super::*;
use crate::tuning::*;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ProjectileKind {
    Arrow,
    Bullet,
    Cannonball,
    Shell,
    /// 高抛长箭（抛射弓手）。
    LongArrow,
    /// 火油罐（火油投手）：落地生成火场，不走爆炸/开坑分支。
    FirePot,
}

impl ProjectileKind {
    /// 稳定状态哈希/快照 tag。
    #[inline]
    pub fn tag(self) -> u8 {
        match self {
            ProjectileKind::Arrow => 0,
            ProjectileKind::Bullet => 1,
            ProjectileKind::Cannonball => 2,
            ProjectileKind::Shell => 3,
            ProjectileKind::LongArrow => 4,
            ProjectileKind::FirePot => 5,
        }
    }
}

pub(crate) struct Projectile {
    pub(crate) kind: ProjectileKind,
    /// 发射者单位 id（供表现层投影关联瞄准角提示）。
    pub(crate) owner: UnitId,
    /// 发射者兵种（用于远程护甲与克制结算）。
    pub(crate) attacker: UnitKind,
    pub(crate) team: TeamId,
    pub(crate) pos: Vec3,
    pub(crate) velocity: Vec3,
    /// 发射瞬间的权威俯仰角（弧度，向上为正，向下为负），不随飞行中速度变化。
    pub(crate) launch_pitch: f32,
    pub(crate) gravity_multiplier: f32,
    pub(crate) damage: f32,
    pub(crate) splash_radius: f32,
    pub(crate) age: f32,
    pub(crate) alive: bool,
}

/// 一次弹丸命中的结算参数。
#[derive(Copy, Clone)]
pub(crate) struct ImpactSpec {
    pub(crate) pos: Vec3,
    pub(crate) kind: ProjectileKind,
    /// 发射者兵种（用于远程护甲与克制结算）。
    pub(crate) attacker: UnitKind,
    pub(crate) team: TeamId,
    pub(crate) damage: f32,
    pub(crate) splash_radius: f32,
    /// 命中瞬间速度（m/s），供高抛长箭速度伤害系数使用；非 LongArrow 忽略。
    pub(crate) impact_speed: f32,
}

/// 长箭命中速度系数：以发射初速上限 `v_max` 为基准的线性系数并夹在 [0.70, 1.25]，
/// 仅用于 `ProjectileKind::LongArrow`；克制与远程护甲仍由 `effective_damage` 在其后结算。
pub(crate) fn long_arrow_speed_factor(attacker: UnitKind, impact_speed: f32) -> f32 {
    if !impact_speed.is_finite() || impact_speed <= 0.0 {
        return LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN;
    }
    let v_ref = attacker.default_stats().projectile_speed;
    if !v_ref.is_finite() || v_ref <= 0.0 {
        return 1.0;
    }
    (impact_speed / v_ref).clamp(LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN, LONG_ARROW_SPEED_DAMAGE_FACTOR_MAX)
}

pub(crate) fn projectile_kind_for(kind: UnitKind, stats: &UnitStats) -> ProjectileKind {
    if let Some(projectile) = kind.def().projectile_kind {
        return projectile;
    }
    if stats.splash_radius > 0.0 {
        ProjectileKind::Cannonball
    } else {
        ProjectileKind::Bullet
    }
}

impl SimWorld {
    pub(crate) fn rebuild_spatial(&mut self) {
        let Self {
            spatial, units, ..
        } = self;
        spatial.rebuild(units.iter().enumerate().filter_map(|(idx, u)| {
            if u.alive {
                Some((idx as u32, Vec2::new(u.pos.x, u.pos.z)))
            } else {
                None
            }
        }));
    }

    pub(crate) fn update_projectiles(&mut self, terrain: &dyn TerrainQuery, dt: f32, scratch: &mut Vec<u32>) {
        if self.projectiles.is_empty() {
            return;
        }
        let mut projectiles = std::mem::take(&mut self.projectiles);
        let gravity = self.config.gravity;
        let max_time = self.config.max_projectile_time;
        for proj in projectiles.iter_mut() {
            if !proj.alive {
                continue;
            }
            proj.age += dt;
            if proj.age > max_time {
                proj.alive = false;
                continue;
            }
            let raw_g = gravity * proj.gravity_multiplier;
            let g = if raw_g.is_finite() { raw_g } else { 0.0 };
            let speed = proj.velocity.length();
            if !speed.is_finite() {
                proj.alive = false;
                continue;
            }
            let total_step = speed * dt;
            let sub_count = if total_step.is_finite() && total_step > 0.0 {
                ((total_step / MAX_SUBSTEP_DIST).ceil() as i64).clamp(1, MAX_SUBSTEPS as i64)
                    as usize
            } else {
                1
            };
            let sub_dt = dt / sub_count as f32;
            let mut resolved = false;
            for _ in 0..sub_count {
                let prev = proj.pos;
                let mut vel = proj.velocity;
                vel.y -= g * sub_dt;
                let next = prev + vel * sub_dt;
                proj.velocity = vel;
                if !prev.is_finite() || !next.is_finite() {
                    proj.alive = false;
                    resolved = true;
                    break;
                }
                let impact_speed = vel.length();
                let delta = next - prev;
                let len = delta.length();
                // 地形扫掠：对每个子步线段做 raycast，防高速穿透。
                if len > 1e-6 {
                    let dir = delta / len;
                    if let Some(hit) = terrain.raycast(prev, dir, len)
                        && hit.distance >= -1e-4
                        && hit.distance <= len + 1e-4
                        && hit.point.is_finite()
                    {
                        let impact = ImpactSpec {
                            pos: hit.point,
                            kind: proj.kind,
                            attacker: proj.attacker,
                            team: proj.team,
                            damage: proj.damage,
                            splash_radius: proj.splash_radius,
                            impact_speed,
                        };
                        self.handle_impact(impact, None, scratch);
                        proj.alive = false;
                        resolved = true;
                        break;
                    }
                }
                // 单位命中：取线段上最近命中。
                if let Some((hit_uid, hit_pos)) =
                    self.find_projectile_unit_hit(prev, next, proj.team, scratch)
                {
                    let impact = ImpactSpec {
                        pos: hit_pos,
                        kind: proj.kind,
                        attacker: proj.attacker,
                        team: proj.team,
                        damage: proj.damage,
                        splash_radius: proj.splash_radius,
                        impact_speed,
                    };
                    self.handle_impact(impact, Some(hit_uid), scratch);
                    proj.alive = false;
                    resolved = true;
                    break;
                }
                proj.pos = next;
            }
            if !resolved && proj.alive && self.projectile_out_of_bounds(proj.pos) {
                proj.alive = false;
            }
        }
        projectiles.retain(|p| p.alive);
        self.projectiles = projectiles;
    }

    /// 查询弹丸子步线段附近单位并返回最近命中 (UnitId.0, 命中点)。
    pub(crate) fn find_projectile_unit_hit(
        &self,
        prev: Vec3,
        next: Vec3,
        team: TeamId,
        scratch: &mut Vec<u32>,
    ) -> Option<(u32, Vec3)> {
        let p0 = Vec2::new(prev.x, prev.z);
        let p1 = Vec2::new(next.x, next.z);
        if !p0.is_finite() || !p1.is_finite() || !prev.y.is_finite() || !next.y.is_finite() {
            return None;
        }
        let min = Vec2::new(
            p0.x.min(p1.x) - HIT_QUERY_MARGIN,
            p0.y.min(p1.y) - HIT_QUERY_MARGIN,
        );
        let max = Vec2::new(
            p0.x.max(p1.x) + HIT_QUERY_MARGIN,
            p0.y.max(p1.y) + HIT_QUERY_MARGIN,
        );
        self.query_units_aabb(min, max, scratch);
        let seg = p1 - p0;
        let seg_len2 = seg.length_squared();
        let mut best: Option<(u32, f32)> = None;
        for &uid in scratch.iter() {
            let Some(u) = self.units.get(uid as usize) else {
                continue;
            };
            if !u.alive || u.team == team {
                continue;
            }
            let center = Vec2::new(u.pos.x, u.pos.z);
            let r = u.stats().radius.max(0.0);
            let t = if seg_len2 > 1e-12 {
                let f = p0 - center;
                let b = 2.0 * f.dot(seg);
                let c = f.length_squared() - r * r;
                if c <= 0.0 {
                    0.0
                } else {
                    let disc = b * b - 4.0 * seg_len2 * c;
                    if disc < 0.0 {
                        continue;
                    }
                    let sq = disc.sqrt();
                    let t0 = (-b - sq) / (2.0 * seg_len2);
                    let t1 = (-b + sq) / (2.0 * seg_len2);
                    if (0.0..=1.0).contains(&t0) {
                        t0
                    } else if (0.0..=1.0).contains(&t1) {
                        t1
                    } else {
                        continue;
                    }
                }
            } else if (p0 - center).length_squared() <= r * r {
                0.0
            } else {
                continue;
            };
            let y = prev.y + (next.y - prev.y) * t;
            let base = u.pos.y;
            if !y.is_finite() || y < base - 0.05 || y > base + UNIT_HIT_HEIGHT {
                continue;
            }
            match best {
                Some((_, bt)) if bt <= t => {}
                _ => best = Some((uid, t)),
            }
        }
        best.map(|(uid, t)| (uid, prev.lerp(next, t)))
    }

    pub(crate) fn handle_impact(&mut self, impact: ImpactSpec, hit_unit: Option<u32>, scratch: &mut Vec<u32>) {
        self.events.push(SimEvent::Impact {
            pos: impact.pos,
            kind: impact.kind,
        });
        if impact.kind == ProjectileKind::FirePot {
            self.handle_fire_pot_impact(impact, hit_unit, scratch);
            return;
        }
        if impact.splash_radius.is_finite() && impact.splash_radius > 0.0 {
            self.events.push(SimEvent::Explosion {
                pos: impact.pos,
                radius: impact.splash_radius,
            });
            self.apply_splash_damage(impact, scratch);
        } else if let Some(uid) = hit_unit
            && let Some(target_kind) = self.units.get(uid as usize).map(|u| u.kind)
        {
            let raw_damage = if impact.kind == ProjectileKind::LongArrow {
                impact.damage
                    * long_arrow_speed_factor(impact.attacker, impact.impact_speed)
            } else {
                impact.damage
            };
            let final_damage =
                effective_damage(impact.attacker, target_kind, raw_damage, true);
            self.apply_damage_to_unit(uid, final_damage);
        }
    }

    pub(crate) fn apply_splash_damage(&mut self, impact: ImpactSpec, scratch: &mut Vec<u32>) {
        if !impact.pos.is_finite() || !impact.damage.is_finite() || impact.splash_radius < 0.0 {
            return;
        }
        let center = Vec2::new(impact.pos.x, impact.pos.z);
        let radius = impact.splash_radius;
        let shock_radius = (radius * 1.8).max(radius);
        self.query_units_radius(center, shock_radius, scratch);
        let radius2 = radius * radius;
        let shock2 = shock_radius * shock_radius;
        let tick = self.tick_index;
        let mut shocked_squads: Vec<SquadId> = Vec::new();
        for &uid in scratch.iter() {
            let Some(u) = self.units.get(uid as usize) else {
                continue;
            };
            if !u.alive || u.team == impact.team {
                continue;
            }
            let dx = u.pos.x - center.x;
            let dz = u.pos.z - center.y;
            let d2 = dx * dx + dz * dz;
            if d2 > shock2 + 1e-4 {
                continue;
            }
            // 高度差约束同时作用于伤害与士气冲击，避免爆炸跨高台/深坑影响不同高度单位。
            let base = u.pos.y;
            let top = base + UNIT_HIT_HEIGHT;
            let vertical_gap = if impact.pos.y < base {
                base - impact.pos.y
            } else if impact.pos.y > top {
                impact.pos.y - top
            } else {
                0.0
            };
            if vertical_gap > SPLASH_VERTICAL_TOLERANCE {
                continue;
            }
            let squad = u.squad;
            let target_kind = u.kind;
            if d2 <= radius2 + 1e-4 {
                let final_damage =
                    effective_damage(impact.attacker, target_kind, impact.damage, true);
                self.apply_damage_to_unit(uid, final_damage);
            }
            if d2 <= shock2
                && let Some(sid) = squad
                && !shocked_squads.contains(&sid)
            {
                // 炮兵威慑按小队去重：同一小队多个成员处于冲击圈只扣一次士气。
                shocked_squads.push(sid);
            }
        }
        for sid in shocked_squads {
            if let Some(sq) = self.squads.get_mut(sid.0 as usize) {
                sq.morale = (sq.morale - ARTILLERY_MORALE_SHOCK).clamp(0.0, 1.0);
                sq.last_damage_tick = sq.last_damage_tick.max(tick);
            }
        }
    }

    pub(crate) fn projectile_out_of_bounds(&self, pos: Vec3) -> bool {
        if !pos.is_finite() {
            return true;
        }
        if pos.y < -64.0 {
            return true;
        }
        let w = self.nav_grid.width();
        let d = self.nav_grid.depth();
        let cell = self.nav_grid.cell_size();
        if w == 0 || d == 0 || !cell.is_finite() || cell <= 0.0 {
            return false;
        }
        let origin = self.nav_grid.origin();
        let margin = 32.0;
        let max_x = origin.x + w as f32 * cell + margin;
        let max_z = origin.y + d as f32 * cell + margin;
        pos.x < origin.x - margin || pos.x > max_x || pos.z < origin.y - margin || pos.z > max_z
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::Vec2;
    use craft_nav::NavGrid;

    fn flat_nav() -> NavGrid {
        NavGrid::from_surface_heights(16, 16, 1.0, Vec2::ZERO, 1.0, vec![Some(0.0); 16 * 16])
    }

    #[test]
    fn long_arrow_speed_factor_is_clamped_and_monotonic() {
        let factor = |v: f32| long_arrow_speed_factor(UnitKind::HighArcArcher, v);
        assert_eq!(factor(0.0), LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN);
        assert_eq!(factor(10.0), LONG_ARROW_SPEED_DAMAGE_FACTOR_MIN);
        assert!((factor(28.0) - 1.0).abs() < 1e-4);
        assert_eq!(factor(100.0), LONG_ARROW_SPEED_DAMAGE_FACTOR_MAX);
        assert!(factor(21.0) < factor(24.5));
        assert!(factor(24.5) < factor(28.0));
    }

    #[test]
    fn long_arrow_impact_applies_speed_before_counter_and_armor() {
        let expected_loss = |impact_speed: f32| -> f32 {
            let raw = 15.0 * long_arrow_speed_factor(UnitKind::HighArcArcher, impact_speed);
            effective_damage(UnitKind::HighArcArcher, UnitKind::Spearman, raw, true)
        };
        for impact_speed in [18.0, 28.0, 36.0] {
            let mut w = SimWorld::new(flat_nav(), SimConfig::default());
            let tgt = w.spawn_unit(UnitKind::Spearman, TeamId(1), Vec2::new(5.0, 5.0));
            let hp_before = w.units[tgt.0 as usize].hp;
            let spec = ImpactSpec {
                pos: w.units[tgt.0 as usize].pos,
                kind: ProjectileKind::LongArrow,
                attacker: UnitKind::HighArcArcher,
                team: TeamId(0),
                damage: 15.0,
                splash_radius: 0.0,
                impact_speed,
            };
            let mut scratch = Vec::new();
            w.handle_impact(spec, Some(tgt.0), &mut scratch);
            let lost = hp_before - w.units[tgt.0 as usize].hp;
            let expected = expected_loss(impact_speed);
            assert!(
                (lost - expected).abs() < 1e-4,
                "impact_speed={impact_speed}: lost={lost}, expected={expected}"
            );
        }
        assert!(expected_loss(18.0) < expected_loss(28.0));
        assert!(expected_loss(18.0) > 0.0);
    }
}
