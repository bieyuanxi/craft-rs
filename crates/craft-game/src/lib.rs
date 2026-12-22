//! 玩法层：场景配置（RON）、对局规则与胜负、确定性状态哈希、回放日志。
//!
//! 契约要点：
//! - 场景完全数据驱动，加载时校验并给出包含文件与字段定位的可读错误。
//! - 对局运行时持有体素世界、导航与权威模拟，渲染层只读；无头模式与窗口模式共用同一套规则。
//! - 不依赖 Bevy/渲染，可独立单测与无头基准。

pub mod replay;
pub mod rules;
pub mod scenario;
pub mod scene;
pub mod session;
pub mod step;
pub mod terrain;

pub use replay::{ReplayEntry, ReplayLog};
pub use rules::{order_target, order_to_config, resolve_winner};
pub use scenario::{
    DEMO_ENEMY_TEAM, DEMO_MAP_SIZE, DEMO_PLAYER_TEAM, DEMO_SCENE_NAME, DEMO_WORLD_HEIGHT,
    build_demo_scene, demo_world_config, spawn_demo_armies,
};
pub use scene::{
    DeploymentConfig, FormationConfig, LodConfig, MapConfig, OrderConfig, SceneConfig, SceneError,
    StanceConfig, TeamConfig, UnitKindConfig, VictoryConfig, load_scene, parse_scene,
    validate_scene,
};
pub use session::{GameSession, SceneSetup, build_scene};
pub use step::{SessionEventCounts, SessionStep, classify_event, classify_events, step_world};
