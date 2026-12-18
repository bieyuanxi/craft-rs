//! 回放日志基础结构（FR-SAVE-02 / P1 预留）：记录场景种子与带 tick 的指令日志。

use serde::{Deserialize, Serialize};

use crate::scene::{OrderConfig, SceneConfig, SceneError};

/// 单条回放指令：在指定模拟步对某阵营下达的指令。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayEntry {
    pub tick: u64,
    pub team: u8,
    pub order: OrderConfig,
}

/// 回放日志：场景标识 + 初始配置摘要 + 指令序列，可序列化为 RON 存档。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayLog {
    pub scene_name: String,
    pub scene_seed: u64,
    pub tick_hz: u32,
    pub entries: Vec<ReplayEntry>,
}

impl ReplayLog {
    /// 根据场景创建空回放日志。
    pub fn new(scene: &SceneConfig) -> Self {
        Self {
            scene_name: scene.name.clone(),
            scene_seed: scene.seed,
            tick_hz: scene.tick_hz,
            entries: Vec::new(),
        }
    }

    /// 追加一条指令记录。
    pub fn record(&mut self, tick: u64, team: u8, order: OrderConfig) {
        self.entries.push(ReplayEntry { tick, team, order });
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_roundtrip_preserves_entries() {
        let scene = SceneConfig {
            name: "回放测试".into(),
            seed: 123,
            tick_hz: 20,
            ..SceneConfig::default()
        };
        let mut log = ReplayLog::new(&scene);
        log.record(0, 0, OrderConfig::AttackMove(10.0, 20.0));
        log.record(120, 0, OrderConfig::Hold);
        log.record(240, 1, OrderConfig::SetStance(crate::scene::StanceConfig::Defensive));
        let text = log.to_ron().expect("serialize replay");
        let decoded = ReplayLog::from_ron(&text).expect("deserialize replay");
        assert_eq!(decoded, log);
        assert_eq!(decoded.entries.len(), 3);
        assert_eq!(decoded.scene_seed, 123);
        assert_eq!(decoded.entries[0].tick, 0);
    }
}
