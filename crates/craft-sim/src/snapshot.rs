use super::*;
use crate::tuning::*;
use crate::util::squad_lod_phase;
use crate::{WeaponMode};

/// 权威模拟快照：仅包含模拟状态与必要的 LOD 元数据，不包含表现层平滑/动画计时。
///
/// 表现层（craft-app 的投影层）基于本快照历史做跨 tick 插值，并从投射物快照推导瞄准角等提示。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimSnapshot {
    pub id: UnitId,
    pub team: TeamId,
    pub kind: UnitKind,
    /// 脚底中心世界坐标（Y 为地表高度），权威模拟位置。
    pub pos: Vec3,
    /// 水平朝向弧度：前向 = (sin(yaw), 0, cos(yaw))。
    pub yaw: f32,
    pub hp_ratio: f32,
    /// 士气（0..=1，独立单位为 1）。
    pub morale: f32,
    pub state: UnitState,
    /// 攻击冷却剩余秒数（权威玩法计时，供投影层推导攻击动画进度）。
    pub attack_cooldown: f32,
    /// 普通攻击阶段（Idle / Windup / Recovery）。
    pub attack_phase: AttackPhase,
    /// 近战前摇进度（0..=1；仅 Windup 阶段有效，其他阶段为 0）。
    pub windup_progress: f32,
    /// 冲锋值（0..=1，权威玩法状态，同时供投影层生成表现提示）。
    pub charge: f32,
    /// 玫瑰骑士旋转大剑技能进度（0..=1；未在旋转时为 0），供表现层播放旋转大剑动作。
    pub spin_progress: f32,
    /// 当前武器模式（弓/短剑；单武器单位恒为默认 Bow）。
    pub weapon_mode: WeaponMode,
    /// 换武器过渡进度（0..=1；未换武器为 0）。
    pub weapon_swap_progress: f32,
    /// 灼烧剩余时间比例（0..=1；未灼烧为 0）。
    pub burn_ratio: f32,
    /// 模拟 LOD 更新步长（1/2/4）与错峰相位，供表现层投影平滑。
    pub lod_stride: u8,
    pub lod_phase: u8,
}

/// 渲染快照：投射物。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectileSnapshot {
    pub kind: ProjectileKind,
    pub team: TeamId,
    /// 发射者单位 id 与兵种（供投影层关联瞄准角提示与调试）。
    pub owner: UnitId,
    pub attacker: UnitKind,
    pub pos: Vec3,
    pub velocity: Vec3,
    /// 发射瞬间的权威俯仰角（弧度，向上为正，向下为负；已包含散布扰动后的实际方向）。
    /// 投影层直接使用该值，避免从飞行中的速度反推时丢失下射符号。
    pub launch_pitch: f32,
}

/// 渲染快照：地面火场。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FirePatchSnapshot {
    pub pos: Vec3,
    pub radius: f32,
    /// 剩余燃烧时间（秒）。
    pub remaining: f32,
    pub owner_team: TeamId,
    /// 确定性视觉种子（不参与伤害结算）。
    pub seed: u32,
}

/// 模拟向玩法/表现层发出的事件。
#[derive(Clone, Debug, PartialEq)]
pub enum SimEvent {
    UnitDied {
        id: UnitId,
        team: TeamId,
        kind: UnitKind,
        pos: Vec3,
    },
    Impact {
        pos: Vec3,
        kind: ProjectileKind,
    },
    Explosion {
        pos: Vec3,
        radius: f32,
    },
    /// 火油罐落地生成火场事件（不伴随地形爆炸）。
    FireIgnited {
        pos: Vec3,
        radius: f32,
    },
    /// 单位开火事件：携带发射者与权威发射俯仰角（含符号）。
    /// 用于覆盖弹丸在发射同一 tick 即命中/销毁、未出现在投射物快照中的场景。
    Shot {
        owner: UnitId,
        launch_pitch: f32,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TeamStats {
    pub initial: usize,
    pub alive: usize,
    pub casualties: usize,
}

/// 模拟内部实体容器规模快照（浸泡测试泄漏检测）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SimSlotCounts {
    pub unit_slots: usize,
    pub squad_slots: usize,
    pub projectile_slots: usize,
    pub flow_cache_entries: usize,
}

#[derive(Clone, Debug)]
pub struct SimConfig {
    pub tick_hz: u32,
    pub gravity: f32,
    /// 群体分离强度系数。
    pub separation_strength: f32,
    /// 投射物最大存活时间（秒）。
    pub max_projectile_time: f32,
    /// 模拟 LOD L0 精细更新单位配额（默认不限制，保持单测/小场景全量精细）。
    pub l0_quota: u32,
    /// 模拟 LOD L1 简化更新单位配额（在 L0 之外，按小队粒度分配）。
    pub l1_quota: u32,
    /// 火场是否伤害友军与释放者自身（默认 false，仅伤害敌方）。
    pub fire_friendly_fire: bool,
    /// 同时存在的火场上限（超限丢弃新火场，仍结算初始爆燃）。
    pub max_fire_patches: usize,
    /// 阶段并行物理 worker 数（`Some(1/2/4/8)` 显式配置；`None` 时读取环境变量
    /// `CRAFT_SIM_WORKERS`，未设置则默认 4）。仅影响物理线程调度，不影响模拟结果与 state_hash。
    pub parallel_workers: Option<usize>,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            tick_hz: craft_core::DEFAULT_TICK_HZ,
            gravity: 9.8,
            separation_strength: 1.0,
            max_projectile_time: 12.0,
            l0_quota: u32::MAX,
            l1_quota: u32::MAX,
            fire_friendly_fire: false,
            max_fire_patches: 256,
            parallel_workers: None,
        }
    }
}

impl SimWorld {
    /// 按配置配额为小队分配模拟 LOD 更新步长（L0=1 / L1=2 / L2=4）。
    /// 配额按阵营均分（各阵营独立累计 L0/L1 名额）并整队分配，保证双方配额公平且结果确定；
    /// 未设置配额（默认 u32::MAX）时全部保持 L0。部署完成后调用，并随伤亡周期重平衡。
    pub fn assign_simulation_lod(&mut self) {
        for sq in &mut self.squads {
            sq.lod_stride = 1;
        }
        let l0_quota = self.config.l0_quota as usize;
        let l1_quota = self.config.l1_quota as usize;
        if self.config.l0_quota == u32::MAX && self.config.l1_quota == u32::MAX {
            return;
        }
        let mut per_team: BTreeMap<TeamId, Vec<(usize, usize)>> = BTreeMap::new();
        for (sid, sq) in self.squads.iter().enumerate() {
            let alive = sq
                .members
                .iter()
                .filter(|id| {
                    self.units
                        .get(id.0 as usize)
                        .map(|u| u.alive)
                        .unwrap_or(false)
                })
                .count();
            if alive > 0 {
                per_team.entry(sq.team).or_default().push((sid, alive));
            }
        }
        let team_count = per_team.len().max(1);
        let team_l0 = l0_quota / team_count;
        let team_l1 = l1_quota / team_count;
        for list in per_team.values() {
            let mut used_l0 = 0usize;
            let mut used_l1 = 0usize;
            for &(sid, alive) in list {
                let stride = if used_l0.saturating_add(alive) <= team_l0 {
                    used_l0 += alive;
                    1
                } else if used_l1.saturating_add(alive) <= team_l1 {
                    used_l1 += alive;
                    LOD_L1_STRIDE
                } else {
                    LOD_L2_STRIDE
                };
                self.squads[sid].lod_stride = stride;
            }
        }
        let new_strides: Vec<u8> = self.squads.iter().map(|sq| sq.lod_stride.max(1)).collect();
        let new_phases: Vec<u8> = self
            .squads
            .iter()
            .enumerate()
            .map(|(sid, sq)| {
                squad_lod_phase(SquadId(sid as u32), sq.lod_stride.max(1) as u64) as u8
            })
            .collect();
        for u in &mut self.units {
            let Some(sid) = u.squad else {
                continue;
            };
            let idx = sid.0 as usize;
            u.lod_stride = new_strides.get(idx).copied().unwrap_or(1).max(1);
            u.lod_phase = new_phases.get(idx).copied().unwrap_or(0);
        }
    }

    /// 当前存活单位的模拟 LOD 分布：`[L0, L1, L2]`。
    pub fn sim_lod_counts(&self) -> [usize; 3] {
        let mut counts = [0usize; 3];
        for u in &self.units {
            if !u.alive {
                continue;
            }
            let stride = u
                .squad
                .and_then(|sid| self.squads.get(sid.0 as usize))
                .map(|sq| sq.lod_stride)
                .unwrap_or(1);
            let idx = match stride {
                1 => 0,
                LOD_L1_STRIDE => 1,
                _ => 2,
            };
            counts[idx] += 1;
        }
        counts
    }

    /// 小队当前士气（0..=1）；无效小队返回 None。
    pub fn squad_morale(&self, squad: SquadId) -> Option<f32> {
        self.squads.get(squad.0 as usize).map(|sq| sq.morale)
    }

    /// 小队是否正在溃逃；无效小队返回 None。
    pub fn squad_is_routing(&self, squad: SquadId) -> Option<bool> {
        self.squads.get(squad.0 as usize).map(|sq| sq.routing)
    }

    /// 当前处于溃逃状态且仍有存活成员的小队数量（用于基准报告与 UI）。
    pub fn routing_squad_count(&self) -> usize {
        self.squads
            .iter()
            .filter(|sq| {
                sq.routing
                    && sq.members.iter().any(|id| {
                        self.units
                            .get(id.0 as usize)
                            .map(|u| u.alive)
                            .unwrap_or(false)
                    })
            })
            .count()
    }

    /// 存活单位按兵种统计：`[剑士, 弓手, 骑兵, 炮兵, 抛射弓手, 长矛兵, 玫瑰骑士, 弓骑兵, 火油投手]`。
    pub fn alive_kind_counts(&self) -> [usize; UnitKind::COUNT] {
        let mut counts = [0usize; UnitKind::COUNT];
        for u in &self.units {
            if !u.alive {
                continue;
            }
            counts[u.kind.index()] += 1;
        }
        counts
    }

    /// 存活单位按状态统计：`[Idle, Moving, Attacking, Routing, Dead]`（仅存活单位，Dead 槽恒 0）。
    pub fn alive_state_counts(&self) -> [usize; 5] {
        let mut counts = [0usize; 5];
        for u in &self.units {
            if !u.alive {
                continue;
            }
            let idx = match u.state {
                UnitState::Idle => 0,
                UnitState::Moving => 1,
                UnitState::Attacking => 2,
                UnitState::Routing => 3,
                UnitState::Dead => 4,
            };
            counts[idx] += 1;
        }
        counts
    }

    /// 当前处于溃逃状态且存活的单位数量。
    pub fn routing_unit_count(&self) -> usize {
        self.squads
            .iter()
            .filter(|sq| sq.routing)
            .flat_map(|sq| sq.members.iter())
            .filter(|id| {
                self.units
                    .get(id.0 as usize)
                    .map(|u| u.alive)
                    .unwrap_or(false)
            })
            .count()
    }

    /// 返回该小队当前存活成员（按 UnitId 升序）。
    pub fn squad_members(&self, squad: SquadId) -> Vec<UnitId> {
        let Some(sq) = self.squads.get(squad.0 as usize) else {
            return Vec::new();
        };
        sq.members
            .iter()
            .copied()
            .filter(|id| {
                self.units
                    .get(id.0 as usize)
                    .map(|u| u.alive)
                    .unwrap_or(false)
            })
            .collect()
    }

    pub fn squad_count(&self) -> usize {
        self.squads.len()
    }

    /// 当前存活单位数（死亡槽位保持稳定但不计入）。
    pub fn unit_count(&self) -> usize {
        self.alive_unit_count
    }

    /// 单位当前世界坐标（存活）；无效/已死亡返回 None。
    pub fn unit_position(&self, id: UnitId) -> Option<Vec3> {
        let u = self.units.get(id.0 as usize)?;
        if !u.alive {
            return None;
        }
        Some(u.pos)
    }

    /// 单位当前动量向量（质量 × 速度的等效值；无效/已死亡返回 None）。
    pub fn unit_momentum(&self, id: UnitId) -> Option<Vec2> {
        let u = self.units.get(id.0 as usize)?;
        u.alive.then_some(u.momentum)
    }

    /// 单位当前撞击失调值（0..=1；无效/已死亡返回 None）。
    pub fn unit_stagger(&self, id: UnitId) -> Option<f32> {
        let u = self.units.get(id.0 as usize)?;
        u.alive.then_some(u.stagger)
    }

    /// 指定单位的当前有效指令（单兵独立指令优先，否则小队指令/独立单位指令）。
    pub fn unit_order(&self, id: UnitId) -> Option<&Order> {
        let u = self.units.get(id.0 as usize)?;
        if !u.alive {
            return None;
        }
        if u.manual_order || u.squad.is_none() {
            return u.order.as_ref();
        }
        let sid = u.squad?;
        self.squads
            .get(sid.0 as usize)
            .and_then(|sq| sq.order.as_ref())
    }

    /// 指定单位的当前有效姿态（单兵姿态覆盖 > 小队姿态 > 自身姿态）。
    pub fn unit_stance(&self, id: UnitId) -> Option<Stance> {
        let u = self.units.get(id.0 as usize)?;
        u.alive.then(|| u.effective_stance(&self.squads))
    }

    /// 指定单位是否处于单兵独立控制（存在独立指令或独立姿态覆盖）。
    pub fn unit_is_individually_controlled(&self, id: UnitId) -> Option<bool> {
        let u = self.units.get(id.0 as usize)?;
        u.alive
            .then_some(u.manual_order || u.manual_stance.is_some())
    }

    /// 指定阵营的全部存活单位 id（按 UnitId 升序），供后台模拟线程展开整队指令。
    pub fn alive_unit_ids_for_team(&self, team: TeamId) -> Vec<UnitId> {
        self.units
            .iter()
            .enumerate()
            .filter_map(|(idx, u)| {
                (u.alive && u.team == team).then_some(UnitId(idx as u32))
            })
            .collect()
    }

    /// 查询存活单位所属阵营（已阵亡/不存在返回 None）。
    pub fn unit_team(&self, id: UnitId) -> Option<TeamId> {
        let u = self.units.get(id.0 as usize)?;
        if u.alive { Some(u.team) } else { None }
    }

    pub fn team_stats(&self, team: TeamId) -> TeamStats {
        self.teams.get(&team).copied().unwrap_or_default()
    }

    /// 覆盖写入已知所有阵营的统计（`out` 先 clear，按 TeamId 升序），复用调用方缓冲。
    pub fn all_team_stats_into(&self, out: &mut Vec<(TeamId, TeamStats)>) {
        out.clear();
        out.extend(self.teams.iter().map(|(team, stats)| (*team, *stats)));
    }

    /// 已知所有阵营的统计（按 TeamId 升序）。
    pub fn all_team_stats(&self) -> Vec<(TeamId, TeamStats)> {
        let mut out = Vec::with_capacity(self.teams.len());
        self.all_team_stats_into(&mut out);
        out
    }

    /// 覆盖写入所有存活单位的权威模拟快照（`out` 先 clear，按 UnitId 升序）。
    /// 不包含表现层平滑/动画计时字段；这些由 craft-app 投影层根据本快照历史生成。
    pub fn units_snapshot(&self, out: &mut Vec<SimSnapshot>) {
        out.clear();
        out.reserve(self.alive_unit_count);
        // 灼烧列表与单位列表同为按 UnitId 升序：顺序归并读取，避免对每个存活单位查侧表。
        let mut burn_iter = self.burning_units.iter().copied().peekable();
        for (idx, u) in self.units.iter().enumerate() {
            if !u.alive {
                continue;
            }
            let uid = idx as u32;
            let mut burn_ticks = 0u32;
            while let Some(&burn_uid) = burn_iter.peek() {
                if burn_uid < uid {
                    burn_iter.next();
                    continue;
                }
                if burn_uid == uid {
                    burn_iter.next();
                    burn_ticks = self
                        .burning_states
                        .get(&burn_uid)
                        .map_or(0, |state| state.ticks_remaining);
                }
                break;
            }
            let max_hp = u.stats().max_hp;
            let hp_ratio = if max_hp > 0.0 && max_hp.is_finite() {
                (u.hp / max_hp).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let morale = match u.squad {
                Some(sid) => self
                    .squads
                    .get(sid.0 as usize)
                    .map(|sq| sq.morale)
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0),
                None => 1.0,
            };
            let spin_timer = if u.kind == UnitKind::RoseKnight {
                self.rose_states
                    .get(&uid)
                    .map_or(0.0, |state| state.spin_timer)
            } else {
                0.0
            };
            let (weapon_mode, weapon_swap_progress) = if u.kind == UnitKind::HorseArcher {
                self.horse_archer_states
                    .get(&uid)
                    .map_or((WeaponMode::Bow, 0.0), |state| {
                        let progress = if state.weapon_swap_timer > 0.0
                            && state.weapon_swap_total > 0.0
                        {
                            (1.0 - state.weapon_swap_timer / state.weapon_swap_total)
                                .clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        (state.weapon_mode, progress)
                    })
            } else {
                (WeaponMode::Bow, 0.0)
            };
            out.push(SimSnapshot {
                id: UnitId(uid),
                team: u.team,
                kind: u.kind,
                pos: u.pos,
                yaw: u.yaw,
                hp_ratio,
                morale,
                state: u.state,
                attack_cooldown: u.attack_cooldown,
                attack_phase: u.attack_phase,
                windup_progress: if u.attack_phase == AttackPhase::Windup && u.windup_total > 0.0 {
                    (1.0 - u.windup_timer / u.windup_total).clamp(0.0, 1.0)
                } else {
                    0.0
                },
                charge: u.charge.clamp(0.0, 1.0),
                spin_progress: if spin_timer > 0.0 {
                    let duration = u
                        .kind
                        .def()
                        .special
                        .and_then(|special| special.spin)
                        .map_or(ROSE_SPIN_DURATION, |spin| spin.duration);
                    (1.0 - spin_timer / duration).clamp(0.0, 1.0)
                } else {
                    0.0
                },
                weapon_mode,
                weapon_swap_progress,
                burn_ratio: if burn_ticks > 0 {
                    let linger = self.fire_burn_linger_ticks().max(1) as f32;
                    (burn_ticks as f32 / linger).clamp(0.0, 1.0)
                } else {
                    0.0
                },
                lod_stride: u.lod_stride.max(1),
                lod_phase: u.lod_phase,
            });
        }
    }

    /// 覆盖写入所有活跃投射物快照。
    pub fn projectiles_snapshot(&self, out: &mut Vec<ProjectileSnapshot>) {
        out.clear();
        for p in &self.projectiles {
            if !p.alive {
                continue;
            }
            out.push(ProjectileSnapshot {
                kind: p.kind,
                team: p.team,
                owner: p.owner,
                attacker: p.attacker,
                pos: p.pos,
                velocity: p.velocity,
                launch_pitch: p.launch_pitch,
            });
        }
    }

    /// 覆盖写入所有活跃地面火场快照（按创建顺序）。
    pub fn fire_patches_snapshot(&self, out: &mut Vec<FirePatchSnapshot>) {
        out.clear();
        let hz = self.config.tick_hz.max(1) as f32;
        out.extend(self.fire_patches.iter().map(|p| FirePatchSnapshot {
            pos: p.pos,
            radius: p.radius,
            remaining: p.remaining_ticks as f32 / hz,
            owner_team: p.owner_team,
            seed: p.seed,
        }));
    }

    /// 当前活跃火场数量。
    pub fn fire_patch_count(&self) -> usize {
        self.fire_patches.len()
    }

    /// 取出自上次调用以来的事件并清空（`out` 先 clear）。
    pub fn drain_events(&mut self, out: &mut Vec<SimEvent>) {
        out.clear();
        out.append(&mut self.events);
    }

    /// 当前活跃投射物数量。
    pub fn projectile_count(&self) -> usize {
        self.projectiles.iter().filter(|p| p.alive).count()
    }

    /// 实体槽位/容器规模快照（浸泡泄漏检测用）。
    pub fn slot_counts(&self) -> SimSlotCounts {
        SimSlotCounts {
            unit_slots: self.units.len(),
            squad_slots: self.squads.len(),
            projectile_slots: self.projectiles.len(),
            flow_cache_entries: self.flow_cache.len(),
        }
    }

    /// 重建并核对空间索引（空间哈希与索敌网格）与当前单位状态一致。
    /// 返回不一致项；空表示通过。该检查会刷新索引到当前存活单位。
    pub fn verify_spatial_indices(&mut self) -> Vec<String> {
        self.rebuild_spatial();
        self.rebuild_acquire_grid();
        let mut errors = Vec::new();
        let alive = self.alive_unit_count;
        if self.spatial.len() != alive {
            errors.push(format!(
                "空间哈希条目 {} 与存活单位 {} 不一致",
                self.spatial.len(),
                alive
            ));
        }
        if self.acquire_grid.total() != alive {
            errors.push(format!(
                "索敌网格条目 {} 与存活单位 {} 不一致",
                self.acquire_grid.total(),
                alive
            ));
        }
        let mut out = std::mem::take(&mut self.scratch_ids);
        let radius = self.spatial.cell_size().max(0.5);
        let mut checked = 0usize;
        for (idx, u) in self.units.iter().enumerate() {
            if !u.alive || idx % 97 != 0 {
                continue;
            }
            if checked >= 32 {
                break;
            }
            checked += 1;
            out.clear();
            self.spatial
                .query_radius(Vec2::new(u.pos.x, u.pos.z), radius, &mut out);
            if !out.contains(&(idx as u32)) {
                errors.push(format!("空间哈希未命中存活单位 {idx}"));
            }
        }
        self.scratch_ids = out;
        errors
    }
}
