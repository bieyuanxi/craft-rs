//! 内置演示会战的默认地图与布阵规则（从 craft-app 下沉到玩法层）。

use craft_core::{TeamId, Vec2};
use craft_sim::{
    CampaignOrders, Formation, GroupRole, Order, SimWorld, SquadId, UnitKind, default_group_role,
};
use craft_voxel::WorldGenConfig;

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

/// 在战场两侧生成蓝方（玩家）与红方（AI）军队，并下达分路进攻指令使演示对局自动进行。
pub fn spawn_demo_armies(sim: &mut SimWorld) {
    struct SquadSpec {
        kind: UnitKind,
        team: TeamId,
        center: Vec2,
        count: usize,
        formation: Formation,
        goal: Vec2,
    }

    let mut specs = Vec::new();
    // 以战场中线 z=96 镜像布阵：每方 2,498 人（双方合计 4,996 单位，含每方 2 名传说玫瑰骑士），
    // 保留剑士主力方阵、弓手/抛射弓手散兵线、两翼骑兵、后方炮兵与中路传说先锋的标准会战结构。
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

    // 传说单位玫瑰骑士：每方 1 队 × 2 名居中前置为先锋（双方合计 4 名），
    // 自动推进接敌后触发旋转大剑与玫瑰重斩，作为战场视觉与突破核心。
    for (team, z, goal_z) in [
        (DEMO_PLAYER_TEAM, 56.0, mirror_z(56.0)),
        (DEMO_ENEMY_TEAM, mirror_z(56.0), 56.0),
    ] {
        specs.push(SquadSpec {
            kind: UnitKind::RoseKnight,
            team,
            center: Vec2::new(96.0, z),
            count: 2,
            formation: Formation::Line,
            goal: Vec2::new(96.0, goal_z),
        });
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
    for spec in specs {
        let squad = sim.spawn_squad(spec.kind, spec.team, spec.center, spec.count, spec.formation);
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::build_nav;
    use craft_sim::SimConfig;
    use craft_voxel::{BlockRegistry, VoxelWorld};

    #[test]
    fn demo_armies_include_rose_knights_for_both_teams() {
        let cfg = demo_world_config();
        let world = VoxelWorld::generate(BlockRegistry::default_blocks(), &cfg);
        let nav = build_nav(&world, cfg.size_x, cfg.size_z, cfg.max_height);
        let mut sim = SimWorld::new(nav, SimConfig::default());
        spawn_demo_armies(&mut sim);
        let mut units = Vec::new();
        sim.units_snapshot(&mut units);
        let rose_knights: Vec<_> = units
            .iter()
            .filter(|u| u.kind == UnitKind::RoseKnight)
            .collect();
        assert_eq!(rose_knights.len(), 4, "内置演示会战双方应各含 2 名玫瑰骑士");
        assert!(
            rose_knights.iter().any(|u| u.team == DEMO_PLAYER_TEAM),
            "蓝方应部署玫瑰骑士"
        );
        assert!(
            rose_knights.iter().any(|u| u.team == DEMO_ENEMY_TEAM),
            "红方应部署玫瑰骑士"
        );
        // 默认演示对局应覆盖全部 7 个兵种，避免新兵种只存在于目录却不可见。
        let counts = sim.alive_kind_counts();
        assert!(
            counts.iter().all(|&c| c > 0),
            "演示会战应包含全部兵种: {counts:?}"
        );
    }
}
