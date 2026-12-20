use super::*;
use crate::projectile::projectile_kind_for;
use crate::util::*;

impl SimWorld {
    pub(crate) fn update_combat(
        &mut self,
        terrain: &dyn TerrainQuery,
        dt: f32,
        scratch: &mut Vec<u32>,
    ) {
        let total = self.units.len();
        for idx in 0..total {
            if !self.units[idx].alive {
                continue;
            }
            // 攻击冷却对全部存活单位按真实 tick dt 递减（不随 LOD 降频），保证攻击频率准确；
            // 玫瑰骑士的技能计时同样每 tick 递减，避免 LOD 降频改变技能节奏。
            {
                let u = &mut self.units[idx];
                u.attack_cooldown = (u.attack_cooldown - dt).max(0.0);
                if u.kind == UnitKind::RoseKnight {
                    u.spin_timer = (u.spin_timer - dt).max(0.0);
                    u.spin_cooldown = (u.spin_cooldown - dt).max(0.0);
                    u.heavy_cooldown = (u.heavy_cooldown - dt).max(0.0);
                }
            }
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
                spin_timer,
                spin_cooldown,
                heavy_cooldown,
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
                    u.spin_timer,
                    u.spin_cooldown,
                    u.heavy_cooldown,
                )
            };
            if stance == Stance::HoldFire || routing {
                // 收火/溃逃时立即中断旋转大剑，避免技能状态残留。
                if spin_timer > 0.0 {
                    self.units[idx].spin_timer = 0.0;
                }
                continue;
            }
            // 旋转大剑进行中：保持攻击姿态并跳过普通攻击，技能伤害在触发 tick 一次性结算。
            if spin_timer > 0.0 {
                self.units[idx].state = UnitState::Attacking;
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
            if !dist.is_finite() {
                continue;
            }
            // 玫瑰骑士「旋转大剑」：敌人进入技能半径且冷却就绪时优先触发（先于普攻距离判定）。
            // 设计说明：以当前有效目标进入半径作为触发条件（与普攻共用小队集火目标），
            // 避免无目标/隔墙时凭空触发；半径内其他敌人由空间查询统一收集结算，不要求逐个成为目标。
            if kind == UnitKind::RoseKnight
                && spin_cooldown <= 0.0
                && dist <= ROSE_SPIN_RADIUS
                && attack_line_clear(terrain, &stats, pos, target_pos)
            {
                let desired_yaw = if dist > 1e-4 { dx.atan2(dz) } else { yaw };
                self.units[idx].yaw = smooth_yaw(yaw, desired_yaw, TURN_RATE * dt);
                self.perform_rose_spin(idx, terrain, team, kind, stats, pos, dt, scratch);
                continue;
            }
            if dist > stats.attack_range {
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
                // 玫瑰骑士「玫瑰重斩」：冷却就绪的普通攻击强化为重斩，附加失调与士气冲击。
                let heavy = kind == UnitKind::RoseKnight && heavy_cooldown <= 0.0;
                let heavy_mult = if heavy {
                    ROSE_HEAVY_DAMAGE_MULT
                } else {
                    1.0
                };
                let final_damage = effective_damage(
                    kind,
                    target_kind,
                    stats.attack_damage * charge_mult * heavy_mult,
                    false,
                );
                self.apply_damage_to_unit(tid.0, final_damage);
                if heavy {
                    self.units[idx].heavy_cooldown = ROSE_HEAVY_COOLDOWN;
                    if self.units[tid.0 as usize].alive {
                        let target = &mut self.units[tid.0 as usize];
                        target.stagger = (target.stagger + ROSE_HEAVY_STAGGER).clamp(0.0, 1.0);
                    }
                    self.apply_morale_damage_to_unit(tid.0, 0.08);
                }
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

    /// 玫瑰骑士「旋转大剑」：通过空间索引收集周围敌方候选，按 `UnitId` 升序做确定性结算，
    /// 造成范围伤害、径向击退、失调与士气冲击。触发与结算在当前 tick 一次性完成，
    /// 后续 `ROSE_SPIN_DURATION` 秒内仅播放旋转动作；`scratch` 复用调用方缓冲避免每次分配。
    fn perform_rose_spin(
        &mut self,
        idx: usize,
        terrain: &dyn TerrainQuery,
        team: TeamId,
        kind: UnitKind,
        stats: UnitStats,
        pos: Vec3,
        dt: f32,
        scratch: &mut Vec<u32>,
    ) {
        self.units[idx].spin_timer = ROSE_SPIN_DURATION;
        self.units[idx].spin_cooldown = ROSE_SPIN_COOLDOWN;
        self.units[idx].state = UnitState::Attacking;
        // 兜底：未启用分离（separation_strength=0）或分离网格未构建时，空间哈希可能停留在
        // 上一 tick；仅在技能触发时按需重建一次，保证命中查询基于最新单位位置。
        if !self.sep_grid_valid || self.sep_units.is_empty() || self.sep_grid.cols == 0 {
            self.rebuild_spatial();
        }
        // 分离阶段快照在本 tick 内可能已有 ≤ SEP_MAX_SPEED*dt 的位移，查询半径留出余量，
        // 随后仍以当前单位位置做精确距离/高度/视线过滤。
        let query_radius = ROSE_SPIN_RADIUS + SEP_MAX_SPEED * dt.max(0.0);
        self.query_units_radius(Vec2::new(pos.x, pos.z), query_radius, scratch);
        // 空间查询本身已升序去重；这里显式再保证一次，避免未来索引实现变化破坏确定性。
        scratch.sort_unstable();
        scratch.dedup();
        let radius_sq = ROSE_SPIN_RADIUS * ROSE_SPIN_RADIUS;
        let mut write = 0usize;
        for read in 0..scratch.len() {
            let vidx = scratch[read];
            let Some(v) = self.units.get(vidx as usize) else {
                continue;
            };
            if !v.alive || v.team == team || vidx as usize == idx {
                continue;
            }
            let dx = v.pos.x - pos.x;
            let dz = v.pos.z - pos.z;
            if dx * dx + dz * dz > radius_sq {
                continue;
            }
            if (v.pos.y - pos.y).abs() > SPLASH_VERTICAL_TOLERANCE {
                continue;
            }
            if !attack_line_clear(terrain, &stats, pos, v.pos) {
                continue;
            }
            scratch[write] = vidx;
            write += 1;
        }
        scratch.truncate(write);
        for i in 0..scratch.len() {
            let vidx = scratch[i];
            let victim = &self.units[vidx as usize];
            if !victim.alive {
                continue;
            }
            let target_kind = victim.kind;
            let dx = victim.pos.x - pos.x;
            let dz = victim.pos.z - pos.z;
            let dist = (dx * dx + dz * dz).sqrt();
            let raw = stats.attack_damage * ROSE_SPIN_DAMAGE_MULT;
            let final_damage = effective_damage(kind, target_kind, raw, false);
            self.apply_damage_to_unit(vidx, final_damage);
            if !self.units[vidx as usize].alive {
                continue;
            }
            let dir = if dist > 1e-6 {
                Vec2::new(dx / dist, dz / dist)
            } else {
                Vec2::ZERO
            };
            {
                let u = &mut self.units[vidx as usize];
                u.knockback += dir * ROSE_SPIN_KNOCKBACK;
                u.stagger = (u.stagger + ROSE_SPIN_STAGGER).clamp(0.0, 1.0);
            }
            self.apply_morale_damage_to_unit(vidx, ROSE_SPIN_MORALE_SHOCK);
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
