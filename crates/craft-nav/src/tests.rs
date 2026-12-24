use crate::{FlowField, NavGrid, NavPath, NavPlanner, find_path};
use craft_core::Vec2;

struct TestRng(u64);

impl TestRng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }
}

fn flat_grid(width: usize, depth: usize, cell_size: f32, origin: Vec2, max_step: f32) -> NavGrid {
    NavGrid::from_surface_heights(
        width,
        depth,
        cell_size,
        origin,
        max_step,
        vec![Some(0.0); width * depth],
    )
}

fn cell_for_world(grid: &NavGrid, p: Vec2) -> (i32, i32) {
    grid.world_to_cell(p).expect("world point in grid")
}

fn validate_path(grid: &NavGrid, path: &NavPath, start: Vec2, goal: Vec2) {
    assert!(!path.waypoints.is_empty(), "path must have waypoints");
    let s = grid.world_to_cell(start).unwrap();
    let g = grid.world_to_cell(goal).unwrap();
    assert_eq!(grid.world_to_cell(path.waypoints[0]), Some(s));
    assert_eq!(grid.world_to_cell(*path.waypoints.last().unwrap()), Some(g));
    for w in path.waypoints.windows(2) {
        let a = cell_for_world(grid, w[0]);
        let b = cell_for_world(grid, w[1]);
        assert_ne!(a, b, "consecutive waypoints must differ");
        assert!(
            grid.can_step(a, b),
            "illegal step {a:?} -> {b:?} (path={:?})",
            path.waypoints
        );
    }
    for wp in &path.waypoints {
        let c = cell_for_world(grid, *wp);
        let center = grid.cell_center(c.0, c.1);
        assert!((center - *wp).length() < 1e-4, "waypoint not cell center");
    }
}

fn random_grid(rng: &mut TestRng, width: usize, depth: usize, origin: Vec2) -> NavGrid {
    let mut heights = Vec::with_capacity(width * depth);
    for _ in 0..width * depth {
        if rng.next_usize(100) < 25 {
            heights.push(None);
        } else {
            let h = rng.next_usize(3) as f32;
            heights.push(Some(h));
        }
    }
    NavGrid::from_surface_heights(width, depth, 1.5, origin, 1.0, heights)
}

fn find_walkable_pair(grid: &NavGrid, rng: &mut TestRng) -> Option<((i32, i32), (i32, i32))> {
    let mut walkable = Vec::new();
    for z in 0..grid.depth() as i32 {
        for x in 0..grid.width() as i32 {
            if grid.is_walkable(x, z) {
                walkable.push((x, z));
            }
        }
    }
    if walkable.is_empty() {
        return None;
    }
    let a = walkable[rng.next_usize(walkable.len())];
    let b = walkable[rng.next_usize(walkable.len())];
    Some((a, b))
}

#[test]
fn navgrid_basics_bounds_and_sanitization() {
    let grid = NavGrid::from_surface_heights(
        3,
        2,
        2.0,
        Vec2::new(-4.0, -2.0),
        1.0,
        vec![
            Some(0.0),
            Some(1.0),
            Some(2.0),
            Some(-1.0),
            None,
            Some(f32::NAN),
        ],
    );
    assert_eq!(grid.width(), 3);
    assert_eq!(grid.depth(), 2);
    assert_eq!(grid.cell_size(), 2.0);
    assert_eq!(grid.origin(), Vec2::new(-4.0, -2.0));
    assert_eq!(grid.max_step(), 1.0);
    assert_eq!(grid.height(0, 0), Some(0.0));
    assert_eq!(grid.height(2, 1), None); // NaN treated as unwalkable
    assert_eq!(grid.height(1, 1), None);
    assert_eq!(grid.height(-1, 0), None);
    assert_eq!(grid.height(0, -1), None);
    assert_eq!(grid.height(3, 0), None);
    assert_eq!(grid.height(0, 2), None);
    assert_eq!(grid.height(2, 1), None);

    assert_eq!(grid.world_to_cell(Vec2::new(-4.0, -2.0)), Some((0, 0)));
    assert_eq!(grid.world_to_cell(Vec2::new(-2.01, -2.0)), Some((0, 0)));
    assert_eq!(grid.world_to_cell(Vec2::new(-2.0, -2.0)), Some((1, 0)));
    assert_eq!(grid.world_to_cell(Vec2::new(1.999, 1.999)), Some((2, 1)));
    assert_eq!(grid.world_to_cell(Vec2::new(2.0, 0.0)), None);
    assert_eq!(grid.world_to_cell(Vec2::new(-4.001, 0.0)), None);
    assert_eq!(grid.world_to_cell(Vec2::new(f32::NAN, 0.0)), None);
    assert_eq!(grid.world_to_cell(Vec2::new(0.0, f32::INFINITY)), None);

    assert_eq!(grid.cell_center(0, 0), Vec2::new(-3.0, -1.0));
    assert_eq!(grid.cell_center(2, 1), Vec2::new(1.0, 1.0));
    assert_eq!(
        grid.surface_height_at_world(Vec2::new(-3.0, -1.0)),
        Some(0.0)
    );
    assert_eq!(grid.surface_height_at_world(Vec2::new(100.0, 0.0)), None);
    assert_eq!(grid.surface_height_at_world(Vec2::new(f32::NAN, 0.0)), None);

    // Non-positive / non-finite cell size is clamped to a positive finite value.
    for cs in [0.0f32, -3.0, f32::NAN, f32::INFINITY] {
        let g = flat_grid(2, 2, cs, Vec2::ZERO, 1.0);
        assert!(g.cell_size().is_finite() && g.cell_size() > 0.0);
    }
}

#[test]
fn navgrid_from_surface_mismatch_and_set_surface() {
    let mut g = NavGrid::from_surface_heights(2, 2, 1.0, Vec2::ZERO, 1.0, vec![Some(1.0)]);
    assert_eq!(g.height(0, 0), Some(1.0));
    assert_eq!(g.height(1, 0), None);
    assert_eq!(g.height(0, 1), None);
    assert_eq!(g.height(1, 1), None);
    let g2 = NavGrid::from_surface_heights(
        2,
        2,
        1.0,
        Vec2::ZERO,
        1.0,
        vec![Some(1.0), Some(2.0), Some(3.0), Some(4.0), Some(5.0)],
    );
    assert_eq!(g2.height(1, 1), Some(4.0));

    g.set_surface(1, 0, Some(1.0));
    assert_eq!(g.height(1, 0), Some(1.0));
    g.set_surface(1, 0, Some(f32::NAN));
    assert_eq!(g.height(1, 0), None);
    g.set_surface(-1, 0, Some(5.0));
    g.set_surface(5, 5, Some(5.0));
    assert_eq!(g.height(0, 0), Some(1.0));
    g.set_surface(0, 0, None);
    assert!(!g.is_walkable(0, 0));
}

#[test]
fn navgrid_can_step_8_heights_and_corners() {
    let g = flat_grid(4, 4, 1.0, Vec2::ZERO, 1.0);
    assert!(g.can_step((1, 1), (2, 1)));
    assert!(g.can_step((1, 1), (2, 2)));
    assert!(!g.can_step((1, 1), (1, 1)));
    assert!(!g.can_step((1, 1), (3, 1)));
    assert!(!g.can_step((1, 1), (2, 3)));
    assert!(!g.can_step((-1, -1), (0, 0)));
    assert!(!g.can_step((3, 3), (4, 3)));

    let mut corner = flat_grid(3, 3, 1.0, Vec2::ZERO, 1.0);
    corner.set_surface(1, 0, None);
    assert!(!corner.can_step((0, 0), (1, 1)));
    assert!(corner.can_step((0, 0), (0, 1)));
    let mut corner2 = flat_grid(3, 3, 1.0, Vec2::ZERO, 1.0);
    corner2.set_surface(0, 1, None);
    assert!(!corner2.can_step((0, 0), (1, 1)));

    let mut heights = flat_grid(2, 1, 1.0, Vec2::ZERO, 1.0);
    heights.set_surface(1, 0, Some(1.0));
    assert!(heights.can_step((0, 0), (1, 0)));
    assert!(heights.can_step((1, 0), (0, 0)));
    heights.set_surface(1, 0, Some(1.00001));
    assert!(heights.can_step((0, 0), (1, 0)));
    heights.set_surface(1, 0, Some(1.5));
    assert!(!heights.can_step((0, 0), (1, 0)));
    heights.set_surface(1, 0, Some(-1.0));
    assert!(heights.can_step((0, 0), (1, 0)));

    // Diagonal with height step requires both orthogonal cells to be step-legal.
    let mut diag = flat_grid(2, 2, 1.0, Vec2::ZERO, 1.0);
    diag.set_surface(1, 0, Some(1.0));
    diag.set_surface(0, 1, Some(1.0));
    diag.set_surface(1, 1, Some(1.0));
    assert!(diag.can_step((0, 0), (1, 1)));
    diag.set_surface(1, 0, Some(2.0));
    assert!(!diag.can_step((0, 0), (1, 1)));
    diag.set_surface(1, 0, Some(1.0));
    diag.set_surface(0, 1, None);
    assert!(!diag.can_step((0, 0), (1, 1)));
}

#[test]
fn flow_field_flat_and_direction_monotonic() {
    let grid = flat_grid(8, 6, 2.0, Vec2::new(-4.0, -3.0), 1.0);
    let target = (5, 4);
    let ff = FlowField::compute(&grid, target);
    assert_eq!(ff.target_cell(), target);
    assert!(ff.is_reachable());
    assert_eq!(ff.width(), 8);
    assert_eq!(ff.depth(), 6);
    assert_eq!(ff.distances().len(), 48);
    assert_eq!(ff.dir_at_cell(target.0, target.1), Vec2::ZERO);
    assert_eq!(ff.distance_at_cell(target.0, target.1), 0.0);
    assert_eq!(ff.dir_at_cell(-1, 0), Vec2::ZERO);
    assert_eq!(ff.dir_at_cell(8, 0), Vec2::ZERO);
    assert!(ff.distance_at_cell(-1, 0).is_infinite());
    assert!(ff.distance_at_cell(8, 8).is_infinite());
    let cs = grid.cell_size();
    for z in 0..6 {
        for x in 0..8 {
            let idx = z * 8 + x;
            let d = ff.distances()[idx];
            let dir = ff.dir_at_cell(x as i32, z as i32);
            if (x as i32, z as i32) == target {
                assert_eq!(dir, Vec2::ZERO);
                continue;
            }
            assert!(d.is_finite());
            assert!(dir.is_finite() && (dir.length() - 1.0).abs() < 1e-4);
            let dx = dir.x.round() as i32;
            let dz = dir.y.round() as i32;
            let nb = (x as i32 + dx, z as i32 + dz);
            assert!(grid.can_step((x as i32, z as i32), nb));
            let nd = ff.distance_at_cell(nb.0, nb.1);
            assert!(nd < d, "direction must decrease cost: {d} -> {nd}");
            let step = if dx != 0 && dz != 0 {
                cs * std::f32::consts::SQRT_2
            } else {
                cs
            };
            assert!((d - nd - step).abs() < 1e-3);
        }
    }
    let center = grid.cell_center(0, 0);
    let sampled = ff.sample_world(center);
    assert_eq!(sampled, ff.dir_at_cell(0, 0));
    assert_eq!(
        ff.sample_world(grid.cell_center(target.0, target.1)),
        Vec2::ZERO
    );
    assert_eq!(ff.sample_world(Vec2::new(1000.0, 0.0)), Vec2::ZERO);
    assert_eq!(ff.sample_world(Vec2::new(f32::NAN, 0.0)), Vec2::ZERO);
}

#[test]
fn flow_field_obstacles_unreachable_and_corner_safe() {
    let mut grid = flat_grid(7, 7, 1.0, Vec2::ZERO, 1.0);
    for z in 0..7 {
        grid.set_surface(3, z, None);
    }
    // Close the wall completely except a diagonal-corner trick.
    let ff = FlowField::compute(&grid, (6, 6));
    assert!(ff.is_reachable());
    for z in 0..7 {
        for x in 0..7 {
            if x <= 3 {
                assert!(ff.distance_at_cell(x, z).is_infinite());
                assert_eq!(ff.dir_at_cell(x, z), Vec2::ZERO);
            } else if (x, z) != (6, 6) {
                assert!(ff.distance_at_cell(x, z).is_finite());
            }
        }
    }

    let mut grid2 = flat_grid(7, 7, 1.0, Vec2::ZERO, 1.0);
    for z in 0..7 {
        if z != 3 {
            grid2.set_surface(3, z, None);
        }
    }
    let ff2 = FlowField::compute(&grid2, (6, 3));
    assert!(ff2.is_reachable());
    let cs = grid2.cell_size();
    for z in 0..7 {
        for x in 0..7 {
            let c = (x, z);
            let d = ff2.distance_at_cell(c.0, c.1);
            let dir = ff2.dir_at_cell(c.0, c.1);
            if !grid2.is_walkable(c.0, c.1) || d.is_infinite() {
                assert_eq!(dir, Vec2::ZERO);
                continue;
            }
            if c == (6, 3) {
                assert_eq!(dir, Vec2::ZERO);
                continue;
            }
            let dx = dir.x.round() as i32;
            let dz = dir.y.round() as i32;
            let nb = (c.0 + dx, c.1 + dz);
            assert!(grid2.can_step(c, nb), "flow dir cuts a corner at {c:?}");
            let step = if dx != 0 && dz != 0 {
                cs * std::f32::consts::SQRT_2
            } else {
                cs
            };
            assert!(ff2.distance_at_cell(nb.0, nb.1) < d);
            assert!((d - ff2.distance_at_cell(nb.0, nb.1) - step).abs() < 1e-3);
        }
    }

    let invalid = FlowField::compute(&grid, (3, 2));
    assert!(!invalid.is_reachable());
    assert_eq!(invalid.dir_at_cell(0, 0), Vec2::ZERO);
    assert!(invalid.distance_at_cell(0, 0).is_infinite());
    assert!(invalid.distances().iter().all(|d| d.is_infinite()));
    assert_eq!(invalid.sample_world(Vec2::new(1.0, 1.0)), Vec2::ZERO);

    let empty = flat_grid(0, 0, 1.0, Vec2::ZERO, 1.0);
    let ff_empty = FlowField::compute(&empty, (0, 0));
    assert!(!ff_empty.is_reachable());
    assert!(ff_empty.distances().is_empty());
    assert_eq!(ff_empty.sample_world(Vec2::ZERO), Vec2::ZERO);
}

#[test]
fn find_path_basic_walls_and_errors() {
    let grid = flat_grid(10, 10, 1.0, Vec2::new(-5.0, -5.0), 1.0);
    let a = grid.cell_center(2, 2);
    let b = grid.cell_center(2, 2);
    let p = find_path(&grid, a, b).unwrap();
    assert_eq!(p.waypoints, vec![a]);

    let c = grid.cell_center(7, 8);
    let p = find_path(&grid, a, c).unwrap();
    validate_path(&grid, &p, a, c);

    let mut walled = flat_grid(10, 10, 1.0, Vec2::ZERO, 1.0);
    for z in 0..9 {
        walled.set_surface(5, z, None);
    }
    let s = walled.cell_center(1, 1);
    let g = walled.cell_center(8, 1);
    let p = find_path(&walled, s, g).unwrap();
    validate_path(&walled, &p, s, g);
    assert!(p.waypoints.len() > 8);
    // Passing through the gap at (5, 9) is required.
    assert!(
        p.waypoints
            .iter()
            .any(|w| walled.world_to_cell(*w) == Some((5, 9)))
    );

    // Unreachable island.
    let mut island = flat_grid(8, 8, 1.0, Vec2::ZERO, 1.0);
    for z in 0..8 {
        island.set_surface(4, z, None);
    }
    assert!(find_path(&island, island.cell_center(1, 1), island.cell_center(6, 6)).is_none());

    // Unwalkable endpoints / outside / NaN / empty.
    assert!(find_path(&island, island.cell_center(4, 2), island.cell_center(6, 2)).is_none());
    assert!(find_path(&grid, Vec2::new(100.0, 0.0), c).is_none());
    assert!(find_path(&grid, Vec2::new(f32::NAN, 0.0), c).is_none());
    let empty = flat_grid(0, 0, 1.0, Vec2::ZERO, 1.0);
    assert!(find_path(&empty, Vec2::ZERO, Vec2::ZERO).is_none());

    // Height barrier: a 2-unit cliff with max_step 1 is impassable.
    let mut cliff = NavGrid::from_surface_heights(
        4,
        1,
        1.0,
        Vec2::ZERO,
        1.0,
        vec![Some(0.0), Some(0.0), Some(2.0), Some(2.0)],
    );
    assert!(find_path(&cliff, cliff.cell_center(0, 0), cliff.cell_center(3, 0)).is_none());
    cliff.set_surface(2, 0, Some(1.0));
    let p = find_path(&cliff, cliff.cell_center(0, 0), cliff.cell_center(3, 0)).unwrap();
    validate_path(&cliff, &p, cliff.cell_center(0, 0), cliff.cell_center(3, 0));
}

#[test]
fn planner_flat_and_multiregion() {
    let grid = flat_grid(40, 40, 1.0, Vec2::new(-10.0, -10.0), 1.0);
    let planner = NavPlanner::new(grid.clone());
    let s = grid.cell_center(1, 2);
    let g = grid.cell_center(38, 37);
    let p = planner.find_path(s, g).unwrap();
    validate_path(&grid, &p, s, g);
    assert!(p.waypoints.len() >= 38);
    assert_eq!(planner.grid().width(), 40);
    assert!(planner.find_path(s, s).unwrap().waypoints.len() == 1);

    // Same region path.
    let s2 = grid.cell_center(17, 17);
    let g2 = grid.cell_center(20, 25);
    let p2 = planner.find_path(s2, g2).unwrap();
    validate_path(&grid, &p2, s2, g2);

    // Region-crossing wall inside a region forces leaving the region and coming back.
    let mut grid3 = flat_grid(40, 40, 1.0, Vec2::ZERO, 1.0);
    for x in 16..32 {
        grid3.set_surface(x, 15, None);
    }
    let planner3 = NavPlanner::new(grid3.clone());
    let s3 = grid3.cell_center(17, 5);
    let g3 = grid3.cell_center(17, 25);
    let p3 = planner3.find_path(s3, g3).unwrap();
    validate_path(&grid3, &p3, s3, g3);

    // Unreachable map split by full wall.
    let mut split = flat_grid(40, 40, 1.0, Vec2::ZERO, 1.0);
    for z in 0..40 {
        split.set_surface(20, z, None);
    }
    let planner_split = NavPlanner::new(split.clone());
    assert!(
        planner_split
            .find_path(split.cell_center(5, 5), split.cell_center(35, 35))
            .is_none()
    );
    assert!(find_path(&split, split.cell_center(5, 5), split.cell_center(35, 35)).is_none());
}

#[test]
fn planner_negative_coords_corners_and_empty() {
    let grid = flat_grid(24, 24, 0.75, Vec2::new(-30.0, -25.0), 1.0);
    let planner = NavPlanner::new(grid.clone());
    let s = grid.cell_center(0, 0);
    let g = grid.cell_center(23, 23);
    assert!(s.x < 0.0 && s.y < 0.0);
    let p = planner.find_path(s, g).unwrap();
    validate_path(&grid, &p, s, g);

    // Diagonal gap must not allow corner cutting.
    let mut corner = flat_grid(3, 3, 1.0, Vec2::ZERO, 1.0);
    corner.set_surface(1, 0, None);
    corner.set_surface(0, 1, None);
    let planner_c = NavPlanner::new(corner.clone());
    let s = corner.cell_center(0, 0);
    let g = corner.cell_center(1, 1);
    assert!(planner_c.find_path(s, g).is_none());
    assert!(find_path(&corner, s, g).is_none());
    if let Some(p) = planner_c.find_path(corner.cell_center(0, 0), corner.cell_center(2, 2)) {
        validate_path(
            &corner,
            &p,
            corner.cell_center(0, 0),
            corner.cell_center(2, 2),
        );
    }

    let empty = flat_grid(0, 0, 1.0, Vec2::ZERO, 1.0);
    let planner_e = NavPlanner::new(empty);
    assert!(planner_e.find_path(Vec2::ZERO, Vec2::ZERO).is_none());
    assert!(!planner_e.flow_field((0, 0)).is_reachable());
}

#[test]
fn planner_matches_find_path_on_random_maps() {
    let mut rng = TestRng::new(0xDEADBEEF);
    for case in 0..12 {
        let w = 24 + (case % 3) * 9;
        let d = 24 + ((case * 7) % 3) * 8;
        let origin = Vec2::new(-(w as f32) * 0.7, -(d as f32) * 0.4);
        let grid = random_grid(&mut rng, w, d, origin);
        let planner = NavPlanner::new(grid.clone());
        for _ in 0..25 {
            let Some((a, b)) = find_walkable_pair(&grid, &mut rng) else {
                continue;
            };
            let s = grid.cell_center(a.0, a.1);
            let g = grid.cell_center(b.0, b.1);
            let expected = find_path(&grid, s, g);
            let got = planner.find_path(s, g);
            match (got, expected) {
                (None, None) => {}
                (Some(p), Some(_)) => validate_path(&grid, &p, s, g),
                (g, e) => panic!(
                    "case {case}: reachability mismatch for {a:?}->{b:?}: got={:?} expected={:?}",
                    g.is_some(),
                    e.is_some()
                ),
            }
        }
    }
}

#[test]
fn planner_dynamic_updates_stay_consistent() {
    let mut rng = TestRng::new(2024);
    let mut grid = flat_grid(36, 36, 1.0, Vec2::ZERO, 1.0);
    let mut planner = NavPlanner::new(grid.clone());
    // Build a vertical wall with one gap at z = 30.
    for z in 0..36 {
        if z != 30 {
            grid.set_surface(18, z, None);
            planner.set_surface(18, z, None);
        }
    }
    let s = grid.cell_center(5, 5);
    let g = grid.cell_center(30, 5);
    let p = planner.find_path(s, g).unwrap();
    validate_path(&grid, &p, s, g);
    assert!(find_path(&grid, s, g).is_some());

    // Close the gap: path becomes unreachable in both implementations.
    grid.set_surface(18, 30, None);
    planner.set_surface(18, 30, None);
    assert!(planner.find_path(s, g).is_none());
    assert!(find_path(&grid, s, g).is_none());

    // Open a new gap at z = 10; path reappears and stays legal.
    grid.set_surface(18, 10, Some(0.0));
    planner.set_surface(18, 10, Some(0.0));
    let p2 = planner.find_path(s, g).unwrap();
    validate_path(&grid, &p2, s, g);
    assert!(
        p2.waypoints
            .iter()
            .any(|w| grid.world_to_cell(*w) == Some((18, 10)))
    );

    // Height edits create and remove step barriers, updates remain consistent.
    for step in 0..10 {
        let cx = rng.next_usize(36) as i32;
        let cz = rng.next_usize(36) as i32;
        let h = if rng.next_usize(3) == 0 {
            None
        } else {
            Some(rng.next_usize(3) as f32)
        };
        grid.set_surface(cx, cz, h);
        planner.set_surface(cx, cz, h);
        let Some((a, b)) = find_walkable_pair(&grid, &mut rng) else {
            continue;
        };
        let s = grid.cell_center(a.0, a.1);
        let gg = grid.cell_center(b.0, b.1);
        let expected = find_path(&grid, s, gg);
        let got = planner.find_path(s, gg);
        assert_eq!(got.is_some(), expected.is_some(), "step {step}");
        if let Some(p) = got {
            validate_path(&grid, &p, s, gg);
        }
    }

    // flow_field uses the current grid.
    let ff_planner = planner.flow_field((30, 5));
    let ff_direct = FlowField::compute(&grid, (30, 5));
    assert_eq!(ff_planner.distances(), ff_direct.distances());
    assert_eq!(ff_planner.is_reachable(), ff_direct.is_reachable());
}

#[test]
fn planner_is_send_sync_and_concurrent_safe() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<NavPlanner>();
    assert_send_sync::<NavGrid>();
    assert_send_sync::<FlowField>();

    let grid = flat_grid(40, 40, 1.0, Vec2::ZERO, 1.0);
    let planner = NavPlanner::new(grid.clone());
    let s = grid.cell_center(1, 1);
    let g = grid.cell_center(38, 38);
    let expected = planner.find_path(s, g);
    assert!(expected.is_some());
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let planner = &planner;
            let expected = expected.clone();
            handles.push(scope.spawn(move || {
                for _ in 0..5 {
                    assert_eq!(planner.find_path(s, g), expected);
                }
                let ff = planner.flow_field((38, 38));
                assert!(ff.is_reachable());
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
    });
}

#[test]
fn planner_large_map_above_fallback_limit_matches_grid_astar() {
    let mut rng = TestRng::new(0x5EED);
    let w = 260usize;
    let d = 260usize;
    assert!(w * d > 65_536);
    let mut heights = Vec::with_capacity(w * d);
    for _ in 0..w * d {
        if rng.next_usize(100) < 18 {
            heights.push(None);
        } else {
            heights.push(Some(rng.next_usize(2) as f32));
        }
    }
    let grid = NavGrid::from_surface_heights(w, d, 1.0, Vec2::new(-50.0, -70.0), 1.0, heights);
    let planner = NavPlanner::new(grid.clone());
    // Long-distance queries across the map (definitely above the grid-A* fallback limit).
    let walkable: Vec<(i32, i32)> = (0..d as i32)
        .flat_map(|z| (0..w as i32).map(move |x| (x, z)))
        .filter(|&(x, z)| grid.is_walkable(x, z))
        .collect();
    assert!(walkable.len() > 20_000);
    let mut some_count = 0usize;
    for attempt in 0..4 {
        let a = walkable[(attempt * 7919) % walkable.len()];
        let b = walkable[(walkable.len() - 1 - (attempt * 4999) % walkable.len()) % walkable.len()];
        let s = grid.cell_center(a.0, a.1);
        let g = grid.cell_center(b.0, b.1);
        let expected = find_path(&grid, s, g);
        let got = planner.find_path(s, g);
        assert_eq!(
            got.is_some(),
            expected.is_some(),
            "reachability mismatch on large map: {a:?} -> {b:?}"
        );
        if let Some(p) = got {
            validate_path(&grid, &p, s, g);
            some_count += 1;
        }
    }
    assert!(some_count > 0, "large random map test should find paths");
}

#[test]
fn world_to_cell_exact_reciprocal_matches_division_bitwise() {
    fn legacy(grid: &NavGrid, pos: Vec2) -> Option<(i32, i32)> {
        if !pos.is_finite() {
            return None;
        }
        let fx = ((pos.x - grid.origin().x) / grid.cell_size()).floor();
        let fz = ((pos.y - grid.origin().y) / grid.cell_size()).floor();
        if !fx.is_finite() || !fz.is_finite() {
            return None;
        }
        if fx < 0.0 || fz < 0.0 {
            return None;
        }
        if fx as f64 >= grid.width() as f64 || fz as f64 >= grid.depth() as f64 {
            return None;
        }
        Some((fx as i32, fz as i32))
    }

    let mut rng = TestRng::new(0x10CA7);
    for &cs in &[0.25_f32, 0.5, 1.0, 2.0, 4.0, 0.1, 0.65, 1.5] {
        for &origin in &[
            Vec2::new(0.0, 0.0),
            Vec2::new(-7.5, 3.25),
            Vec2::new(123.4, -45.6),
        ] {
            let grid = flat_grid(48, 37, cs, origin, 1.0);
            for _ in 0..2000 {
                let x = origin.x + (rng.next_u64() as f32 / u64::MAX as f32) * 55.0 * cs;
                let z = origin.y + (rng.next_u64() as f32 / u64::MAX as f32) * 42.0 * cs;
                let p = Vec2::new(x, z);
                assert_eq!(grid.world_to_cell(p), legacy(&grid, p), "cs={cs} p={p:?}");
            }
            // 单元边界附近（含上下相邻 f32 位模式）必须与除法旧公式逐位一致。
            for cz in -1..=4 {
                for cx in -1..=4 {
                    let bx = origin.x + cx as f32 * cs;
                    let bz = origin.y + cz as f32 * cs;
                    for &dx in &[-1i32, 0, 1, 2] {
                        for &dz in &[-1i32, 0, 1, 2] {
                            let px = f32::from_bits(bx.to_bits().wrapping_add_signed(dx));
                            let pz = f32::from_bits(bz.to_bits().wrapping_add_signed(dz));
                            let p = Vec2::new(px, pz);
                            assert_eq!(
                                grid.world_to_cell(p),
                                legacy(&grid, p),
                                "boundary cs={cs} p={p:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn planner_smoke_large_map() {
    let mut rng = TestRng::new(99);
    let w = 80;
    let d = 80;
    let grid = random_grid(&mut rng, w, d, Vec2::ZERO);
    let planner = NavPlanner::new(grid.clone());
    for _ in 0..30 {
        let Some((a, b)) = find_walkable_pair(&grid, &mut rng) else {
            continue;
        };
        let s = grid.cell_center(a.0, a.1);
        let g = grid.cell_center(b.0, b.1);
        let expected = find_path(&grid, s, g);
        let got = planner.find_path(s, g);
        assert_eq!(got.is_some(), expected.is_some());
        if let Some(p) = got {
            validate_path(&grid, &p, s, g);
        }
    }
    let ff = planner.flow_field((40, 40));
    let _ = ff.distances().len();
}
