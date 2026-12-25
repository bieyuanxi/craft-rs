use super::*;
use crate::tuning::*;
use crate::projectile::projectile_kind_for;
use crate::util::*;

fn sanitized_interval(interval: f32) -> f32 {
    if interval.is_finite() {
        interval.max(0.0)
    } else {
        0.0
    }
}

/// 有效射击散布半角：骑射按实际速度比例（0..=1）叠加移动散布，其余单位恒为基础散布。
pub(crate) fn effective_shot_spread(
    stats: &UnitStats,
    skirmisher: Option<SkirmisherDef>,
    speed_ratio: f32,
) -> f32 {
    let ratio = if speed_ratio.is_finite() {
        speed_ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    stats.spread + skirmisher.map_or(0.0, |sk| sk.move_spread * ratio)
}

/// 单位战斗决策所需字段的借用后快照，避免按位置维护巨型元组。
struct CombatUnitCtx {
    stance: Stance,
    routing: bool,
    order_is_charge: bool,
    team: TeamId,
    kind: UnitKind,
    pos: Vec3,
    yaw: f32,
    target: Option<UnitId>,
    cooldown: f32,
    charge: f32,
    stagger: f32,
    impact_cooldown: f32,
    spin_timer: f32,
    spin_cooldown: f32,
    charge_arrived: bool,
    attack_phase: AttackPhase,
    windup_timer: f32,
    windup_total: f32,
    windup_target: Option<UnitId>,
    windup_impact_seq: u32,
    impact_seq: u32,
    weapon_mode: WeaponMode,
    weapon_swap_timer: f32,
    momentum: Vec2,
}

impl SimWorld {
    /// 清空普通攻击阶段与前摇状态（不修改攻击冷却）。
    fn clear_attack_phase(&mut self, idx: usize) {
        let u = &mut self.units[idx];
        u.attack_phase = AttackPhase::Idle;
        u.windup_timer = 0.0;
        u.windup_total = 0.0;
        u.windup_target = None;
        u.windup_impact_seq = 0;
    }

    /// 近战命中帧结算：调用方已完成目标存活、射程与视线校验。
    fn resolve_melee_hit(
        &mut self,
        idx: usize,
        tid: UnitId,
        dx: f32,
        dz: f32,
        kind: UnitKind,
        attack_damage: f32,
    ) {
        // 从目标背后/侧后攻击附加士气打击。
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
        let charge_mult = if kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY) {
            1.0 + CAVALRY_CHARGE_DAMAGE_BONUS * self.units[idx].charge.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let target_kind = self.units[tid.0 as usize].kind;
        // 特殊能力「重斩」：冷却就绪的普通攻击强化为重斩，附加失调与士气冲击。
        let heavy = kind
            .def()
            .special
            .and_then(|special| special.heavy)
            .filter(|_| {
                self.rose_knight_state(idx)
                    .is_none_or(|state| state.heavy_cooldown <= 0.0)
            });
        let heavy_mult = heavy.map_or(1.0, |heavy| heavy.damage_mult);
        let final_damage = effective_damage(
            kind,
            target_kind,
            attack_damage * charge_mult * heavy_mult,
            false,
        );
        self.apply_damage_to_unit(tid.0, final_damage);
        if let Some(heavy) = heavy {
            if let Some(state) = self.rose_knight_state_mut(idx) {
                state.heavy_cooldown = heavy.cooldown;
            }
            if self.units[tid.0 as usize].alive {
                let target = &mut self.units[tid.0 as usize];
                target.stagger = (target.stagger + heavy.stagger).clamp(0.0, 1.0);
            }
            self.apply_morale_damage_to_unit(tid.0, heavy.morale_shock);
        }
        if kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY) {
            // 冲锋撞击结算后消耗积累的冲锋值，需要重新加速才能再次获得加成。
            self.units[idx].charge = 0.0;
        }
    }

    pub(crate) fn update_combat(
        &mut self,
        terrain: &dyn TerrainQuery,
        dt: f32,
        scratch: &mut Vec<u32>,
    ) {
        let total = self.units.len();
        if total >= 32_768 && self.stage_pool.workers() > 1 {
            let shards = self.stage_pool.workers().min(8).min(total);
            self.combat_active_shards
                .resize_with(shards, Vec::new);
            for list in &mut self.combat_active_shards[..shards] {
                list.clear();
            }
            let Self {
                units,
                stage_pool,
                combat_active_shards,
                ..
            } = self;
            let mut jobs: Vec<(&mut [Unit], &mut Vec<u32>)> = Vec::with_capacity(shards);
            let mut rest = &mut units[..];
            let mut active_rest = &mut combat_active_shards[..shards];
            for shard in 0..shards {
                let start = total * shard / shards;
                let end = total * (shard + 1) / shards;
                let (head, tail) = rest.split_at_mut(end - start);
                let (active_head, active_tail) = active_rest.split_at_mut(1);
                jobs.push((head, &mut active_head[0]));
                rest = tail;
                active_rest = active_tail;
            }
            stage_pool.run_shards(&mut jobs, |shard, job| {
                let (units, active) = job;
                let base = total * shard / shards;
                for (offset, u) in units.iter_mut().enumerate() {
                    if !u.alive {
                        continue;
                    }
                    let kind = u.kind;
                    let clean_idle = u.target.is_none()
                        && u.attack_phase == AttackPhase::Idle
                        && u.windup_timer == 0.0
                        && u.windup_total == 0.0
                        && u.windup_target.is_none()
                        && u.windup_impact_seq == 0;
                    if clean_idle
                        && !matches!(kind, UnitKind::HorseArcher | UnitKind::RoseKnight)
                    {
                        let cooldown = u.attack_cooldown;
                        if cooldown != 0.0 {
                            u.attack_cooldown = (cooldown - dt).max(0.0);
                        }
                        continue;
                    }
                    active.push((base + offset) as u32);
                }
            });
            let active_lists = std::mem::take(&mut self.combat_active_shards);
            for list in &active_lists {
                for &idx in list {
                    self.update_combat_unit(idx as usize, terrain, dt, scratch);
                }
            }
            self.combat_active_shards = active_lists;
        } else {
            for idx in 0..total {
                self.update_combat_unit(idx, terrain, dt, scratch);
            }
        }
    }

    #[inline(always)]
    fn update_combat_unit(
        &mut self,
        idx: usize,
        terrain: &dyn TerrainQuery,
        dt: f32,
        scratch: &mut Vec<u32>,
    ) {
        let u = &self.units[idx];
        if !u.alive {
            return;
        }
        let kind = u.kind;
        let clean_idle = u.target.is_none()
            && u.attack_phase == AttackPhase::Idle
            && u.windup_timer == 0.0
            && u.windup_total == 0.0
            && u.windup_target.is_none()
            && u.windup_impact_seq == 0;
        if clean_idle && !matches!(kind, UnitKind::HorseArcher | UnitKind::RoseKnight) {
            let cooldown = u.attack_cooldown;
            if cooldown != 0.0 {
                self.units[idx].attack_cooldown = (cooldown - dt).max(0.0);
            }
            return;
        }
        // 攻击冷却/前摇/技能计时对全部存活单位按真实 tick dt 递减（不随 LOD 降频），
        // 保证攻击频率与前摇节奏准确。
        let (kind, idle_no_target) = {
            let u = &mut self.units[idx];
            u.attack_cooldown = (u.attack_cooldown - dt).max(0.0);
            if u.attack_phase == AttackPhase::Recovery && u.attack_cooldown <= 0.0 {
                u.attack_phase = AttackPhase::Idle;
            }
            let idle_no_target = u.target.is_none()
                && u.attack_phase == AttackPhase::Idle
                && u.windup_timer == 0.0
                && u.windup_total == 0.0
                && u.windup_target.is_none()
                && u.windup_impact_seq == 0;
            (u.kind, idle_no_target)
        };
        // 普通兵种在无目标且处于干净 Idle 状态时本 tick 只消耗冷却；
        // 跳过小队/姿态/技能上下文加载与后续攻击分支（仅保持原状态不变）。
        if idle_no_target
            && !matches!(kind, UnitKind::HorseArcher | UnitKind::RoseKnight)
        {
            return;
        }
        // 能力计时只访问对应稀疏表；普通兵种不查表。
        match kind {
            UnitKind::HorseArcher => {
                if let Some(state) = self.horse_archer_states.get_mut(&(idx as u32))
                    && state.weapon_swap_timer > 0.0
                {
                    state.weapon_swap_timer = (state.weapon_swap_timer - dt).max(0.0);
                    if state.weapon_swap_timer <= 0.0 {
                        state.weapon_swap_total = 0.0;
                    }
                }
            }
            UnitKind::RoseKnight => {
                if let Some(state) = self.rose_states.get_mut(&(idx as u32)) {
                    state.spin_timer = (state.spin_timer - dt).max(0.0);
                    state.spin_cooldown = (state.spin_cooldown - dt).max(0.0);
                    state.heavy_cooldown = (state.heavy_cooldown - dt).max(0.0);
                }
            }
            _ => {}
        }
        let CombatUnitCtx {
            stance,
            routing,
            order_is_charge,
            team,
            kind,
            pos,
            yaw,
            target,
            cooldown,
            charge,
            stagger,
            impact_cooldown,
            spin_timer,
            spin_cooldown,
            charge_arrived,
            attack_phase,
            windup_timer,
            windup_total,
            windup_target,
            windup_impact_seq,
            impact_seq,
            weapon_mode,
            weapon_swap_timer,
            momentum,
        } = {
            let u = &self.units[idx];
            let squad = u.squad.and_then(|sid| self.squads.get(sid.0 as usize));
            let stance = u.manual_stance.unwrap_or_else(|| {
                squad.map_or(u.stance, |sq| sq.stance)
            });
            let (routing, order_is_charge) = if u.uses_solo_order() {
                // 独立单位/单兵独立指令：按自身指令判断冲锋，且不受小队溃逃状态压制。
                (false, matches!(self.unit_orders[idx], Some(Order::Charge { .. })))
            } else if let Some(sq) = squad {
                (
                    sq.routing,
                    matches!(sq.order, Some(Order::Charge { .. })),
                )
            } else {
                (false, matches!(self.unit_orders[idx], Some(Order::Charge { .. })))
            };
            let (spin_timer, spin_cooldown) = if kind == UnitKind::RoseKnight {
                self.rose_states
                    .get(&(idx as u32))
                    .map_or((0.0, 0.0), |s| (s.spin_timer, s.spin_cooldown))
            } else {
                (0.0, 0.0)
            };
            let (weapon_mode, weapon_swap_timer) = if kind == UnitKind::HorseArcher {
                self.horse_archer_states
                    .get(&(idx as u32))
                    .map_or((WeaponMode::Bow, 0.0), |s| {
                        (s.weapon_mode, s.weapon_swap_timer)
                    })
            } else {
                (WeaponMode::Bow, 0.0)
            };
            CombatUnitCtx {
                stance,
                routing,
                order_is_charge,
                team: u.team,
                kind: u.kind,
                pos: self.hot_units.pos[idx],
                yaw: u.yaw,
                target: u.target,
                cooldown: u.attack_cooldown,
                charge: u.charge,
                stagger: u.stagger,
                impact_cooldown: u.impact_cooldown,
                spin_timer,
                spin_cooldown,
                charge_arrived: u.charge_arrived,
                attack_phase: u.attack_phase,
                windup_timer: u.windup_timer,
                windup_total: u.windup_total,
                windup_target: u.windup_target,
                windup_impact_seq: u.windup_impact_seq,
                impact_seq: u.impact_seq,
                weapon_mode,
                weapon_swap_timer,
                momentum: u.momentum,
            }
        };
        if stance == Stance::HoldFire || routing {
            // 收火/溃逃时立即中断旋转大剑与前摇，避免状态残留。
            if spin_timer > 0.0
                && let Some(state) = self.rose_knight_state_mut(idx)
            {
                state.spin_timer = 0.0;
            }
            self.clear_attack_phase(idx);
            return;
        }
        // 旋转大剑进行中：保持攻击姿态并跳过普通攻击，技能伤害在触发 tick 一次性结算。
        if spin_timer > 0.0 {
            self.units[idx].state = UnitState::Attacking;
            return;
        }
        let skirmisher = kind.def().skirmisher;
        // 双武器切换滞回：目标贴身切短剑、拉开/失去目标切回弓；换武器期间不能攻击。
        if let Some(sk) = skirmisher {
            if weapon_swap_timer > 0.0 {
                return;
            }
            let target_dist = target.and_then(|tid| {
                is_valid_enemy_target(&self.units, team, tid).then(|| {
                    let tp = self.hot_units.pos[tid.0 as usize];
                    let dx = tp.x - pos.x;
                    let dz = tp.z - pos.z;
                    (dx * dx + dz * dz).sqrt()
                })
            });
            let switch_to = match weapon_mode {
                WeaponMode::Bow => target_dist
                    .filter(|d| *d <= sk.melee_enter_distance)
                    .map(|_| WeaponMode::Sword),
                WeaponMode::Sword => {
                    if target_dist.is_none_or(|d| d >= sk.melee_exit_distance) {
                        Some(WeaponMode::Bow)
                    } else {
                        None
                    }
                }
            };
            if let Some(mode) = switch_to {
                if let Some(state) = self.horse_archer_state_mut(idx) {
                    state.weapon_mode = mode;
                    state.weapon_swap_timer = sk.swap_time;
                    state.weapon_swap_total = sk.swap_time;
                }
                self.clear_attack_phase(idx);
                return;
            }
        }
        let active = kind.active_weapon(weapon_mode);
        // 近战前摇阶段：逐 tick 校验目标/失稳并推进计时；归零当 tick 为命中帧（Release）。
        if attack_phase == AttackPhase::Windup {
            let Some(tid) = windup_target else {
                self.clear_attack_phase(idx);
                return;
            };
            if self.units[idx].target != Some(tid)
                || !is_valid_enemy_target(&self.units, team, tid)
            {
                self.clear_attack_phase(idx);
                return;
            }
            // 前摇期间新发生的撞击失稳会打断起手（不产生伤害也不进入冷却）；
            // 起手前已存在的失调只影响移速/压入，不阻止挥砍（避免冲锋接敌打击自己）。
            if impact_seq != windup_impact_seq {
                self.clear_attack_phase(idx);
                return;
            }
            let target_pos = self.hot_units.pos[tid.0 as usize];
            let dx = target_pos.x - pos.x;
            let dz = target_pos.z - pos.z;
            let dist = (dx * dx + dz * dz).sqrt();
            if !dist.is_finite() {
                self.clear_attack_phase(idx);
                return;
            }
            let desired_yaw = if dist > 1e-4 { dx.atan2(dz) } else { yaw };
            self.units[idx].yaw = smooth_yaw(yaw, desired_yaw, TURN_RATE * dt);
            let remaining = windup_timer - dt;
            self.units[idx].state = UnitState::Attacking;
            if remaining > 0.0 {
                self.units[idx].windup_timer = remaining;
                return;
            }
            // 命中帧：先转入收招并按剩余动作周期设置冷却；再以当前状态判定命中/挥空。
            let interval = sanitized_interval(active.interval);
            self.units[idx].attack_phase = AttackPhase::Recovery;
            self.units[idx].windup_timer = 0.0;
            self.units[idx].windup_total = 0.0;
            self.units[idx].windup_target = None;
            self.units[idx].windup_impact_seq = 0;
            self.units[idx].attack_cooldown = (interval - windup_total).max(0.0);
            let in_range = dist <= active.range;
            let stats = kind.default_stats();
            let line_clear = attack_los_clear(terrain, &stats, active, pos, target_pos);
            if in_range && line_clear {
                self.resolve_melee_hit(idx, tid, dx, dz, kind, active.damage);
            }
            return;
        }
        let Some(tid) = target else {
            return;
        };
        if !is_valid_enemy_target(&self.units, team, tid) {
            return;
        }
        let target_pos = self.hot_units.pos[tid.0 as usize];
        let dx = target_pos.x - pos.x;
        let dz = target_pos.z - pos.z;
        let dist = (dx * dx + dz * dz).sqrt();
        if !dist.is_finite() {
            return;
        }
        // 特殊能力「旋转大剑」：敌人进入技能半径且冷却就绪时优先触发（先于普攻距离判定）。
        // 设计说明：以当前有效目标进入半径作为触发条件（与普攻共用小队集火目标），
        // 避免无目标/隔墙时凭空触发；半径内其他敌人由空间查询统一收集结算，不要求逐个成为目标。
        // 旋转大剑为近战范围攻击，固定使用近战低位视线。
        if let Some(spin) = kind.def().special.and_then(|special| special.spin)
            && spin_cooldown <= 0.0
            && dist <= spin.radius
            && attack_line_clear(terrain, false, pos, target_pos)
        {
            let desired_yaw = if dist > 1e-4 { dx.atan2(dz) } else { yaw };
            self.units[idx].yaw = smooth_yaw(yaw, desired_yaw, TURN_RATE * dt);
            self.clear_attack_phase(idx);
            self.perform_rose_spin(idx, terrain, pos, dt, scratch);
            return;
        }
        if dist > active.range {
            return;
        }
        let stats = kind.default_stats();
        // 面向目标（平滑转向）。
        let desired_yaw = if dist > 1e-4 { dx.atan2(dz) } else { yaw };
        self.units[idx].yaw = smooth_yaw(yaw, desired_yaw, TURN_RATE * dt);
        // 地形阻挡检查（近战用低视线高度，禁止隔 1m 实心墙对砍）；
        // 高抛弓手走抛物线越顶弹道，不做直线视线拦截。
        if !attack_los_clear(terrain, &stats, active, pos, target_pos) {
            return;
        }
        if cooldown > 0.0 {
            return;
        }
        let interval = sanitized_interval(active.interval);
        let is_ranged = active.is_ranged;
        if !is_ranged {
            // 冲锋压入阶段：高冲锋骑兵或冲锋指令下的近战单位尚未接触目标身体时保持冲势，
            // 先由分离阶段的动量碰撞结算冲撞伤害/击退/减速，再进入常规近战挥砍。
            // 弓骑兵不参与骑兵冲锋压入（Charge 指令含义为放弃风筝全速压上）。
            let pressing = stagger < PRESS_STAGGER_LIMIT
                && impact_cooldown <= 0.0
                && skirmisher.is_none()
                && ((kind.def().traits.contains(UnitTraits::SHOCK_CAVALRY)
                    && charge.clamp(0.0, 1.0) >= PRESS_CHARGE_MIN)
                    || (!charge_arrived && order_is_charge));
            if pressing && dist > stats.radius + self.units[tid.0 as usize].stats().radius {
                return;
            }
            let windup = active.windup;
            if windup > 0.0 {
                // 近战前摇：先播放起手动作，命中帧（windup 结束当 tick）再校验并结算伤害。
                let u = &mut self.units[idx];
                u.attack_phase = AttackPhase::Windup;
                u.windup_timer = windup;
                u.windup_total = windup;
                u.windup_target = Some(tid);
                u.windup_impact_seq = impact_seq;
                u.state = UnitState::Attacking;
                return;
            }
            // 兜底：未配置前摇的近战兵种保持旧的即时结算行为。
            self.units[idx].attack_phase = AttackPhase::Recovery;
            self.units[idx].windup_timer = 0.0;
            self.units[idx].windup_total = 0.0;
            self.units[idx].windup_target = None;
            self.units[idx].windup_impact_seq = 0;
            self.units[idx].attack_cooldown = interval;
            self.units[idx].state = UnitState::Attacking;
            self.resolve_melee_hit(idx, tid, dx, dz, kind, active.damage);
        } else {
            let origin = Vec3::new(pos.x, pos.y + EYE_HEIGHT, pos.z);
            let aim = Vec3::new(target_pos.x, target_pos.y + EYE_HEIGHT, target_pos.z);
            let gravity = self.config.gravity * stats.projectile_gravity;
            let velocity = if stats.high_arc {
                let Some(v) = solve_high_arc_velocity(
                    origin,
                    aim,
                    stats.projectile_speed_min,
                    stats.projectile_speed,
                    gravity,
                ) else {
                    // 超出抛射包络（过陡上坡/超最大射程）：本 tick 不开火，等待目标进入可解算范围。
                    return;
                };
                v
            } else {
                solve_launch_velocity(origin, aim, stats.projectile_speed, gravity)
            };
            let velocity = {
                let rng = &mut self.unit_rng[idx];
                if stats.high_arc {
                    apply_spread_with_speed(
                        velocity,
                        stats.spread,
                        stats.speed_spread,
                        rng,
                    )
                } else {
                    // 骑射移动射击惩罚：按实际速度/基础速度比例叠加移动散布。
                    let actual_speed = momentum.length() / kind.mass().max(1e-3);
                    let ratio = if stats.speed > 0.0 {
                        actual_speed / stats.speed
                    } else {
                        0.0
                    };
                    let spread = effective_shot_spread(&stats, skirmisher, ratio);
                    apply_spread(velocity, spread, rng)
                }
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
                damage: active.damage,
                splash_radius: stats.splash_radius,
                age: 0.0,
                alive: true,
            });
            self.events.push(SimEvent::Shot {
                owner,
                launch_pitch: shot_pitch,
            });
            // 远程/火炮无前摇：开火即进入收招/冷却阶段，弹丸飞行时间提供命中延迟。
            self.units[idx].attack_phase = AttackPhase::Recovery;
            self.units[idx].windup_timer = 0.0;
            self.units[idx].windup_total = 0.0;
            self.units[idx].windup_target = None;
            self.units[idx].windup_impact_seq = 0;
            self.units[idx].attack_cooldown = interval;
            self.units[idx].state = UnitState::Attacking;
        }
    }

    /// 玫瑰骑士「旋转大剑」：通过空间索引收集周围敌方候选，按 `UnitId` 升序做确定性结算，
    /// 造成范围伤害、径向击退、失调与士气冲击。触发与结算在当前 tick 一次性完成，
    /// 后续 `spin.duration` 秒内仅播放旋转动作；`scratch` 复用调用方缓冲避免每次分配。
    fn perform_rose_spin(
        &mut self,
        idx: usize,
        terrain: &dyn TerrainQuery,
        pos: Vec3,
        dt: f32,
        scratch: &mut Vec<u32>,
    ) {
        let (team, kind, stats) = {
            let u = &self.units[idx];
            (u.team, u.kind, u.stats())
        };
        let Some(spin) = kind.def().special.and_then(|special| special.spin) else {
            return;
        };
        if let Some(state) = self.rose_knight_state_mut(idx) {
            state.spin_timer = spin.duration;
            state.spin_cooldown = spin.cooldown;
        }
        self.units[idx].state = UnitState::Attacking;
        // 兜底：未启用分离（separation_strength=0）或分离网格未构建时，空间哈希可能停留在
        // 上一 tick；仅在技能触发时按需重建一次，保证命中查询基于最新单位位置。
        if !self.sep_grid_valid || self.sep_units.is_empty() || self.sep_grid.cols == 0 {
            self.rebuild_spatial();
        }
        // 分离网格 bucket 按位移前位置建立，而分离阶段随后会把单位位置更新为
        // `sep_disp + knockback * dt`；查询中心（施法者）与候选目标都可能发生位移。
        // 单侧位移上界为 `(SEP_MAX_SPEED + IMPACT_MAX_KNOCKBACK_SPEED) * dt`，双方相对位移
        // 最多为其 2 倍；查询半径按该安全上界扩展，随后仍以当前坐标做精确距离/高度/视线过滤。
        let max_unit_disp = (SEP_MAX_SPEED + IMPACT_MAX_KNOCKBACK_SPEED) * dt.max(0.0);
        let query_radius = spin.radius + 2.0 * max_unit_disp;
        self.query_units_radius(Vec2::new(pos.x, pos.z), query_radius, scratch);
        // 空间查询本身已升序去重；这里显式再保证一次，避免未来索引实现变化破坏确定性。
        scratch.sort_unstable();
        scratch.dedup();
        let radius_sq = spin.radius * spin.radius;
        let mut write = 0usize;
        for read in 0..scratch.len() {
            let vidx = scratch[read];
            let Some(v) = self.units.get(vidx as usize) else {
                continue;
            };
            if !v.alive || v.team == team || vidx as usize == idx {
                continue;
            }
            let vpos = self.hot_units.pos[vidx as usize];
            let dx = vpos.x - pos.x;
            let dz = vpos.z - pos.z;
            if dx * dx + dz * dz > radius_sq {
                continue;
            }
            if (vpos.y - pos.y).abs() > SPLASH_VERTICAL_TOLERANCE {
                continue;
            }
            if !attack_line_clear(terrain, false, pos, vpos) {
                continue;
            }
            scratch[write] = vidx;
            write += 1;
        }
        scratch.truncate(write);
        for &vidx in scratch.iter() {
            let victim = &self.units[vidx as usize];
            if !victim.alive {
                continue;
            }
            let target_kind = victim.kind;
            let victim_pos = self.hot_units.pos[vidx as usize];
            let dx = victim_pos.x - pos.x;
            let dz = victim_pos.z - pos.z;
            let dist = (dx * dx + dz * dz).sqrt();
            let raw = stats.attack_damage * spin.damage_mult;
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
                let kb = self.hot_units.knockback[vidx as usize] + dir * spin.knockback;
                self.hot_units.knockback[vidx as usize] = kb;
                u.stagger = (u.stagger + spin.stagger).clamp(0.0, 1.0);
            }
            self.apply_morale_damage_to_unit(vidx, spin.morale_shock);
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
        let (squad, max_hp) = (u.squad, u.stats().max_hp);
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
            self.hot_units.set_alive(idx, false);
            if let Some(sid) = squad
                && let Some(sq) = self.squads.get_mut(sid.0 as usize)
            {
                // 伤亡士气惩罚：按初始人数分摊（大规模小队按比例损失）。
                let share = 0.5 / sq.initial_members.max(1) as f32;
                sq.morale = (sq.morale - share).clamp(0.0, 1.0);
            }
            let (team, kind, pos) = {
                let u = &self.units[idx];
                (u.team, u.kind, self.hot_units.pos[idx])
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

#[cfg(test)]
mod tests {
    use super::*;
    use craft_core::RayHit;
    use craft_nav::NavGrid;

    struct FlatTerrain;

    impl TerrainQuery for FlatTerrain {
        fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
            y < 0
        }

        fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
            Some(0.0)
        }

        fn raycast(&self, _origin: Vec3, _dir: Vec3, _max_distance: f32) -> Option<RayHit> {
            None
        }
    }

    fn flat_nav() -> NavGrid {
        NavGrid::from_surface_heights(
            64,
            64,
            1.0,
            Vec2::ZERO,
            1.0,
            vec![Some(0.0); 64 * 64],
        )
    }

    /// 在 `z` 处放置一堵高度为 `height` 的无限宽竖直墙。
    struct LowWallTerrain {
        z: f32,
        height: f32,
    }

    impl TerrainQuery for LowWallTerrain {
        fn is_solid(&self, _x: i32, y: i32, _z: i32) -> bool {
            y < 0
        }

        fn surface_height(&self, _x: i32, _z: i32) -> Option<f32> {
            Some(0.0)
        }

        fn raycast(&self, origin: Vec3, dir: Vec3, max_distance: f32) -> Option<RayHit> {
            if !origin.is_finite() || !dir.is_finite() || max_distance <= 0.0 {
                return None;
            }
            let len = dir.length();
            if len <= 1e-6 {
                return None;
            }
            let d = dir / len;
            if d.z.abs() <= 1e-6 {
                return None;
            }
            let t = (self.z - origin.z) / d.z;
            if !(0.0..=max_distance).contains(&t) {
                return None;
            }
            let p = origin + d * t;
            if p.y >= 0.0 && p.y <= self.height {
                Some(RayHit {
                    distance: t,
                    point: p,
                    normal: Vec3::new(0.0, 0.0, -1.0),
                    block: 1,
                })
            } else {
                None
            }
        }
    }

    #[test]
    fn parallel_combat_scan_matches_serial_across_workers() {
        let terrain = FlatTerrain;
        let make_world = |workers: usize| {
            let config = SimConfig {
                parallel_workers: Some(workers),
                ..SimConfig::default()
            };
            let mut world = SimWorld::with_seed(flat_nav(), config, 0x1234_5678);
            for i in 0..32_768u32 {
                let kind = match i % 97 {
                    0 => UnitKind::HorseArcher,
                    1 => UnitKind::RoseKnight,
                    2 => UnitKind::Archer,
                    _ => UnitKind::Swordsman,
                };
                let pos = Vec2::new(
                    (i % 64) as f32 * 0.9 + 0.5,
                    ((i / 64) % 64) as f32 * 0.9 + 0.5,
                );
                world.spawn_unit(kind, TeamId((i % 2) as u8), pos);
            }
            // 混合空闲冷却、目标、前摇与特殊兵种，覆盖并行扫描与活跃处理两条路径。
            for &idx in &[0usize, 1, 2, 3, 100, 1000, 16_384, 32_767] {
                world.units[idx].attack_cooldown = 0.25;
            }
            world.units[3].target = Some(UnitId(4));
            world.units[4].target = Some(UnitId(3));
            world.units[100].attack_phase = AttackPhase::Windup;
            world.units[100].windup_timer = 0.1;
            world.units[100].windup_total = 0.2;
            world.units[100].windup_target = Some(UnitId(101));
            world.units[100].windup_impact_seq = world.units[100].impact_seq;
            world.units[16_384].attack_phase = AttackPhase::Recovery;
            world
        };
        let mut serial = make_world(1);
        let mut parallel = make_world(4);
        let mut scratch = Vec::new();
        let dt = 1.0 / 32.0;
        serial.update_combat(&terrain, dt, &mut scratch);
        parallel.update_combat(&terrain, dt, &mut scratch);
        let digest = |world: &SimWorld| {
            let mut out = Vec::with_capacity(world.units.len() * 22);
            for (idx, u) in world.units.iter().enumerate() {
                out.push(u.alive as u64);
                out.push(u.attack_cooldown.to_bits() as u64);
                out.push(u.attack_phase as u64);
                out.push(u.windup_timer.to_bits() as u64);
                out.push(u.windup_total.to_bits() as u64);
                out.push(u.windup_target.map_or(u32::MAX as u64, |id| id.0 as u64));
                out.push(u.windup_impact_seq as u64);
                out.push(u.impact_seq as u64);
                out.push(u.hp.to_bits() as u64);
                out.push(u.state as u64);
                out.push(u.target.map_or(u32::MAX as u64, |id| id.0 as u64));
                let pos = world.hot_units.pos[idx];
                out.push(pos.x.to_bits() as u64);
                out.push(pos.y.to_bits() as u64);
                out.push(pos.z.to_bits() as u64);
                out.push(u.yaw.to_bits() as u64);
                out.push(u.charge.to_bits() as u64);
                out.push(u.stagger.to_bits() as u64);
                out.push(u.impact_cooldown.to_bits() as u64);
                out.push(u.momentum.x.to_bits() as u64);
                out.push(u.momentum.y.to_bits() as u64);
                out.push(world.hot_units.knockback[idx].x.to_bits() as u64);
                out.push(world.hot_units.knockback[idx].y.to_bits() as u64);
            }
            out
        };
        assert_eq!(digest(&serial), digest(&parallel));
        assert_eq!(serial.projectiles.len(), parallel.projectiles.len());
        assert_eq!(serial.events.len(), parallel.events.len());
    }

    #[test]
    fn capability_states_are_sparse_and_lazily_created() {
        let mut world = SimWorld::new(flat_nav(), SimConfig::default());
        let sword = world.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(4.0, 4.0));
        let rose = world.spawn_unit(UnitKind::RoseKnight, TeamId(0), Vec2::new(6.0, 4.0));
        let horse = world.spawn_unit(UnitKind::HorseArcher, TeamId(0), Vec2::new(8.0, 4.0));
        let sword_idx = sword.0 as usize;
        let rose_idx = rose.0 as usize;
        let horse_idx = horse.0 as usize;
        assert!(
            world.rose_knight_state(sword_idx).is_none()
                && world.horse_archer_state(sword_idx).is_none()
                && !world.burning_states.contains_key(&sword.0)
                && world.avoid_targets_for(sword_idx).is_empty(),
            "普通兵种不应占用任何能力状态"
        );
        assert!(world.rose_knight_state(rose_idx).is_some());
        assert!(world.horse_archer_state(rose_idx).is_none());
        assert!(world.rose_knight_state(horse_idx).is_none());
        assert!(world.horse_archer_state(horse_idx).is_some());
        assert_eq!(world.rose_states.len(), 1);
        assert_eq!(world.horse_archer_states.len(), 1);

        // 普通兵种清空骑射状态不应触发额外分配。
        world.reset_skirmish_state(sword_idx);
        assert!(world.horse_archer_state(sword_idx).is_none());

        // 首次避让目标时只惰性创建避让表项，不连带分配其他能力状态。
        world.mark_target_avoid(sword_idx, UnitId(99), 10, 20);
        assert!(world.units[sword_idx].has_avoid_targets);
        assert_eq!(world.weapon_mode(sword_idx), WeaponMode::Bow);
        assert_eq!(world.avoid_targets_for(sword_idx), &[(UnitId(99), 30)]);
        assert!(world.rose_knight_state(sword_idx).is_none());
        assert!(world.horse_archer_state(sword_idx).is_none());
        assert!(!world.burning_states.contains_key(&sword.0));
        world.clear_avoid_targets(sword_idx);
        assert!(!world.units[sword_idx].has_avoid_targets);
        assert!(world.avoid_targets_for(sword_idx).is_empty());
        assert!(world.avoid_targets.is_empty());
    }

    #[test]
    fn horse_archer_active_weapon_controls_attack_los_height() {
        let dt = 1.0 / 32.0;
        let terrain = LowWallTerrain {
            z: 20.5,
            height: 1.0,
        };
        let mut world = SimWorld::new(flat_nav(), SimConfig::default());
        let ha = world.spawn_unit(UnitKind::HorseArcher, TeamId(0), Vec2::new(20.0, 20.0));
        let enemy = world.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 21.0));
        let hp_before = world.units[enemy.0 as usize].hp;
        let mut scratch = Vec::new();

        // 短剑模式：攻击距离 2.0m，但 1m 矮墙应挡住 0.6m 近战视线。
        {
            let ha_idx = ha.0 as usize;
            let state = world
                .horse_archer_state_mut(ha_idx)
                .expect("弓骑兵应持有骑射/双武器专属状态");
            state.weapon_mode = WeaponMode::Sword;
            state.weapon_swap_timer = 0.0;
            let u = &mut world.units[ha_idx];
            u.target = Some(enemy);
            u.attack_cooldown = 0.0;
        }
        world.update_combat(&terrain, dt, &mut scratch);
        assert_eq!(
            world.units[enemy.0 as usize].hp, hp_before,
            "短剑模式隔 1m 墙不应造成伤害"
        );
        assert_eq!(
            world.units[ha.0 as usize].attack_phase,
            AttackPhase::Idle,
            "短剑模式隔墙不应进入前摇"
        );

        // 弓模式：目标移出 2.2m 切武器区间；1.2m 眼位可越过 1m 矮墙正常开火。
        world.hot_units.pos[enemy.0 as usize] = Vec3::new(20.0, 0.0, 25.0);
        {
            let ha_idx = ha.0 as usize;
            let state = world
                .horse_archer_state_mut(ha_idx)
                .expect("弓骑兵应持有骑射/双武器专属状态");
            state.weapon_mode = WeaponMode::Bow;
            state.weapon_swap_timer = 0.0;
            let u = &mut world.units[ha_idx];
            u.target = Some(enemy);
            u.attack_cooldown = 0.0;
        }
        world.update_combat(&terrain, dt, &mut scratch);
        assert_eq!(
            world.units[ha.0 as usize].attack_phase,
            AttackPhase::Recovery,
            "弓模式应越过 1m 矮墙正常开火"
        );
        assert_eq!(world.projectile_count(), 1, "弓模式应生成一支箭");
    }

    #[test]
    fn rose_spin_hits_edge_target_displaced_by_knockback_into_radius() {
        let dt = 1.0 / 32.0;
        let mut world = SimWorld::new(flat_nav(), SimConfig::default());
        // 分离网格格宽 = max_radius(0.55) + 0.05 = 0.60，原点 (0, 0)。
        // 位移前双方相距 3.97m；双方以最大击退速度 6 m/s 相向位移后，距离变为
        // 3.97 - 2*6*dt = 3.595m（进入 3.6m 半径），且目标旧 bucket 落在“仅按
        // SEP_MAX_SPEED*dt 扩展”的查询格之外，用于锁定击退位移漏命中回归。
        let knight_old_x = 3.2775_f32;
        let target_old_x = knight_old_x + 3.97;
        let knight = world.spawn_unit(
            UnitKind::RoseKnight,
            TeamId(0),
            Vec2::new(knight_old_x, 20.0),
        );
        let target = world.spawn_unit(
            UnitKind::Swordsman,
            TeamId(1),
            Vec2::new(target_old_x, 20.0),
        );
        world.hot_units.knockback[knight.0 as usize] =
            Vec2::new(IMPACT_MAX_KNOCKBACK_SPEED, 0.0);
        world.hot_units.knockback[target.0 as usize] =
            Vec2::new(-IMPACT_MAX_KNOCKBACK_SPEED, 0.0);
        let moved = world.apply_separation(dt);
        assert!(moved, "击退位移应更新单位位置");
        let knight_pos = world.hot_units.pos[knight.0 as usize];
        let target_pos = world.hot_units.pos[target.0 as usize];
        let dist = (target_pos.x - knight_pos.x).abs();
        assert!(
            (ROSE_SPIN_RADIUS - 0.02..=ROSE_SPIN_RADIUS).contains(&dist),
            "目标应处于技能半径边缘内侧: dist={dist}"
        );

        let center = Vec2::new(knight_pos.x, knight_pos.z);
        let mut old_ids = Vec::new();
        world.query_units_radius(center, ROSE_SPIN_RADIUS + SEP_MAX_SPEED * dt, &mut old_ids);
        assert!(
            !old_ids.contains(&target.0),
            "该几何应复现旧余量漏查（仅覆盖分离位移）: {old_ids:?}"
        );
        let margin = 2.0 * (SEP_MAX_SPEED + IMPACT_MAX_KNOCKBACK_SPEED) * dt;
        let mut new_ids = Vec::new();
        world.query_units_radius(center, ROSE_SPIN_RADIUS + margin, &mut new_ids);
        assert!(
            new_ids.contains(&target.0),
            "扩大余量后应查询到半径边缘目标: {new_ids:?}"
        );

        let hp_before = world.units[target.0 as usize].hp;
        let mut scratch = Vec::new();
        world.perform_rose_spin(
            knight.0 as usize,
            &FlatTerrain,
            knight_pos,
            dt,
            &mut scratch,
        );
        assert!(
            world.units[target.0 as usize].hp < hp_before,
            "被击退推入半径边缘的目标仍应被旋转大剑命中"
        );
    }

    #[test]
    fn windup_cancelled_by_new_impact_during_swing() {
        let terrain = FlatTerrain;
        let mut w = SimWorld::new(flat_nav(), SimConfig::default());
        let atk = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 20.0));
        let tgt = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 21.6));
        w.issue_order(
            &[atk],
            Order::AttackMove {
                target: Vec2::new(20.0, 21.6),
            },
        );
        w.issue_order(&[tgt], Order::SetStance(Stance::HoldFire));
        w.issue_order(&[tgt], Order::Hold);
        let mut started = false;
        for _ in 0..10 {
            w.tick(&terrain);
            if w.units[atk.0 as usize].attack_phase == AttackPhase::Windup {
                started = true;
                break;
            }
        }
        assert!(started, "应进入前摇");
        let hp_before = w.units[tgt.0 as usize].hp;
        // 模拟分离阶段在前摇期间新结算了一次撞击事件。
        w.units[atk.0 as usize].impact_seq = w.units[atk.0 as usize].impact_seq.wrapping_add(1);
        w.units[atk.0 as usize].stagger = 0.6;
        w.tick(&terrain);
        assert_eq!(
            w.units[atk.0 as usize].attack_phase,
            AttackPhase::Idle,
            "前摇期间的新撞击事件应立即打断起手"
        );
        assert_eq!(
            w.units[tgt.0 as usize].hp, hp_before,
            "被打断的前摇不应产生伤害"
        );
        assert_eq!(
            w.units[atk.0 as usize].attack_cooldown, 0.0,
            "前摇被打断不应扣除攻击冷却"
        );
    }

    #[test]
    fn surrogate_moving_shot_spread_scales_with_speed_and_clamps() {
        let stats = UnitKind::HorseArcher.default_stats();
        let sk = UnitKind::HorseArcher.def().skirmisher.unwrap();
        let still = effective_shot_spread(&stats, Some(sk), 0.0);
        let half = effective_shot_spread(&stats, Some(sk), 0.5);
        let full = effective_shot_spread(&stats, Some(sk), 1.0);
        let clamped = effective_shot_spread(&stats, Some(sk), 3.0);
        assert!((still - stats.spread).abs() < 1e-6);
        assert!((half - (stats.spread + sk.move_spread * 0.5)).abs() < 1e-6);
        assert!((full - (stats.spread + sk.move_spread)).abs() < 1e-6);
        assert!((clamped - full).abs() < 1e-6);
        // 非法比例按 0 处理，保证确定性/边界安全。
        let nan = effective_shot_spread(&stats, Some(sk), f32::NAN);
        assert!((nan - stats.spread).abs() < 1e-6);
        // 单武器单位恒为基础散布。
        let archer_stats = UnitKind::Archer.default_stats();
        assert!((effective_shot_spread(&archer_stats, None, 1.0) - archer_stats.spread).abs() < 1e-6);
    }

    #[test]
    fn horse_archer_short_sword_whiffs_and_keeps_swap_hysteresis() {
        let terrain = FlatTerrain;
        let mut w = SimWorld::new(flat_nav(), SimConfig::default());
        let ha = w.spawn_unit(UnitKind::HorseArcher, TeamId(0), Vec2::new(20.0, 20.0));
        let tgt = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 21.9));
        w.issue_order(&[ha], Order::Hold);
        w.issue_order(&[tgt], Order::SetStance(Stance::HoldFire));
        w.issue_order(&[tgt], Order::Hold);
        let mut started = false;
        for _ in 0..60 {
            w.tick(&terrain);
            let u = &w.units[ha.0 as usize];
            if w.weapon_mode(ha.0 as usize) == WeaponMode::Sword
                && u.attack_phase == AttackPhase::Windup
            {
                started = true;
                break;
            }
        }
        assert!(started, "贴身并完成换武器后应进入短剑前摇");
        let hp_before = w.units[tgt.0 as usize].hp;
        // 命中帧前把目标移到 2.5m：仍在 3.0m 切弓滞回内，但超出短剑 2.0m 射程。
        w.hot_units.pos[tgt.0 as usize] = Vec3::new(20.0, 0.0, 22.5);
        let mut whiffed = false;
        for _ in 0..8 {
            w.tick(&terrain);
            let u = &w.units[ha.0 as usize];
            if u.attack_phase == AttackPhase::Recovery {
                whiffed = true;
                assert_eq!(w.weapon_mode(ha.0 as usize), WeaponMode::Sword);
                break;
            }
        }
        assert!(whiffed, "短剑命中帧超出 2.0m 应挥空并进入 Recovery");
        assert_eq!(w.units[tgt.0 as usize].hp, hp_before, "挥空不应造成伤害");
        assert!(w.units[ha.0 as usize].attack_cooldown > 0.0, "挥空应消耗冷却");
    }

    #[test]
    fn windup_hit_frame_whiffs_when_target_leaves_range() {
        let terrain = FlatTerrain;
        let mut w = SimWorld::new(flat_nav(), SimConfig::default());
        let atk = w.spawn_unit(UnitKind::Swordsman, TeamId(0), Vec2::new(20.0, 20.0));
        let tgt = w.spawn_unit(UnitKind::Swordsman, TeamId(1), Vec2::new(20.0, 21.4));
        w.issue_order(
            &[atk],
            Order::AttackMove {
                target: Vec2::new(20.0, 21.4),
            },
        );
        w.issue_order(&[tgt], Order::SetStance(Stance::HoldFire));
        w.issue_order(&[tgt], Order::Hold);
        let mut started = false;
        for _ in 0..10 {
            w.tick(&terrain);
            if w.units[atk.0 as usize].attack_phase == AttackPhase::Windup {
                started = true;
                break;
            }
        }
        assert!(started, "应进入前摇");
        let hp_before = w.units[tgt.0 as usize].hp;
        // 命中帧前把目标拉开到射程外（仍在自动索敌半径内，避免移动层直接清目标），
        // 模拟目标走位脱离；命中帧重新校验射程失败应挥空。
        w.hot_units.pos[tgt.0 as usize] = Vec3::new(20.0, 0.0, 25.4);
        let mut whiffed = false;
        for _ in 0..10 {
            w.tick(&terrain);
            let u = &w.units[atk.0 as usize];
            if u.attack_phase == AttackPhase::Recovery {
                whiffed = true;
                break;
            }
        }
        assert!(whiffed, "命中帧校验失败后应进入 Recovery（挥空）");
        assert_eq!(
            w.units[tgt.0 as usize].hp, hp_before,
            "命中帧目标已脱离射程不应造成伤害"
        );
        assert!(
            w.units[atk.0 as usize].attack_cooldown > 0.0,
            "挥空仍应消耗攻击冷却"
        );
    }
}
