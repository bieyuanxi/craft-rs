//! 回放日志基础结构（FR-SAVE-02 / P1 预留）：记录场景种子与带 tick 的指令日志。

use serde::{Deserialize, Serialize};

use crate::scene::{OrderConfig, SceneConfig, SceneError, validate_order};

/// 单条回放指令：在指定模拟步对某阵营下达的指令。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayEntry {
    pub tick: u64,
    pub team: u8,
    pub order: OrderConfig,
    /// 选区级指令选中的全局单位 id（`UnitId.0`，排序去重）；空表示对阵营全部存活单位下达。
    #[serde(default)]
    pub unit_ids: Vec<u32>,
}

/// 回放日志：场景标识 + 初始配置摘要 + 指令序列，可序列化为 RON 存档。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayLog {
    pub scene_name: String,
    pub scene_seed: u64,
    pub tick_hz: u32,
    /// 初始场景配置（地图/阵营/部署/LOD/胜利条件）的 64 位 FNV 摘要。
    #[serde(default)]
    pub scene_digest: u64,
    pub entries: Vec<ReplayEntry>,
}

/// 计算场景配置摘要，确保回放绑定录制时的完整初始配置而不只是名称/种子。
pub fn scene_digest(scene: &SceneConfig) -> u64 {
    let text = ron::ser::to_string(scene).unwrap_or_default();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

impl ReplayLog {
    /// 根据场景创建空回放日志。
    pub fn new(scene: &SceneConfig) -> Self {
        Self {
            scene_name: scene.name.clone(),
            scene_seed: scene.seed,
            tick_hz: scene.tick_hz,
            scene_digest: scene_digest(scene),
            entries: Vec::new(),
        }
    }

    /// 创建不绑定场景摘要的空回放日志（用于内嵌演示会战的录制/回放）。
    pub fn new_basic(scene_name: impl Into<String>, seed: u64, tick_hz: u32) -> Self {
        Self {
            scene_name: scene_name.into(),
            scene_seed: seed,
            tick_hz,
            scene_digest: 0,
            entries: Vec::new(),
        }
    }

    /// 追加一条阵营整队指令记录（等价于空选区，兼容旧版回放日志）。
    pub fn record(&mut self, tick: u64, team: u8, order: OrderConfig) {
        self.record_units(tick, team, order, Vec::new());
    }

    /// 追加一条选区级指令记录：`unit_ids` 排序去重后保存，回放时仅作用于这些单位。
    pub fn record_units(
        &mut self,
        tick: u64,
        team: u8,
        order: OrderConfig,
        mut unit_ids: Vec<u32>,
    ) {
        unit_ids.sort_unstable();
        unit_ids.dedup();
        self.entries.push(ReplayEntry {
            tick,
            team,
            order,
            unit_ids,
        });
    }

    /// 序列化为 RON 文本。
    pub fn to_ron(&self) -> Result<String, SceneError> {
        ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default())
            .map_err(|e| SceneError::parse(format!("回放日志序列化失败: {e}")))
    }

    /// 从 RON 文本反序列化。
    pub fn from_ron(source: &str) -> Result<Self, SceneError> {
        ron::from_str::<ReplayLog>(source)
            .map_err(|e| SceneError::parse(format!("回放日志解析失败: {e}")))
    }

    /// 校验回放日志与场景一致：场景标识/种子/步频匹配、指令按 tick 非递减、
    /// 阵营已声明且目标字段在场景地图与单位范围内。
    pub fn validate(&self, scene: &SceneConfig) -> Result<(), SceneError> {
        if self.scene_name != scene.name {
            return Err(SceneError::new(
                "replay.scene_name",
                format!(
                    "回放日志场景 `{}` 与当前场景 `{}` 不一致",
                    self.scene_name, scene.name
                ),
            ));
        }
        if self.scene_seed != scene.seed {
            return Err(SceneError::new(
                "replay.scene_seed",
                format!(
                    "回放日志种子 {} 与当前场景种子 {} 不一致",
                    self.scene_seed, scene.seed
                ),
            ));
        }
        if self.tick_hz != scene.tick_hz {
            return Err(SceneError::new(
                "replay.tick_hz",
                format!(
                    "回放日志步频 {}Hz 与当前场景 {}Hz 不一致",
                    self.tick_hz, scene.tick_hz
                ),
            ));
        }
        let expected_digest = scene_digest(scene);
        if self.scene_digest == 0 {
            return Err(SceneError::new(
                "replay.scene_digest",
                "回放日志缺少场景配置摘要（旧格式），请重新录制",
            ));
        }
        if self.scene_digest != expected_digest {
            return Err(SceneError::new(
                "replay.scene_digest",
                format!(
                    "回放日志场景配置摘要 0x{:016x} 与当前场景 0x{:016x} 不一致（地图/阵营/部署/LOD/胜利条件已变更）",
                    self.scene_digest, expected_digest
                ),
            ));
        }
        let total_units: u64 = scene
            .deployments
            .iter()
            .map(|d| u64::from(d.squads_x) * u64::from(d.squads_z) * u64::from(d.count))
            .sum();
        let map_x = scene.map.size_x as f32;
        let map_z = scene.map.size_z as f32;
        let mut last_tick = 0u64;
        for (i, entry) in self.entries.iter().enumerate() {
            if i > 0 && entry.tick < last_tick {
                return Err(SceneError::new(
                    format!("replay.entries[{i}].tick"),
                    format!(
                        "回放指令 tick 必须非递减：{} 出现在 {} 之后",
                        entry.tick, last_tick
                    ),
                ));
            }
            last_tick = entry.tick;
            if !scene.teams.iter().any(|t| t.id == entry.team) {
                return Err(SceneError::new(
                    format!("replay.entries[{i}].team"),
                    format!("回放指令引用未声明阵营 id {}", entry.team),
                ));
            }
            validate_order(
                &entry.order,
                &format!("replay.entries[{i}].order"),
                map_x,
                map_z,
                total_units,
            )?;
            for &unit_id in &entry.unit_ids {
                if u64::from(unit_id) >= total_units {
                    return Err(SceneError::new(
                        format!("replay.entries[{i}].unit_ids"),
                        format!(
                            "回放指令选区单位 id {unit_id} 超出已生成单位总数 {total_units}"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_roundtrip_preserves_entries() {
        let scene = SceneConfig {
            name: "回放测试".into(),
            seed: 123,
            tick_hz: 32,
            ..SceneConfig::default()
        };
        let mut log = ReplayLog::new(&scene);
        log.record(0, 0, OrderConfig::AttackMove(10.0, 20.0));
        log.record(120, 0, OrderConfig::Hold);
        log.record(240, 1, OrderConfig::SetStance(crate::scene::StanceConfig::Defensive));
        log.record_units(300, 1, OrderConfig::Move(30.0, 40.0), vec![5, 2, 5]);
        let text = log.to_ron().expect("serialize replay");
        let decoded = ReplayLog::from_ron(&text).expect("deserialize replay");
        assert_eq!(decoded, log);
        assert_eq!(decoded.entries.len(), 4);
        assert_eq!(decoded.scene_seed, 123);
        assert_eq!(decoded.entries[0].tick, 0);
        assert!(decoded.entries[0].unit_ids.is_empty());
        assert_eq!(decoded.entries[3].unit_ids, vec![2, 5]);

        // 旧日志缺少 unit_ids 字段时按空选区（整队指令）兼容解析。
        let legacy = r#"(
            scene_name: "回放测试",
            scene_seed: 123,
            tick_hz: 32,
            scene_digest: 0,
            entries: [
                (tick: 0, team: 0, order: Hold),
            ],
        )"#;
        let decoded_legacy =
            ReplayLog::from_ron(legacy).expect("legacy replay with default unit_ids");
        assert!(decoded_legacy.entries[0].unit_ids.is_empty());
    }

    #[test]
    fn validate_rejects_mismatch_and_bad_entries() {
        let ron = r#"
SceneConfig(
    name: "回放校验",
    seed: 123,
    tick_hz: 20,
    map: MapConfig(seed: 1, size_x: 64, size_z: 64, max_height: 32, base_height: 8.0, hill_amplitude: 1.0),
    teams: [
        TeamConfig(id: 0, name: "蓝方", color: (0.2, 0.4, 0.9)),
        TeamConfig(id: 1, name: "红方", color: (0.9, 0.2, 0.2)),
    ],
    deployments: [
        DeploymentConfig(
            team: 0, kind: Swordsman, formation: Line, count: 2,
            squads_x: 1, squads_z: 1, origin: (10.0, 10.0), stride: (1.0, 1.0), order: Hold,
        ),
        DeploymentConfig(
            team: 1, kind: Swordsman, formation: Line, count: 2,
            squads_x: 1, squads_z: 1, origin: (40.0, 40.0), stride: (1.0, 1.0), order: Hold,
        ),
    ],
)
"#;
        let scene = crate::scene::parse_scene(ron).expect("scene parses");
        let mut log = ReplayLog::new(&scene);
        log.record(0, 0, OrderConfig::AttackMove(20.0, 20.0));
        log.record(5, 1, OrderConfig::Hold);
        log.validate(&scene).expect("valid log");

        let mut bad = log.clone();
        bad.scene_name = "其他".into();
        assert!(bad.validate(&scene).unwrap_err().to_string().contains("场景"));

        let mut bad = log.clone();
        bad.scene_seed = 999;
        assert!(bad.validate(&scene).is_err());

        let mut bad = log.clone();
        bad.entries[0].tick = 10;
        assert!(bad.validate(&scene).unwrap_err().to_string().contains("非递减"));

        let mut bad = log.clone();
        bad.entries[0].team = 7;
        assert!(bad.validate(&scene).unwrap_err().to_string().contains("阵营"));

        let mut bad = log.clone();
        bad.entries[0].order = OrderConfig::Move(999.0, 5.0);
        assert!(bad.validate(&scene).is_err());

        let mut bad = log.clone();
        bad.entries[0].unit_ids = vec![4];
        assert!(bad.validate(&scene).unwrap_err().to_string().contains("选区单位"));
        log.record_units(6, 0, OrderConfig::Hold, vec![0, 3]);
        log.validate(&scene).expect("selection units in range");

        // 同名/同种子但初始配置变化必须被摘要校验拦截。
        let mut changed_scene = scene.clone();
        changed_scene.map.hill_amplitude = 3.5;
        let err = log.validate(&changed_scene).unwrap_err().to_string();
        assert!(err.contains("摘要"), "err={err}");

        // 旧格式（缺少摘要）必须拒绝而非静默通过。
        let mut legacy = log.clone();
        legacy.scene_digest = 0;
        assert!(legacy.validate(&scene).unwrap_err().to_string().contains("摘要"));
    }
}
