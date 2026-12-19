use super::*;
use crate::projectile::projectile_kind_for;
use crate::util::*;

impl SimWorld {
    pub(crate) fn update_combat(&mut self, terrain: &dyn TerrainQuery, dt: f32) {
        let total = self.units.len();
        for idx in 0..total {
            if !self.units[idx].alive {
                continue;
            }
            // 攻击冷却对全部存活单位按真实 tick dt 递减（不随 LOD 降频），保证攻击频率准确。
            self.units[idx].attack_cooldown = (self.units[idx].attack_cooldown - dt).max(0.0);
            let (
                stance,
                routing,
                order_is_charge,
                team,
                kind,
                stats,
                pos,
                yaw,
                target,
                cooldown,
                charge,
                stagger,
                impact_cooldown,
            ) = {
                let u = &self.units[idx];
                let (stance, routing, order_is_charge) = match u.squad {
                    Some(sid) => self
                        .squads
                        .get(sid.0 as usize)
                        .map(|sq| {
                            (
                                sq.stance,
                                sq.routing,
                                matches!(sq.order, Some(Order::Charge { .. })),
                            )
                        })
                        .unwrap_or((
                            u.stance,
                            false,
                            matches!(u.order, Some(Order::Charge { .. })),
                        )),
                    None => (
                        u.stance,
                        false,
                        matches!(u.order, Some(Order::Charge { .. })),
                    ),
                };
                (
                    stance,
                    routing,
                    order_is_charge,
                    u.team,
                    u.kind,
                    u.stats,
                    u.pos,
                    u.yaw,
                    u.target,
                    u.attack_cooldown,
                    u.charge,
                    u.stagger,
                    u.impact_cooldown,
                )
            };
            if stance == Stance::HoldFire || routing {
                continue;
            }
            let Some(tid) = target else {
                continue;
            };
            if !is_valid_enemy_target(&self.units, team, tid) {
                continue;
            }
            let target_pos = self.units[tid.0 as usize].pos;
            let dx = target_pos.x - pos.x;
            let dz = target_pos.z - pos.z;
            let dist = (dx * dx + dz * dz).sqrt();
            if !dist.is_finite() || dist > stats.attack_range {
                continue;
            }
            // 面向目标（平滑转向）。
            let desired_yaw = if dist > 1e-4 { dx.atan2(dz) } else { yaw };
            self.units[idx].yaw = smooth_yaw(yaw, desired_yaw, TURN_RATE * dt);
            // 地形阻挡检查（近战用低视线高度，禁止隔 1m 实心墙对砍）；
            // 高抛弓手走抛物线越顶弹道，不做直线视线拦截。
            if !stats.high_arc && !attack_line_clear(terrain, &stats, pos, target_pos) {
                continue;
            }
            if cooldown > 0.0 {
                continue;
            }
            let interval = if stats.attack_interval.is_finite() {
                stats.attack_interval.max(0.0)
            } else {
                0.0
            };
            let is_ranged = stats.projectile_speed.is_finite() && stats.projectile_speed > 0.0;
            if !is_ranged {
                // 冲锋压入阶段：高冲锋骑兵或冲锋指令下的近战单位尚未接触目标身体时保持冲势，
                // 先由分离阶段的动量碰撞结算冲撞伤害/击退/减速，再进入常规近战挥砍。
                if stagger < PRESS_STAGGER_LIMIT
                    && impact_cooldown <= 0.0
                    && ((kind == UnitKind::Cavalry && charge.clamp(0.0, 1.0) >= PRESS_CHARGE_MIN)
                        || order_is_charge)
                    && dist > stats.radius + self.units[tid.0 as usize].stats.radius
                {
                    continue;
                }
                // 近战：直接扣血；从目标背后/侧后攻击附加士气打击。
                self.units[idx].attack_cooldown = interval;
                self.units[idx].state = UnitState::Attacking;
                let target_yaw = self.units[tid.0 as usize].yaw;
                let to_attacker = Vec2::new(-dx, -dz);
                let forward = Vec2::new(target_yaw.sin(), target_yaw.cos());
                let len = to_attacker.length();
                if len > 1e-6 && forward.dot(to_attacker / len) < -0.35 {
                    let initial = self.units[tid.0 as usize]
                        .squad
                        .and_then(|sid| self.squads.get(sid.0 as usize))
                        .map(|sq| sq.initial_members)
                        .unwrap_or(8);
                    let scale = 8.0 / initial.max(8) as f32;
                    self.apply_morale_damage_to_unit(tid.0, FLANK_MORALE_DAMAGE * scale);
                }
                let charge_mult = if kind == UnitKind::Cavalry {
                    1.0 + CAVALRY_CHARGE_DAMAGE_BONUS * charge.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let target_kind = self.units[tid.0 as usize].kind;
                let final_damage = effective_damage(
                    kind,
                    target_kind,
                    stats.attack_damage * charge_mult,
                    false,
                );
                self.apply_damage_to_unit(tid.0, final_damage);
                if kind == UnitKind::Cavalry {
                    // 冲锋撞击结算后消耗积累的冲锋值，需要重新加速才能再次获得加成。
                    self.units[idx].charge = 0.0;
                }
            } else {
                let origin = Vec3::new(pos.x, pos.y + EYE_HEIGHT, pos.z);
                let aim = Vec3::new(target_pos.x, target_pos.y + EYE_HEIGHT, target_pos.z);
                let gravity = self.config.gravity * stats.projectile_gravity;
                let velocity = if stats.high_arc {
                    solve_launch_velocity_arc(origin, aim, stats.projectile_speed, gravity, true)
                } else {
                    solve_launch_velocity(origin, aim, stats.projectile_speed, gravity)
                };
                let velocity = {
                    let u = &mut self.units[idx];
                    apply_spread(velocity, stats.spread, &mut u.rng)
                };
                // 发射瞬间记录权威俯仰角（含下射负号），供表现层投影直接使用。
                let shot_pitch = launch_pitch(velocity);
                let owner = UnitId(idx as u32);
                let kind_proj = projectile_kind_for(kind, &stats);
                self.projectiles.push(Projectile {
                    kind: kind_proj,
                    owner,
                    attacker: kind,
                    team,
                    pos: origin,
                    velocity,
                    launch_pitch: shot_pitch,
                    gravity_multiplier: stats.projectile_gravity,
                    damage: stats.attack_damage,
                    splash_radius: stats.splash_radius,
                    age: 0.0,
                    alive: true,
                });
                self.events.push(SimEvent::Shot {
                    owner,
                    launch_pitch: shot_pitch,
                });
                self.units[idx].attack_cooldown = interval;
                self.units[idx].state = UnitState::Attacking;
            }
        }
    }

    /// 对单位所属小队施加士气伤害（无小队/已死亡则忽略）。
    pub(crate) fn apply_morale_damage_to_unit(&mut self, uid: u32, amount: f32) {
        if !amount.is_finite() || amount <= 0.0 {
            return;
        }
        let Some(u) = self.units.get(uid as usize) else {
            return;
        };
        if !u.alive {
            return;
        }
        let Some(sid) = u.squad else {
            return;
        };
        let tick = self.tick_index;
        if let Some(sq) = self.squads.get_mut(sid.0 as usize) {
            sq.morale = (sq.morale - amount).clamp(0.0, 1.0);
            sq.last_damage_tick = sq.last_damage_tick.max(tick);
        }
    }

    /// 仅对敌方单位结算伤害（M1 约定无友军伤害）。
    pub(crate) fn apply_damage_to_unit(&mut self, uid: u32, damage: f32) {
        let idx = uid as usize;
        let Some(u) = self.units.get(idx) else {
            return;
        };
        if !u.alive {
            return;
        }
        if !damage.is_finite() || damage <= 0.0 {
            return;
        }
        let (squad, max_hp) = (u.squad, u.stats.max_hp);
        let tick = self.tick_index;
        if let Some(sid) = squad
            && max_hp.is_finite()
            && max_hp > 0.0
            && let Some(sq) = self.squads.get_mut(sid.0 as usize)
        {
            let ratio = (damage / max_hp).clamp(0.0, 1.0);
            // 受击士气按小队规模归一，避免大队因承受更多次攻击而过早崩溃。
            let hit_loss = 0.08 * ratio / sq.initial_members.max(8) as f32;
            sq.morale = (sq.morale - hit_loss).clamp(0.0, 1.0);
            sq.last_damage_tick = sq.last_damage_tick.max(tick);
        }
        let died = {
            let u = &mut self.units[idx];
            u.hp -= damage;
            if u.hp > 0.0 {
                false
            } else {
                u.hp = 0.0;
                u.alive = false;
                u.state = UnitState::Dead;
                u.target = None;
                true
            }
        };
        if died {
            if let Some(sid) = squad
                && let Some(sq) = self.squads.get_mut(sid.0 as usize)
            {
                // 伤亡士气惩罚：按初始人数分摊（大规模小队按比例损失）。
                let share = 0.5 / sq.initial_members.max(1) as f32;
                sq.morale = (sq.morale - share).clamp(0.0, 1.0);
            }
            let (team, kind, pos) = {
                let u = &self.units[idx];
                (u.team, u.kind, u.pos)
            };
            self.alive_unit_count = self.alive_unit_count.saturating_sub(1);
            if let Some(stats) = self.teams.get_mut(&team) {
                stats.alive = stats.alive.saturating_sub(1);
                stats.casualties += 1;
            }
            self.events.push(SimEvent::UnitDied {
                id: UnitId(uid),
                team,
                kind,
                pos,
            });
        }
    }

    // -----------------------------------------------------------------------
    // 弹丸模拟
    // -----------------------------------------------------------------------
}
