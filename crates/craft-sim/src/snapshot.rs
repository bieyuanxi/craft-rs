use super::*;
use crate::util::{lerp_angle, squad_lod_phase};

/// 渲染快照：单位。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnitSnapshot {
    pub id: UnitId,
    pub team: TeamId,
    pub kind: UnitKind,
    /// 脚底中心世界坐标（Y 为地表高度）。
    pub pos: Vec3,
    /// 水平朝向弧度：前向 = (sin(yaw), 0, cos(yaw))。
    pub yaw: f32,
    pub hp_ratio: f32,
    /// 士气（0..=1，独立单位为 1）。
    pub morale: f32,
    pub state: UnitState,
    /// 距上次攻击经过的秒数（仅用于表现层攻击动作；冷却结束/未攻击时为 +∞）。
    pub attack_elapsed: f32,
    /// 骑兵冲锋值（0..=1；非骑兵恒为 0），用于表现层冲锋前倾/压枪姿态。
    pub charge: f32,
    /// 最近一次弹道发射的实际俯仰角（弧度，向上为正；未发射/近战为 0）。
    pub aim_pitch: f32,
}

/// 渲染快照：投射物。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectileSnapshot {
    pub kind: ProjectileKind,
    pub team: TeamId,
    pub pos: Vec3,
    pub velocity: Vec3,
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
        }
    }
}

impl SimWorld {
    /// 按配置配额为小队分配模拟 LOD 更新步长（L0=1 / L1=2 / L2=4）。
    /// 配额按阵营均分（各阵营独立累计 L0/L1 名额）并整队分配，保证双方配额公平且结果确定；
    /// 未设置配额（默认 u32::MAX）时全部保持 L0。部署完成后调用，并随伤亡周期重平衡。
    pub fn assign_simulation_lod(&mut self) {
        let old_strides: Vec<u8> = self.squads.iter().map(|sq| sq.lod_stride).collect();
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
            let old = old_strides.get(idx).copied().unwrap_or(1).max(1);
            let new = new_strides.get(idx).copied().unwrap_or(1).max(1);
            u.lod_stride = new;
            u.lod_phase = new_phases.get(idx).copied().unwrap_or(0);
            if old != new {
                u.lod_prev_pos = u.pos;
                u.lod_cur_pos = u.pos;
                u.lod_prev_yaw = u.yaw;
                u.lod_cur_yaw = u.yaw;
            }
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

    /// 在 LOD 活跃 tick 末尾记录单位本步的渲染平滑边界（供 `units_snapshot` 跨 stride 插值）。
    pub(crate) fn update_lod_snapshot_bounds(&mut self) {
        let elapsed = self.tick_index;
        if elapsed == 0 {
            return;
        }
        let processed_tick = elapsed - 1;
        for idx in 0..self.units.len() {
            let u = &self.units[idx];
            if !u.alive {
                continue;
            }
            let stride = u.lod_stride.max(1) as u64;
            // 模拟 LOD 步长恒为 2 的幂（1/2/4），用位掩码替代按单位取模。
            if stride <= 1 || (processed_tick & (stride - 1)) != u.lod_phase as u64 {
                continue;
            }
            let u = &mut self.units[idx];
            u.lod_prev_pos = u.lod_cur_pos;
            u.lod_prev_yaw = u.lod_cur_yaw;
            u.lod_cur_pos = u.pos;
            u.lod_cur_yaw = u.yaw;
        }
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

    /// 存活单位按兵种统计：`[剑士, 弓手, 骑兵, 炮兵, 抛射弓手, 长矛兵]`。
    pub fn alive_kind_counts(&self) -> [usize; 6] {
        let mut counts = [0usize; 6];
        for u in &self.units {
            if !u.alive {
                continue;
            }
            let idx = match u.kind {
                UnitKind::Swordsman => 0,
                UnitKind::Archer => 1,
                UnitKind::Cavalry => 2,
                UnitKind::Cannon => 3,
                UnitKind::HighArcArcher => 4,
                UnitKind::Spearman => 5,
            };
            counts[idx] += 1;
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

    /// 已知所有阵营的统计（按 TeamId 升序）。
    pub fn all_team_stats(&self) -> Vec<(TeamId, TeamStats)> {
        self.teams
            .iter()
            .map(|(team, stats)| (*team, *stats))
            .collect()
    }

    /// 覆盖写入所有存活单位快照（`out` 先 clear，按 UnitId 升序）。
    pub fn units_snapshot(&self, out: &mut Vec<UnitSnapshot>) {
        out.clear();
        out.reserve(self.alive_unit_count);
        for (idx, u) in self.units.iter().enumerate() {
            if !u.alive {
                continue;
            }
            let hp_ratio = if u.stats.max_hp > 0.0 && u.stats.max_hp.is_finite() {
                (u.hp / u.stats.max_hp).clamp(0.0, 1.0)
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
            let interval = u.stats.attack_interval;
            let attack_elapsed = if u.attack_cooldown > 0.0 && interval.is_finite() && interval > 0.0
            {
                (interval - u.attack_cooldown).clamp(0.0, interval)
            } else {
                f32::INFINITY
            };
            // LOD 降频单位按 stride 周期的更新边界做线性插值，使渲染快照每 tick 平滑推进，
            // 避免移动在 L2 档每 4 tick 才更新一次导致画面阶梯式卡顿。
            let (pos, yaw) = if u.lod_stride > 1 {
                let stride = u.lod_stride as u64;
                let elapsed = self.tick_index;
                let first_update = u.lod_phase as u64 + 1;
                if elapsed < first_update {
                    (u.lod_cur_pos, u.lod_cur_yaw)
                } else {
                    let age = (elapsed - first_update) % stride;
                    let t = age as f32 / stride as f32;
                    (
                        u.lod_prev_pos.lerp(u.lod_cur_pos, t),
                        lerp_angle(u.lod_prev_yaw, u.lod_cur_yaw, t),
                    )
                }
            } else {
                (u.pos, u.yaw)
            };
            out.push(UnitSnapshot {
                id: UnitId(idx as u32),
                team: u.team,
                kind: u.kind,
                pos,
                yaw,
                hp_ratio,
                morale,
                state: u.state,
                attack_elapsed,
                charge: if matches!(u.kind, UnitKind::Cavalry | UnitKind::Spearman) {
                    u.charge.clamp(0.0, 1.0)
                } else {
                    0.0
                },
                aim_pitch: if u.aim_pitch.is_finite() {
                    u.aim_pitch
                } else {
                    0.0
                },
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
                pos: p.pos,
                velocity: p.velocity,
            });
        }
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
