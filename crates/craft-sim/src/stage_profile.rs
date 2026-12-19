//! 模拟单步分阶段耗时采样（仅用于无头基准与性能分析，默认关闭）。

/// 单步各阶段耗时（毫秒）。
///
/// 阶段划分与 `SimWorld::tick` 的执行顺序一致：
/// - `ai_ms`：分层 AI 决策与目标校验；
/// - `acquire_ms`：索敌索引重建与小队共享目标刷新；
/// - `movement_ms`：单位 AI 决策、流场采样与移动积分；
/// - `separation_ms`：群体分离与碰撞冲量；
/// - `combat_ms`：近战/远程攻击结算与弹丸生成；
/// - `projectile_ms`：弹丸积分、命中查询与伤害结算。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StageDurations {
    pub ai_ms: f32,
    pub acquire_ms: f32,
    pub movement_ms: f32,
    pub separation_ms: f32,
    pub combat_ms: f32,
    pub projectile_ms: f32,
}
