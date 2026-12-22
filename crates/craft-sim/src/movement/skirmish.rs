use super::super::*;

/// 骑射风筝决策：后撤 / 原地停步（达到 leash 或后撤受阻）/ 正常执行原指令。
#[derive(Copy, Clone, Debug, PartialEq)]
pub(super) enum KiteCommand {
    None,
    Retreat(Vec2),
    Hold,
}

impl SimWorld {
    /// 刷新并评估骑射威胁/风筝决策：返回后撤方向或原地停步（leash 上限/受阻）。
    pub(super) fn update_skirmish_decision(
        &mut self,
        idx: usize,
        active_tick: u64,
        sk: SkirmisherDef,
        scratch: &mut Vec<u32>,
    ) -> KiteCommand {
        let (team, pos2, retreating, next_refresh) = {
            let u = &self.units[idx];
            let special = u.special();
            (
                u.team,
                Vec2::new(u.pos.x, u.pos.z),
                special.is_some_and(|s| s.kite_retreating),
                special.map_or(0, |s| s.next_threat_refresh),
            )
        };
        if active_tick >= next_refresh {
            self.acquire_grid
                .collect_enemies(team, pos2, sk.kite_stop, scratch);
            let mut best: Option<(f32, u32)> = None;
            for &uid in scratch.iter() {
                if uid as usize == idx {
                    continue;
                }
                let Some(v) = self.units.get(uid as usize) else {
                    continue;
                };
                if !v.alive || v.team == team || !v.pos.is_finite() {
                    continue;
                }
                let dx = v.pos.x - pos2.x;
                let dz = v.pos.z - pos2.y;
                let d2 = dx * dx + dz * dz;
                if !d2.is_finite() || d2 > sk.kite_stop * sk.kite_stop {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bd, bid)) => d2 < bd || (d2 == bd && uid < bid),
                };
                if better {
                    best = Some((d2, uid));
                }
            }
            let u = &mut self.units[idx];
            if let Some(special) = u.special_mut() {
                special.skirmish_threat = best.map(|(_, uid)| UnitId(uid));
                special.next_threat_refresh =
                    active_tick.saturating_add(sk.threat_refresh_ticks.max(1));
            }
        }
        let cached = self.units[idx]
            .special()
            .and_then(|special| special.skirmish_threat);
        let mut threat: Option<(UnitId, f32, Vec2)> = None;
        if let Some(tid) = cached
            && let Some(v) = self.units.get(tid.0 as usize)
            && v.alive
            && v.team != team
            && v.pos.is_finite()
        {
            let tp = Vec2::new(v.pos.x, v.pos.z);
            let dist = (tp - pos2).length();
            if dist.is_finite() && dist < sk.kite_stop && (retreating || dist <= sk.kite_start) {
                threat = Some((tid, dist, tp));
            }
        }
        let Some((tid, dist, threat_pos)) = threat else {
            let u = &mut self.units[idx];
            if let Some(special) = u.special_mut() {
                special.skirmish_threat = None;
                special.kite_retreating = false;
                special.kite_blocked = false;
                special.kite_anchor = pos2;
            }
            return KiteCommand::None;
        };
        let (mut retreating, blocked, anchor) = {
            let u = &self.units[idx];
            match u.special() {
                Some(special) => (
                    special.kite_retreating,
                    special.kite_blocked,
                    special.kite_anchor,
                ),
                None => (false, false, pos2),
            }
        };
        if blocked {
            let u = &mut self.units[idx];
            if let Some(special) = u.special_mut() {
                special.skirmish_threat = Some(tid);
                special.kite_retreating = false;
                special.kite_blocked = true;
            }
            return KiteCommand::Hold;
        }
        if dist <= sk.kite_start {
            retreating = true;
        }
        if dist >= sk.kite_stop {
            let u = &mut self.units[idx];
            if let Some(special) = u.special_mut() {
                special.skirmish_threat = None;
                special.kite_retreating = false;
                special.kite_blocked = false;
                special.kite_anchor = pos2;
            }
            return KiteCommand::None;
        }
        if !retreating {
            let u = &mut self.units[idx];
            if let Some(special) = u.special_mut() {
                special.kite_retreating = false;
                special.kite_anchor = pos2;
            }
            return KiteCommand::None;
        }
        if let Some(special) = self.units[idx].special_mut() {
            special.skirmish_threat = Some(tid);
            special.kite_retreating = true;
        }
        if (pos2 - anchor).length() >= sk.leash_radius {
            return KiteCommand::Hold;
        }
        let d = pos2 - threat_pos;
        let len = d.length();
        let away = if len.is_finite() && len > 1e-4 {
            d / len
        } else {
            Vec2::new(1.0, 0.0)
        };
        KiteCommand::Retreat(away)
    }
}
