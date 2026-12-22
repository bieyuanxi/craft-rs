//! 内置演示会战的默认地图与布阵规则（从 craft-app 下沉到玩法层）。

use craft_core::{DEFAULT_TICK_HZ, TeamId, Vec2};
use craft_sim::{
    CampaignOrders, DEFAULT_SIM_SEED, Formation, GroupRole, Order, SimWorld, SquadId, UnitKind,
    default_group_role,
};
use craft_voxel::WorldGenConfig;

use crate::scene::{LodConfig, MapConfig};
use crate::session::{SceneSetup, build_scene_layers, finalize_scene_sim};

/// 内置演示会战场景显示名。
pub const DEMO_SCENE_NAME: &str = "内置演示会战";
/// 内置演示会战地图边长（格）。
pub const DEMO_MAP_SIZE: usize = 192;
/// 内置演示会战地图最大高度（格）。
pub const DEMO_WORLD_HEIGHT: usize = 48;
/// 演示会战蓝方（玩家）阵营。
pub const DEMO_PLAYER_TEAM: TeamId = TeamId(0);
/// 演示会战红方（AI）阵营。
pub const DEMO_ENEMY_TEAM: TeamId = TeamId(1);

/// 内置演示会战的地形生成参数。
pub fn demo_world_config() -> WorldGenConfig {
    WorldGenConfig {
        seed: 0xC0FFEE,
        size_x: DEMO_MAP_SIZE,
        size_z: DEMO_MAP_SIZE,
        max_height: DEMO_WORLD_HEIGHT,
        base_height: 10.0,
        hill_amplitude: 3.0,
    }
}

/// 内置演示会战的地图配置（与 `demo_world_config` 同源，供统一场景构建路径使用）。
fn demo_map_config() -> MapConfig {
    let cfg = demo_world_config();
    MapConfig {
        seed: cfg.seed,
        size_x: cfg.size_x,
        size_z: cfg.size_z,
        max_height: cfg.max_height,
        base_height: cfg.base_height,
        hill_amplitude: cfg.hill_amplitude,
    }
}

/// 通过统一场景构建路径构建内置演示会战（体素世界 + 导航 + 模拟 + 部署 + LOD/流场预热）。
///
/// 窗口默认启动与无头 `GameSession::from_demo` 共用本函数，保证两侧初始化语义一致。
pub fn build_demo_scene() -> SceneSetup {
    let map = demo_map_config();
    let (world, mut sim) =
        build_scene_layers(&map, DEFAULT_SIM_SEED, DEFAULT_TICK_HZ, &LodConfig::default());
    let flow_targets = spawn_demo_armies(&mut sim);
    finalize_scene_sim(&mut sim, flow_targets);
    SceneSetup {
        world,
        sim,
        world_height: map.max_height,
        teams: vec![DEMO_PLAYER_TEAM, DEMO_ENEMY_TEAM],
    }
}

/// 在战场两侧生成蓝方（玩家）与红方（AI）军队，并下达分路进攻指令使演示对局自动进行。
///
/// 返回各小队初始指令目标点（用于统一预热共享流场）。
pub fn spawn_demo_armies(sim: &mut SimWorld) -> Vec<Vec2> {
    struct SquadSpec {
        kind: UnitKind,
        team: TeamId,
        center: Vec2,
        count: usize,
        formation: Formation,
        goal: Vec2,
    }

    let mut specs = Vec::new();
    // 以战场中线 z=96 镜像布阵：每方 2,500 人（双方合计 5,000 单位，含每方 4 名传说玫瑰骑士），
    // 保留剑士主力方阵、弓手/抛射弓手散兵线、两翼骑兵、后方炮兵与两翼传说先锋的标准会战结构。
    let mirror_z = |z: f32| DEMO_MAP_SIZE as f32 - z;

    // 剑士：10 列 × 4 排近战方阵，每队 48 人（每方 1920）。
    for col in 0..10 {
        let x = 24.0 + col as f32 * 16.0;
        for row in 0..4 {
            let z = 58.0 + row as f32 * 8.0;
            specs.push(SquadSpec {
                kind: UnitKind::Swordsman,
                team: DEMO_PLAYER_TEAM,
                center: Vec2::new(x, z),
                count: 48,
                formation: Formation::Square,
                goal: Vec2::new(x, mirror_z(z)),
            });
            specs.push(SquadSpec {
                kind: UnitKind::Swordsman,
                team: DEMO_ENEMY_TEAM,
                center: Vec2::new(x, mirror_z(z)),
                count: 48,
                formation: Formation::Square,
                goal: Vec2::new(x, z),
            });
        }
    }

    // 长矛兵（叉）：前排反骑兵屏障，每方 4 队 × 32 人，挡在剑士方阵前方。
    for x in [32.0, 64.0, 128.0, 160.0] {
        specs.push(SquadSpec {
            kind: UnitKind::Spearman,
            team: DEMO_PLAYER_TEAM,
            center: Vec2::new(x, 54.0),
            count: 32,
            formation: Formation::Square,
            goal: Vec2::new(x, mirror_z(54.0)),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Spearman,
            team: DEMO_ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(54.0)),
            count: 32,
            formation: Formation::Square,
            goal: Vec2::new(x, 54.0),
        });
    }

    // 传说单位玫瑰骑士：每方 2 队 × 2 名，沿场地中心点 (96, 96) 中心对称布置：
    // 蓝方占左半场（x=56/72），红方占右半场（x=120/136）。两军车道最小间距 48m，
    // 大于玫瑰骑士 28m 视野，因此双方玫瑰骑士不会互相索敌对打，而是分别冲入敌方普通单位阵线，
    // 展示旋转大剑与玫瑰重斩对普通兵种的实战效果。
    for (blue_x, red_x) in [(56.0_f32, 136.0_f32), (72.0, 120.0)] {
        for (team, x, z, goal_z) in [
            (DEMO_PLAYER_TEAM, blue_x, 48.0, mirror_z(48.0)),
            (DEMO_ENEMY_TEAM, red_x, mirror_z(48.0), 48.0),
        ] {
            specs.push(SquadSpec {
                kind: UnitKind::RoseKnight,
                team,
                center: Vec2::new(x, z),
                count: 2,
                formation: Formation::Line,
                goal: Vec2::new(x, goal_z),
            });
        }
    }

    // 弓手：5 个纵深散兵队，每队 48 人（每方 240），位于步兵线后方提供火力。
    for x in [32.0, 64.0, 96.0, 128.0, 160.0] {
        specs.push(SquadSpec {
            kind: UnitKind::Archer,
            team: DEMO_PLAYER_TEAM,
            center: Vec2::new(x, 47.0),
            count: 48,
            formation: Formation::Loose,
            goal: Vec2::new(x, 108.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Archer,
            team: DEMO_ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(47.0)),
            count: 48,
            formation: Formation::Loose,
            goal: Vec2::new(x, mirror_z(108.0)),
        });
    }

    // 抛射弓手：4 个高抛吊射队，每队 32 人（每方 128），部署在弓手后方越顶支援。
    for x in [44.0, 78.0, 114.0, 148.0] {
        specs.push(SquadSpec {
            kind: UnitKind::HighArcArcher,
            team: DEMO_PLAYER_TEAM,
            center: Vec2::new(x, 40.0),
            count: 32,
            formation: Formation::Loose,
            goal: Vec2::new(x, 104.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::HighArcArcher,
            team: DEMO_ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(40.0)),
            count: 32,
            formation: Formation::Loose,
            goal: Vec2::new(x, mirror_z(104.0)),
        });
    }

    // 骑兵：两翼各 32 骑（每方 64），负责侧翼包抄。
    for (x, gx) in [(18.0, 26.0), (174.0, 166.0)] {
        specs.push(SquadSpec {
            kind: UnitKind::Cavalry,
            team: DEMO_PLAYER_TEAM,
            center: Vec2::new(x, 84.0),
            count: 32,
            formation: Formation::Wedge,
            goal: Vec2::new(gx, 114.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Cavalry,
            team: DEMO_ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(84.0)),
            count: 32,
            formation: Formation::Wedge,
            goal: Vec2::new(gx, mirror_z(114.0)),
        });
    }

    // 炮兵：4 个炮兵队，每队 4 门（每方 16），布置在最后方。
    for x in [48.0, 80.0, 112.0, 144.0] {
        specs.push(SquadSpec {
            kind: UnitKind::Cannon,
            team: DEMO_PLAYER_TEAM,
            center: Vec2::new(x, 32.0),
            count: 4,
            formation: Formation::Column,
            goal: Vec2::new(x, 94.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::Cannon,
            team: DEMO_ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(32.0)),
            count: 4,
            formation: Formation::Column,
            goal: Vec2::new(x, mirror_z(94.0)),
        });
    }

    // 弓骑兵：两翼轻游骑各 24 骑（每方 48），骑射风筝、袭扰炮兵与落单步兵。
    // 追加在既有部署之后，保持原兵种单位的 id 与随机流稳定。
    for (x, gx, gz) in [(22.0, 18.0, 104.0), (170.0, 174.0, 104.0)] {
        specs.push(SquadSpec {
            kind: UnitKind::HorseArcher,
            team: DEMO_PLAYER_TEAM,
            center: Vec2::new(x, 68.0),
            count: 24,
            formation: Formation::Loose,
            goal: Vec2::new(gx, gz),
        });
        specs.push(SquadSpec {
            kind: UnitKind::HorseArcher,
            team: DEMO_ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(68.0)),
            count: 24,
            formation: Formation::Loose,
            goal: Vec2::new(gx, mirror_z(gz)),
        });
    }

    // 火油投手：每方 2 队 × 20 人，部署在弓手/抛射弓手之间，投掷火油罐封锁前沿步兵阵线。
    // 追加在既有部署之后，保持原兵种单位 id 与随机流稳定。
    for x in [56.0, 136.0] {
        specs.push(SquadSpec {
            kind: UnitKind::FirePotThrower,
            team: DEMO_PLAYER_TEAM,
            center: Vec2::new(x, 36.0),
            count: 20,
            formation: Formation::Loose,
            goal: Vec2::new(x, 96.0),
        });
        specs.push(SquadSpec {
            kind: UnitKind::FirePotThrower,
            team: DEMO_ENEMY_TEAM,
            center: Vec2::new(x, mirror_z(36.0)),
            count: 20,
            formation: Formation::Loose,
            goal: Vec2::new(x, mirror_z(96.0)),
        });
    }

    // 按兵种/列与后排划分战斗群，保留各列推进车道并演示预备队：
    // 剑士第 0 排（最后方）为预备队，其余按列为主攻群；弓手/抛射弓手/炮兵按列编为火力支援群；
    // 骑兵按翼编为包抄群。
    struct DemoUnit {
        squad: SquadId,
        kind: UnitKind,
        team: TeamId,
        x: f32,
        reserve: bool,
        goal: Vec2,
    }
    let mut spawned = Vec::with_capacity(specs.len());
    let mut flow_targets = Vec::with_capacity(specs.len());
    for spec in specs {
        let squad = sim.spawn_squad(spec.kind, spec.team, spec.center, spec.count, spec.formation);
        flow_targets.push(spec.goal);
        // 保留既有初始目标；随后编组时由战斗群接管。
        sim.issue_squad_order(
            squad,
            Order::AttackMove {
                target: spec.goal,
            },
        );
        let back_row_z = if spec.team == DEMO_PLAYER_TEAM { 58.0 } else { mirror_z(58.0) };
        let reserve = spec.kind == UnitKind::Swordsman
            && (spec.center.y - back_row_z).abs() < 0.5;
        spawned.push(DemoUnit {
            squad,
            kind: spec.kind,
            team: spec.team,
            x: spec.center.x,
            reserve,
            goal: spec.goal,
        });
    }
    // 阵营推进目标：各小队初始目标加权平均。
    for (team_id, fallback) in [(0u8, Vec2::new(96.0, 108.0)), (1u8, Vec2::new(96.0, 84.0))] {
        let team = TeamId(team_id);
        let mut sum = Vec2::ZERO;
        let mut count = 0.0f32;
        for u in &spawned {
            if u.team == team && !u.reserve {
                sum += u.goal;
                count += 1.0;
            }
        }
        let advance = if count > 0.0 { sum / count } else { fallback };
        sim.set_campaign_orders(team, CampaignOrders::advance(advance));
    }
    // 分组键：(阵营, 角色编号, 列坐标, 是否预备队)。
    let kind_tag = |k: UnitKind| -> u8 { k.tag() };
    let mut groups: std::collections::BTreeMap<(u8, u8, i32, bool), (TeamId, GroupRole, Vec<SquadId>)> =
        std::collections::BTreeMap::new();
    for u in spawned {
        let (role, x_key) = if u.reserve {
            (GroupRole::Reserve, 0i32)
        } else {
            (default_group_role(u.kind), (u.x * 10.0).round() as i32)
        };
        let key = (u.team.0, kind_tag(u.kind), x_key, u.reserve);
        groups
            .entry(key)
            .or_insert((u.team, role, Vec::new()))
            .2
            .push(u.squad);
    }
    for (_, (team, role, squads)) in groups {
        sim.create_battle_group(team, role, squads);
    }
    flow_targets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::build_nav;
    use craft_sim::SimConfig;
    use craft_voxel::{BlockRegistry, VoxelWorld};

    #[test]
    fn build_demo_scene_assigns_lod_and_preheats_flow() {
        let setup = build_demo_scene();
        assert_eq!(setup.world_height, DEMO_WORLD_HEIGHT);
        assert_eq!(setup.teams, vec![DEMO_PLAYER_TEAM, DEMO_ENEMY_TEAM]);
        let slots = setup.sim.slot_counts();
        assert!(
            slots.flow_cache_entries > 0,
            "内置演示初始指令目标的共享流场应已预热"
        );
        let [l0, l1, l2] = setup.sim.sim_lod_counts();
        assert_eq!(l0 + l1 + l2, setup.sim.unit_count());
        assert!(l0 > 0 && l1 > 0 && l2 == 0, "LOD 分布应符合默认配额: {l0}/{l1}/{l2}");
        let counts = setup.sim.alive_kind_counts();
        assert!(
            counts.iter().all(|&c| c > 0),
            "默认演示应覆盖全部 9 个兵种: {counts:?}"
        );
    }

    #[test]
    fn demo_armies_include_rose_knights_for_both_teams() {
        let cfg = demo_world_config();
        let world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
        let nav = build_nav(&world, cfg.size_x, cfg.size_z, cfg.max_height);
        let mut sim = SimWorld::new(nav, SimConfig::default());
        let _ = spawn_demo_armies(&mut sim);
        let mut units = Vec::new();
        sim.units_snapshot(&mut units);
        let rose_knights: Vec<_> = units
            .iter()
            .filter(|u| u.kind == UnitKind::RoseKnight)
            .collect();
        let blue: Vec<_> = rose_knights
            .iter()
            .filter(|u| u.team == DEMO_PLAYER_TEAM)
            .collect();
        let red: Vec<_> = rose_knights
            .iter()
            .filter(|u| u.team == DEMO_ENEMY_TEAM)
            .collect();
        assert_eq!(blue.len(), 4, "蓝方应部署 4 名玫瑰骑士");
        assert_eq!(red.len(), 4, "红方应部署 4 名玫瑰骑士");
        // 双方玫瑰骑士应沿场地中心点 (96, 96) 中心对称，且分处左右半场避免正面对打。
        let map = DEMO_MAP_SIZE as f32;
        for b in &blue {
            assert!(
                red.iter().any(|r| {
                    ((r.pos.x + b.pos.x) - map).abs() < 0.05
                        && ((r.pos.z + b.pos.z) - map).abs() < 0.05
                }),
                "红方玫瑰骑士应与蓝方 {:?} 关于场地中心点对称",
                b.pos
            );
        }
        let blue_max_x = blue.iter().map(|u| u.pos.x).fold(f32::MIN, f32::max);
        let red_min_x = red.iter().map(|u| u.pos.x).fold(f32::MAX, f32::min);
        assert!(
            red_min_x - blue_max_x > 28.0,
            "双方玫瑰骑士车道间距应大于 28m 视野，避免互相索敌对打: blue_max_x={blue_max_x}, red_min_x={red_min_x}"
        );
        // 默认演示对局应覆盖全部 9 个兵种，避免新兵种只存在于目录却不可见。
        let counts = sim.alive_kind_counts();
        assert!(
            counts.iter().all(|&c| c > 0),
            "演示会战应包含全部兵种: {counts:?}"
        );
    }
}
