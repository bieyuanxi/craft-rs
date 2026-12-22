//! 场景配置（RON）schema、解析与校验（FR-SCEN-01 / FR-TOOL-04）。

use std::fmt;
use std::path::Path;

use craft_sim::{Formation, Order, Stance, UnitKind};
use serde::{Deserialize, Serialize};

/// 场景配置根节点。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneConfig {
    /// 场景显示名（非空）。
    pub name: String,
    /// 全局随机种子（模拟随机流与默认地图种子派生源）。
    pub seed: u64,
    /// 固定模拟频率（Hz），协议范围 10–60。
    #[serde(default = "default_tick_hz")]
    pub tick_hz: u32,
    /// 地图形状与确定性生成参数。
    pub map: MapConfig,
    /// 参战阵营（至少一个，每个阵营必须有初始单位）。
    pub teams: Vec<TeamConfig>,
    /// 规模与 LOD 上限（配置化预算，FR-SCEN-01）。
    #[serde(default)]
    pub lod: LodConfig,
    /// 胜利条件。
    #[serde(default)]
    pub victory: VictoryConfig,
    /// 初始部队部署（按声明顺序确定性展开）。
    pub deployments: Vec<DeploymentConfig>,
}

impl Default for SceneConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            seed: 0,
            tick_hz: default_tick_hz(),
            map: MapConfig::default(),
            teams: Vec::new(),
            lod: LodConfig::default(),
            victory: VictoryConfig::default(),
            deployments: Vec::new(),
        }
    }
}

fn default_tick_hz() -> u32 {
    craft_core::DEFAULT_TICK_HZ
}

fn default_world_height() -> usize {
    48
}

fn default_base_height() -> f32 {
    10.0
}

fn default_hill_amplitude() -> f32 {
    3.0
}

/// 地图配置：程序化确定性地形（种子可独立覆盖，缺省复用场景 seed）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MapConfig {
    /// 地形生成种子（独立于模拟随机种子）。
    pub seed: u64,
    pub size_x: usize,
    pub size_z: usize,
    #[serde(default = "default_world_height")]
    pub max_height: usize,
    #[serde(default = "default_base_height")]
    pub base_height: f32,
    #[serde(default = "default_hill_amplitude")]
    pub hill_amplitude: f32,
}

impl Default for MapConfig {
    fn default() -> Self {
        Self {
            seed: 0,
            size_x: 512,
            size_z: 512,
            max_height: default_world_height(),
            base_height: default_base_height(),
            hill_amplitude: default_hill_amplitude(),
        }
    }
}

/// 阵营配置：编号、显示名与配色（RGB，各分量 0–1）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TeamConfig {
    pub id: u8,
    pub name: String,
    pub color: (f32, f32, f32),
}

/// 规模与 LOD 上限配置（默认值见 PRD 7.2）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LodConfig {
    pub l0_quota: u32,
    pub l1_quota: u32,
}

impl Default for LodConfig {
    fn default() -> Self {
        Self {
            l0_quota: 5_000,
            l1_quota: 50_000,
        }
    }
}

/// 胜利条件。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VictoryConfig {
    /// 全歼：仅剩一个阵营存活时该阵营获胜；全部阵亡判首个阵营胜（与 M1 一致）。
    #[default]
    Annihilation,
    /// 士气崩溃：一方存活兵力降至初始兵力的 10% 及以下即判定其崩溃，另一方获胜；
    /// 若双方同时崩溃，则按剩余兵力比例决定（同比例判首个阵营）。
    MoraleCollapse,
}

/// 士气崩溃胜利条件的兵力保留阈值：存活比例 ≤ 该值即视为全军士气崩溃。
pub const MORALE_COLLAPSE_ALIVE_RATIO: f32 = 0.10;

/// 兵种配置类型：直接复用 `craft_sim::UnitKind`（serde 变体名与兵种目录 id 一致），
/// 不再维护镜像枚举与转换映射。
pub type UnitKindConfig = UnitKind;

/// 阵型配置枚举。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FormationConfig {
    Line,
    Column,
    Square,
    Wedge,
    Loose,
}

impl FormationConfig {
    pub fn to_sim(self) -> Formation {
        match self {
            Self::Line => Formation::Line,
            Self::Column => Formation::Column,
            Self::Square => Formation::Square,
            Self::Wedge => Formation::Wedge,
            Self::Loose => Formation::Loose,
        }
    }
}

/// 姿态配置枚举。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StanceConfig {
    #[default]
    Aggressive,
    Defensive,
    HoldFire,
}

impl StanceConfig {
    pub fn to_sim(self) -> Stance {
        match self {
            Self::Aggressive => Stance::Aggressive,
            Self::Defensive => Stance::Defensive,
            Self::HoldFire => Stance::HoldFire,
        }
    }
}

/// 初始指令配置。目标坐标使用 `(x, z)` 世界坐标（RON 写法如 `AttackMove(20.0, 48.0)`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OrderConfig {
    Move(f32, f32),
    AttackMove(f32, f32),
    /// 目标为全局单位下标（按部署顺序生成后的 `UnitId.0`）。
    AttackTarget(u32),
    Charge(f32, f32),
    Retreat(f32, f32),
    Hold,
    Stop,
    SetFormation(FormationConfig),
    SetStance(StanceConfig),
}

impl OrderConfig {
    pub fn to_sim(&self) -> Order {
        match self {
            Self::Move(x, z) | Self::AttackMove(x, z) | Self::Charge(x, z) | Self::Retreat(x, z) => {
                let target = craft_core::Vec2::new(*x, *z);
                match self {
                    Self::Move(..) => Order::Move { target },
                    Self::AttackMove(..) => Order::AttackMove { target },
                    Self::Charge(..) => Order::Charge { target },
                    _ => Order::Retreat { target },
                }
            }
            Self::AttackTarget(id) => Order::AttackTarget {
                target: craft_sim::UnitId(*id),
            },
            Self::Hold => Order::Hold,
            Self::Stop => Order::Stop,
            Self::SetFormation(f) => Order::SetFormation(f.to_sim()),
            Self::SetStance(s) => Order::SetStance(s.to_sim()),
        }
    }
}

/// 一个部署块：以 `origin` 为首个小队中心，按 `stride` 展开 `squads_x * squads_z` 支小队，
/// 每个小队生成 `count` 个单位；同块小队共享同一初始指令（便于共享流场）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeploymentConfig {
    pub team: u8,
    pub kind: UnitKindConfig,
    pub formation: FormationConfig,
    /// 单支小队人数（1–64）。
    pub count: u32,
    pub squads_x: u32,
    pub squads_z: u32,
    /// 首支小队中心（世界 XZ）。
    pub origin: (f32, f32),
    /// 相邻小队中心间距（X/Z 分量）。
    pub stride: (f32, f32),
    /// 初始指令（同块小队共享）。
    pub order: OrderConfig,
    #[serde(default)]
    pub stance: StanceConfig,
}

/// 场景配置错误：包含可选文件路径、字段定位与可读说明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneError {
    pub file: Option<String>,
    pub field: Option<String>,
    pub message: String,
}

impl SceneError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            file: None,
            field: Some(field.into()),
            message: message.into(),
        }
    }

    pub fn parse(message: impl Into<String>) -> Self {
        Self {
            file: None,
            field: None,
            message: message.into(),
        }
    }

    pub fn with_file(mut self, path: &Path) -> Self {
        if self.file.is_none() {
            self.file = Some(path.display().to_string());
        }
        self
    }
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.file, &self.field) {
            (Some(file), Some(field)) => {
                write!(f, "场景文件 `{file}` 字段 `{field}` 无效: {}", self.message)
            }
            (Some(file), None) => write!(f, "场景文件 `{file}` 加载失败: {}", self.message),
            (None, Some(field)) => write!(f, "场景字段 `{field}` 无效: {}", self.message),
            (None, None) => write!(f, "场景配置无效: {}", self.message),
        }
    }
}

impl std::error::Error for SceneError {}

/// 从文件加载并校验场景。
pub fn load_scene(path: impl AsRef<Path>) -> Result<SceneConfig, SceneError> {
    let path = path.as_ref();
    let text = std::fs::read_to_string(path).map_err(|e| {
        SceneError::parse(format!("无法读取文件: {e}")).with_file(path)
    })?;
    let scene = parse_scene(&text).map_err(|e| e.with_file(path))?;
    validate_scene(&scene).map_err(|e| e.with_file(path))?;
    Ok(scene)
}

/// 解析 RON 文本为场景配置（不做语义校验；校验请调用 [`validate_scene`]）。
pub fn parse_scene(source: &str) -> Result<SceneConfig, SceneError> {
    ron::from_str::<SceneConfig>(source).map_err(|e| {
        SceneError::parse(format!("RON 解析失败: {e}"))
    })
}

/// 语义校验：配置范围、引用完整性与生成结果边界。
pub fn validate_scene(scene: &SceneConfig) -> Result<(), SceneError> {
    if scene.name.trim().is_empty() {
        return Err(SceneError::new("name", "场景名不能为空"));
    }
    if !(10..=60).contains(&scene.tick_hz) {
        return Err(SceneError::new(
            "tick_hz",
            format!("固定步频需在 10–60 Hz 之间，实际为 {}", scene.tick_hz),
        ));
    }
    validate_map(&scene.map)?;
    validate_teams(&scene.teams)?;
    validate_lod(&scene.lod)?;

    if scene.deployments.is_empty() {
        return Err(SceneError::new("deployments", "至少需要一个初始部署"));
    }

    let map_x = scene.map.size_x as f32;
    let map_z = scene.map.size_z as f32;
    let mut total_units: u64 = 0;
    let mut team_units = vec![0u64; scene.teams.len()];
    for (di, dep) in scene.deployments.iter().enumerate() {
        let field = format!("deployments[{di}]");
        let team_idx = scene
            .teams
            .iter()
            .position(|t| t.id == dep.team)
            .ok_or_else(|| {
                SceneError::new(
                    format!("{field}.team"),
                    format!("引用了未声明的阵营 id {}", dep.team),
                )
            })?;
        if !(1..=64).contains(&dep.count) {
            return Err(SceneError::new(
                format!("{field}.count"),
                format!("小队人数需在 1–64 之间，实际为 {}", dep.count),
            ));
        }
        if dep.squads_x == 0 || dep.squads_z == 0 {
            return Err(SceneError::new(
                field.clone(),
                "squads_x / squads_z 必须 ≥ 1",
            ));
        }
        if dep.squads_x > 1024 || dep.squads_z > 1024 {
            return Err(SceneError::new(
                field.clone(),
                "squads_x / squads_z 超过 1024，疑似配置错误",
            ));
        }
        if !finite_pair(dep.origin) {
            return Err(SceneError::new(
                format!("{field}.origin"),
                "origin 必须是有限数值",
            ));
        }
        if !finite_pair(dep.stride) {
            return Err(SceneError::new(
                format!("{field}.stride"),
                "stride 必须是有限数值",
            ));
        }
        if (dep.squads_x > 1 && dep.stride.0 == 0.0)
            || (dep.squads_z > 1 && dep.stride.1 == 0.0)
        {
            return Err(SceneError::new(
                format!("{field}.stride"),
                "多小队展开时对应方向的 stride 不能为 0",
            ));
        }
        let squads = u64::from(dep.squads_x)
            .checked_mul(u64::from(dep.squads_z))
            .ok_or_else(|| SceneError::new(&field, "小队数量溢出"))?;
        let units = squads
            .checked_mul(u64::from(dep.count))
            .ok_or_else(|| SceneError::new(&field, "单位数量溢出"))?;
        total_units = total_units
            .checked_add(units)
            .ok_or_else(|| SceneError::new(&field, "总单位数量溢出"))?;
        team_units[team_idx] = team_units[team_idx]
            .checked_add(units)
            .ok_or_else(|| SceneError::new(&field, "阵营单位数量溢出"))?;

        for iz in 0..dep.squads_z {
            for ix in 0..dep.squads_x {
                let x = dep.origin.0 + ix as f32 * dep.stride.0;
                let z = dep.origin.1 + iz as f32 * dep.stride.1;
                if !(x.is_finite() && z.is_finite()) || x < 0.0 || z < 0.0 || x > map_x || z > map_z {
                    return Err(SceneError::new(
                        format!("{field}.origin"),
                        format!(
                            "第 ({ix}, {iz}) 支小队中心 ({x:.1}, {z:.1}) 超出地图范围 [0,{map_x}]×[0,{map_z}]"
                        ),
                    ));
                }
            }
        }
    }

    for (idx, team) in scene.teams.iter().enumerate() {
        if team_units[idx] == 0 {
            return Err(SceneError::new(
                format!("teams[{idx}]"),
                format!("阵营 `{}` 没有初始单位", team.name),
            ));
        }
    }
    // 目标单位下标按最终全局单位总数校验（可引用后续部署生成的小队成员）。
    for (di, dep) in scene.deployments.iter().enumerate() {
        let field = format!("deployments[{di}].order");
        validate_order(&dep.order, &field, map_x, map_z, total_units)?;
    }
    Ok(())
}

fn validate_map(map: &MapConfig) -> Result<(), SceneError> {
    if map.size_x == 0 || map.size_z == 0 || map.size_x > 4096 || map.size_z > 4096 {
        return Err(SceneError::new(
            "map.size_x/size_z",
            format!(
                "地图尺寸需在 1–4096 之间，实际为 {}×{}",
                map.size_x, map.size_z
            ),
        ));
    }
    if map.max_height < 2 || map.max_height > 512 {
        return Err(SceneError::new(
            "map.max_height",
            format!("地图高度需在 2–512 之间，实际为 {}", map.max_height),
        ));
    }
    if !map.base_height.is_finite()
        || !map.hill_amplitude.is_finite()
        || map.hill_amplitude < 0.0
    {
        return Err(SceneError::new(
            "map.base_height/hill_amplitude",
            "地形参数必须是有限数值且 hill_amplitude ≥ 0",
        ));
    }
    let max_surface = map.max_height as f32 - 1.0;
    if map.base_height - map.hill_amplitude < 1.0
        || map.base_height + map.hill_amplitude > max_surface
    {
        return Err(SceneError::new(
            "map.base_height",
            format!(
                "地表高度范围 [{}, {}] 需落在 [1, {max_surface}] 内",
                map.base_height - map.hill_amplitude,
                map.base_height + map.hill_amplitude
            ),
        ));
    }
    Ok(())
}

fn validate_teams(teams: &[TeamConfig]) -> Result<(), SceneError> {
    if teams.is_empty() {
        return Err(SceneError::new("teams", "至少需要声明一个阵营"));
    }
    for (i, team) in teams.iter().enumerate() {
        if teams[..i].iter().any(|t| t.id == team.id) {
            return Err(SceneError::new(
                format!("teams[{i}].id"),
                format!("阵营 id {} 重复", team.id),
            ));
        }
        if team.name.trim().is_empty() {
            return Err(SceneError::new(
                format!("teams[{i}].name"),
                "阵营名不能为空",
            ));
        }
        let color = [team.color.0, team.color.1, team.color.2];
        if color.iter().any(|c| !c.is_finite() || *c < 0.0 || *c > 1.0) {
            return Err(SceneError::new(
                format!("teams[{i}].color"),
                "颜色分量必须是 [0, 1] 内的有限数值",
            ));
        }
    }
    Ok(())
}

fn validate_lod(lod: &LodConfig) -> Result<(), SceneError> {
    if lod.l0_quota == 0 || lod.l1_quota == 0 || lod.l1_quota < lod.l0_quota {
        return Err(SceneError::new(
            "lod",
            format!(
                "LOD 配额需满足 0 < l0_quota ≤ l1_quota，实际为 {} / {}",
                lod.l0_quota, lod.l1_quota
            ),
        ));
    }
    Ok(())
}

pub(crate) fn validate_order(
    order: &OrderConfig,
    field: &str,
    map_x: f32,
    map_z: f32,
    total_units: u64,
) -> Result<(), SceneError> {
    match order {
        OrderConfig::Move(x, z)
        | OrderConfig::AttackMove(x, z)
        | OrderConfig::Charge(x, z)
        | OrderConfig::Retreat(x, z) => {
            if !x.is_finite()
                || !z.is_finite()
                || *x < 0.0
                || *z < 0.0
                || *x > map_x
                || *z > map_z
            {
                return Err(SceneError::new(
                    field,
                    format!("目标坐标 ({x:.1}, {z:.1}) 超出地图范围 [0,{map_x}]×[0,{map_z}]"),
                ));
            }
        }
        OrderConfig::AttackTarget(id) => {
            if u64::from(*id) >= total_units {
                return Err(SceneError::new(
                    field,
                    format!("目标单位 id {id} 超出已生成单位总数 {total_units}"),
                ));
            }
        }
        OrderConfig::Hold
        | OrderConfig::Stop
        | OrderConfig::SetFormation(_)
        | OrderConfig::SetStance(_) => {}
    }
    Ok(())
}

fn finite_pair(v: (f32, f32)) -> bool {
    v.0.is_finite() && v.1.is_finite()
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_SCENE: &str = r#"
SceneConfig(
    name: "小场景",
    seed: 42,
    tick_hz: 32,
    map: MapConfig(
        seed: 7,
        size_x: 64,
        size_z: 64,
        max_height: 32,
        base_height: 8.0,
        hill_amplitude: 2.0,
    ),
    teams: [
        TeamConfig(id: 0, name: "蓝方", color: (0.2, 0.4, 0.9)),
        TeamConfig(id: 1, name: "红方", color: (0.9, 0.2, 0.2)),
    ],
    deployments: [
        DeploymentConfig(
            team: 0,
            kind: Swordsman,
            formation: Line,
            count: 8,
            squads_x: 2,
            squads_z: 1,
            origin: (20.0, 16.0),
            stride: (10.0, 0.0),
            order: AttackMove(20.0, 48.0),
        ),
        DeploymentConfig(
            team: 1,
            kind: Archer,
            formation: Loose,
            count: 4,
            squads_x: 1,
            squads_z: 1,
            origin: (20.0, 48.0),
            stride: (10.0, 0.0),
            order: Hold,
            stance: Defensive,
        ),
    ],
)
"#;

    #[test]
    fn parses_and_validates_default_scene() {
        let scene = parse_scene(VALID_SCENE).expect("valid RON");
        validate_scene(&scene).expect("valid scene");
        assert_eq!(scene.name, "小场景");
        assert_eq!(scene.lod, LodConfig::default());
        assert_eq!(scene.victory, VictoryConfig::Annihilation);
        assert_eq!(scene.deployments[1].stance, StanceConfig::Defensive);
        assert_eq!(scene.deployments[1].order.to_sim(), Order::Hold);
    }

    #[test]
    fn scene_kind_ids_cover_full_catalog() {
        for kind in UnitKind::ALL {
            let ron = VALID_SCENE.replacen(
                "kind: Swordsman",
                &format!("kind: {}", kind.def().id),
                1,
            );
            let scene = parse_scene(&ron)
                .unwrap_or_else(|e| panic!("目录兵种 {} 场景解析失败: {e}", kind.def().id));
            assert_eq!(
                scene.deployments[0].kind, kind,
                "场景 RON id 应直接映射到目录兵种"
            );
        }
    }

    #[test]
    fn parse_error_is_readable_and_has_position() {
        let err = parse_scene("SceneConfig(name: \"x\", seed: \"bad\")").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("RON 解析失败"), "{text}");
        assert!(text.contains("行") || text.contains("column") || text.contains(':'), "{text}");
    }

    #[test]
    fn validation_rejects_bad_fields_with_location() {
        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.tick_hz = 5;
        let err = validate_scene(&scene).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("tick_hz"));
        assert!(err.to_string().contains("tick_hz"));

        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.deployments[0].team = 9;
        let err = validate_scene(&scene).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("deployments[0].team"));

        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.deployments[0].count = 0;
        assert!(validate_scene(&scene).is_err());

        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.deployments[0].origin = (63.0, 63.0);
        scene.deployments[0].stride = (10.0, 0.0);
        let err = validate_scene(&scene).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("deployments[0].origin"));

        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.deployments[0].order = OrderConfig::AttackMove(999.0, 10.0);
        let err = validate_scene(&scene).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("deployments[0].order"));

        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.deployments[0].order = OrderConfig::AttackTarget(999);
        let err = validate_scene(&scene).unwrap_err();
        assert!(err.message.contains("超出已生成单位总数"));

        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.teams[1].color = (2.0, 0.0, 0.0);
        assert!(validate_scene(&scene).is_err());

        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.map.hill_amplitude = 100.0;
        assert!(validate_scene(&scene).is_err());

        let mut scene = parse_scene(VALID_SCENE).unwrap();
        scene.deployments.retain(|d| d.team == 0);
        let err = validate_scene(&scene).unwrap_err();
        assert!(err.message.contains("没有初始单位"));
    }

    #[test]
    fn all_kinds_scene_includes_rose_knight_for_both_teams() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scenes/alpha_100k_all_kinds.ron");
        let scene = load_scene(&path).expect("all-kinds scene should load and validate");
        for team in [0u8, 1u8] {
            let rose_units: u32 = scene
                .deployments
                .iter()
                .filter(|d| d.team == team && d.kind == UnitKind::RoseKnight)
                .map(|d| d.squads_x * d.squads_z * d.count)
                .sum();
            assert_eq!(rose_units, 8, "全兵种场景 team {team} 应部署 8 名玫瑰骑士");
        }
        let kinds: std::collections::BTreeSet<_> = scene
            .deployments
            .iter()
            .map(|d| d.kind.tag())
            .collect();
        assert_eq!(kinds.len(), UnitKind::ALL.len(), "全兵种场景应覆盖全部兵种");
    }

    #[test]
    fn alpha_10k_cavalry_does_not_pile_on_map_edge() {
        use crate::session::GameSession;
        use craft_sim::UnitKind;

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scenes/alpha_10k.ron");
        let scene = load_scene(&path).expect("alpha_10k scene should load");
        let mut session = GameSession::from_scene(&scene).expect("session builds");
        for _ in 0..64 {
            session.step();
        }
        // 战斗群目标必须全部落在地图内，侧翼群不能因叠加 FLANK_OFFSET 越界。
        for group in session.sim().battle_groups() {
            let p = group.objective;
            assert!(
                p.x >= 2.0 && p.x <= 254.0 && p.y >= 2.0 && p.y <= 254.0,
                "AI 战斗群目标越出地图: role={:?} objective={p:?}",
                group.role
            );
        }
        let mut units = Vec::new();
        session.sim().units_snapshot(&mut units);
        for team in [0u8, 1u8] {
            let cavalry: Vec<_> = units
                .iter()
                .filter(|u| u.kind == UnitKind::Cavalry && u.team.0 == team)
                .collect();
            assert!(!cavalry.is_empty(), "team {team} cavalry should exist");
            let pinned = cavalry
                .iter()
                .filter(|u| {
                    u.pos.x < 1.0 || u.pos.x > 255.0 || u.pos.z < 1.0 || u.pos.z > 255.0
                })
                .count();
            assert_eq!(
                pinned,
                0,
                "team {team} 不应有骑兵贴在地图边界滞留: {pinned}/{}",
                cavalry.len()
            );
        }
    }

    #[test]
    fn alpha_scene_loads_with_expected_100k_roster() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scenes/alpha_100k.ron");
        let scene = load_scene(&path).expect("alpha scene should load and validate");
        assert!(scene.name.contains("Alpha"));
        let mut per_team = std::collections::BTreeMap::new();
        let mut squads = 0u64;
        for dep in &scene.deployments {
            let s = u64::from(dep.squads_x) * u64::from(dep.squads_z);
            squads += s;
            *per_team.entry(dep.team).or_insert(0u64) += s * u64::from(dep.count);
        }
        assert_eq!(per_team.get(&0), Some(&50_000));
        assert_eq!(per_team.get(&1), Some(&50_000));
        assert_eq!(squads, 1_824);
        // 至少包含步兵/弓手/骑兵/炮兵四类兵种。
        let kinds: std::collections::BTreeSet<_> = scene
            .deployments
            .iter()
            .map(|d| format!("{:?}", d.kind))
            .collect();
        assert_eq!(kinds.len(), 4);
    }

    #[test]
    fn alpha_high_scale_scenes_load_with_expected_rosters() {
        let cases = [
            (
                "alpha_300k.ron",
                150_000u64,
                300_000u64,
                5_472u64,
                1_536usize,
                15_000,
                150_000,
            ),
            (
                "alpha_500k.ron",
                250_000,
                500_000,
                9_120,
                2_560,
                25_000,
                250_000,
            ),
        ];
        for (file, per_team, total, expected_squads, width, l0, l1) in cases {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../scenes")
                .join(file);
            let scene =
                load_scene(&path).unwrap_or_else(|e| panic!("{file} 应通过解析与校验: {e}"));
            assert_eq!(scene.map.size_x, width);
            assert_eq!(scene.map.size_z, 512);
            assert_eq!(scene.lod.l0_quota, l0);
            assert_eq!(scene.lod.l1_quota, l1);
            let mut per_team_counts = std::collections::BTreeMap::new();
            let mut squads = 0u64;
            for dep in &scene.deployments {
                let s = u64::from(dep.squads_x) * u64::from(dep.squads_z);
                squads += s;
                *per_team_counts.entry(dep.team).or_insert(0u64) += s * u64::from(dep.count);
            }
            assert_eq!(per_team_counts.get(&0), Some(&per_team), "{file}");
            assert_eq!(per_team_counts.get(&1), Some(&per_team), "{file}");
            assert_eq!(
                per_team_counts.values().sum::<u64>(),
                total,
                "{file} 总兵力"
            );
            assert_eq!(squads, expected_squads, "{file} 总小队数");
            let kinds: std::collections::BTreeSet<_> = scene
                .deployments
                .iter()
                .map(|d| format!("{:?}", d.kind))
                .collect();
            assert_eq!(kinds.len(), 4, "{file} 应包含四类基准兵种");
        }
    }

    #[test]
    fn load_scene_reports_file_and_read_error() {
        let dir = std::env::temp_dir().join("craft_rs_scene_test");
        let _ = std::fs::create_dir_all(&dir);
        let bad_path = dir.join("bad.ron");
        std::fs::write(&bad_path, "SceneConfig(nope: 1)").unwrap();
        let err = load_scene(&bad_path).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("bad.ron"), "{text}");
        assert!(text.contains("加载失败"), "{text}");

        let missing = dir.join("missing_scene_file.ron");
        let err = load_scene(&missing).unwrap_err();
        assert!(err.to_string().contains("missing_scene_file.ron"));

        let good_path = dir.join("good.ron");
        std::fs::write(&good_path, VALID_SCENE).unwrap();
        let scene = load_scene(&good_path).expect("valid scene file");
        assert_eq!(scene.seed, 42);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
