use crate::{Aabb, Octree, SpatialHash};
use craft_core::{Vec2, Vec3};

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
    fn f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u32 << 24) as f32
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32()
    }
}

#[test]
fn spatial_new_clamps_cell_size() {
    for cs in [
        0.0f32,
        -1.0,
        -1e9,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ] {
        let s = SpatialHash::new(cs);
        assert!(s.cell_size().is_finite() && s.cell_size() > 0.0);
    }
    assert!((SpatialHash::new(2.0).cell_size() - 2.0).abs() < 1e-6);
}

#[test]
fn spatial_insert_replace_and_stats() {
    let mut s = SpatialHash::new(2.0);
    s.insert(5, Vec2::new(0.5, 0.5));
    s.insert(1, Vec2::new(0.5, 0.5));
    s.insert(3, Vec2::new(10.5, 10.5));
    s.insert(5, Vec2::new(10.5, 10.5));
    assert_eq!(s.len(), 3);
    assert!(!s.is_empty());
    let st = s.stats();
    assert_eq!(st.occupied_cells, 2);
    assert_eq!(st.entries, 3);
    assert_eq!(st.max_bucket, 2);
    let mut out = vec![99];
    s.query_radius(Vec2::new(0.5, 0.5), 0.1, &mut out);
    assert_eq!(out, vec![1]);
    s.query_radius(Vec2::new(10.5, 10.5), 0.1, &mut out);
    assert_eq!(out, vec![3, 5]);
    s.clear();
    assert!(s.is_empty());
    assert_eq!(s.stats(), Default::default());
    s.query_radius(Vec2::new(0.5, 0.5), 100.0, &mut out);
    assert!(out.is_empty());
}

#[test]
fn spatial_radius_boundary_and_invalid() {
    let mut s = SpatialHash::new(1.0);
    s.insert(2, Vec2::new(1.0, 0.0));
    s.insert(1, Vec2::new(0.0, 0.0));
    s.insert(3, Vec2::new(1.0001, 0.0));
    let mut out = Vec::new();
    s.query_radius(Vec2::ZERO, 1.0, &mut out);
    assert_eq!(out, vec![1, 2]);
    s.query_radius(Vec2::ZERO, 0.0, &mut out);
    assert_eq!(out, vec![1]);
    s.query_radius(Vec2::ZERO, -1.0, &mut out);
    assert!(out.is_empty());
    s.query_radius(Vec2::ZERO, f32::NAN, &mut out);
    assert!(out.is_empty());
    s.query_radius(Vec2::new(f32::NAN, 0.0), 1.0, &mut out);
    assert!(out.is_empty());
    s.query_radius(Vec2::ZERO, 100.0, &mut out);
    assert_eq!(out, vec![1, 2, 3]);
}

#[test]
fn spatial_aabb_boundary_sorted_and_nan_safe() {
    let mut s = SpatialHash::new(2.0);
    s.insert(9, Vec2::new(2.0, 2.0));
    s.insert(4, Vec2::new(0.0, 0.0));
    s.insert(7, Vec2::new(-1.0, 3.0));
    s.insert(11, Vec2::new(f32::NAN, 1.0));
    s.insert(12, Vec2::new(1.0, f32::INFINITY));
    assert_eq!(s.len(), 3);
    let mut out = Vec::new();
    s.query_aabb(Vec2::new(0.0, 0.0), Vec2::new(2.0, 2.0), &mut out);
    assert_eq!(out, vec![4, 9]);
    s.query_aabb(Vec2::new(2.0, 2.0), Vec2::new(0.0, 0.0), &mut out);
    assert_eq!(out, vec![4, 9]);
    s.query_aabb(Vec2::new(-2.0, 2.0), Vec2::new(0.0, 4.0), &mut out);
    assert_eq!(out, vec![7]);
    s.query_aabb(Vec2::new(f32::NAN, 0.0), Vec2::new(1.0, 1.0), &mut out);
    assert!(out.is_empty());
}

#[test]
fn spatial_rebuild_and_reuse_output() {
    let mut s = SpatialHash::new(1.0);
    let items: Vec<(u32, Vec2)> = (0..50)
        .map(|i| (i, Vec2::new(i as f32 * 0.5, 0.0)))
        .collect();
    s.rebuild(items.iter().copied());
    assert_eq!(s.len(), 50);
    let mut out = Vec::with_capacity(128);
    for _ in 0..100 {
        s.query_radius(Vec2::new(12.0, 0.0), 3.0, &mut out);
        assert!(out.windows(2).all(|w| w[0] < w[1]));
    }
    s.rebuild(Vec::<(u32, Vec2)>::new());
    assert!(s.is_empty());
    s.rebuild([(7u32, Vec2::new(-5.0, -5.0))]);
    assert_eq!(s.len(), 1);
    s.query_aabb(Vec2::new(-6.0, -6.0), Vec2::new(-4.0, -4.0), &mut out);
    assert_eq!(out, vec![7]);
}

#[test]
fn spatial_matches_bruteforce_random() {
    let mut rng = TestRng::new(0xC0FFEE);
    for cell_size in [0.5f32, 2.0, 7.5] {
        let mut s = SpatialHash::new(cell_size);
        let mut points: Vec<(u32, Vec2)> = Vec::new();
        for i in 0..300u32 {
            let p = Vec2::new(rng.range(-50.0, 50.0), rng.range(-50.0, 50.0));
            if i % 7 == 0 && !points.is_empty() {
                let dup = points[rng.next_u64() as usize % points.len()].0;
                s.insert(dup, p);
                if let Some(e) = points.iter_mut().find(|(id, _)| *id == dup) {
                    e.1 = p;
                }
            } else {
                s.insert(i, p);
                points.push((i, p));
            }
        }
        assert_eq!(s.len(), points.len());
        let mut out = Vec::new();
        for _ in 0..80 {
            let c = Vec2::new(rng.range(-55.0, 55.0), rng.range(-55.0, 55.0));
            let r = rng.range(0.0, 15.0);
            s.query_radius(c, r, &mut out);
            let mut expect: Vec<u32> = points
                .iter()
                .filter(|(_, p)| (*p - c).length_squared() <= r * r)
                .map(|(id, _)| *id)
                .collect();
            expect.sort_unstable();
            assert_eq!(out, expect);
        }
        for _ in 0..80 {
            let a = Vec2::new(rng.range(-60.0, 60.0), rng.range(-60.0, 60.0));
            let b = a + Vec2::new(rng.range(-20.0, 20.0), rng.range(-20.0, 20.0));
            let lo = a.min(b);
            let hi = a.max(b);
            s.query_aabb(lo, hi, &mut out);
            let mut expect: Vec<u32> = points
                .iter()
                .filter(|(_, p)| p.x >= lo.x && p.x <= hi.x && p.y >= lo.y && p.y <= hi.y)
                .map(|(id, _)| *id)
                .collect();
            expect.sort_unstable();
            assert_eq!(out, expect);
        }
    }
}

#[test]
fn spatial_smoke_large() {
    let mut s = SpatialHash::new(2.0);
    let items: Vec<(u32, Vec2)> = (0..5000u32)
        .map(|i| (i, Vec2::new((i % 100) as f32 * 2.0, (i / 100) as f32 * 2.0)))
        .collect();
    s.rebuild(items);
    let mut out = Vec::with_capacity(256);
    let mut total = 0usize;
    for i in 0..1000 {
        let c = Vec2::new((i % 100) as f32 * 2.0, ((i * 37) % 50) as f32 * 2.0);
        s.query_radius(c, 3.0, &mut out);
        total += out.len();
    }
    assert!(total > 0);
}

fn brute_ray(origin: Vec3, dir: Vec3, maxd: f32, items: &[(Aabb, u32)]) -> Option<(u32, f32)> {
    let d = dir.normalize();
    let mut best: Option<(f32, u32)> = None;
    for (b, v) in items {
        let mut tmin = 0.0f32;
        let mut tmax = maxd;
        let mut ok = true;
        for axis in 0..3 {
            let (o, dd, lo, hi) = match axis {
                0 => (origin.x, d.x, b.min.x, b.max.x),
                1 => (origin.y, d.y, b.min.y, b.max.y),
                _ => (origin.z, d.z, b.min.z, b.max.z),
            };
            if dd.abs() < 1e-12 {
                if o < lo || o > hi {
                    ok = false;
                    break;
                }
            } else {
                let inv = 1.0 / dd;
                let (t1, t2) = {
                    let a = (lo - o) * inv;
                    let c = (hi - o) * inv;
                    if a <= c { (a, c) } else { (c, a) }
                };
                tmin = tmin.max(t1);
                tmax = tmax.min(t2);
                if tmin > tmax {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let better = match best {
                None => true,
                Some((bd, bv)) => tmin < bd || (tmin == bd && *v < bv),
            };
            if better {
                best = Some((tmin, *v));
            }
        }
    }
    best.map(|(t, v)| (v, t))
}

#[test]
fn octree_empty_and_edge_cases() {
    let tree: Octree<u32> = Octree::new(Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0)), 0, 0);
    assert!(tree.is_empty());
    assert_eq!(tree.len(), 0);
    let mut out = vec![1];
    tree.query_aabb(&Aabb::new(Vec3::splat(-2.0), Vec3::splat(2.0)), &mut out);
    assert!(out.is_empty());
    assert!(
        tree.raycast(Vec3::new(-5.0, 0.0, 0.0), Vec3::X, 100.0)
            .is_none()
    );
    let st = tree.stats();
    assert_eq!(st.items, 0);
    assert_eq!(st.nodes, 1);
    assert_eq!(st.max_depth_reached, 0);

    let mut tree: Octree<u32> = Octree::new(Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0)), 1, 4);
    // NaN / non-finite AABB and out-of-root AABB must not panic.
    tree.insert(Aabb::new(Vec3::splat(f32::NAN), Vec3::splat(1.0)), 1);
    tree.insert(Aabb::new(Vec3::splat(5.0), Vec3::splat(6.0)), 2);
    assert_eq!(tree.len(), 2);
    tree.query_aabb(&Aabb::new(Vec3::splat(5.0), Vec3::splat(6.0)), &mut out);
    assert_eq!(out, vec![2]);
    assert!(
        tree.raycast(Vec3::new(f32::NAN, 0.0, 0.0), Vec3::X, 10.0)
            .is_none()
    );
    assert!(tree.raycast(Vec3::ZERO, Vec3::X, -1.0).is_none());
    assert!(tree.raycast(Vec3::ZERO, Vec3::ZERO, 10.0).is_none());
    assert!(tree.raycast(Vec3::ZERO, Vec3::X, f32::NAN).is_none());
}

#[test]
fn octree_query_matches_bruteforce_and_order() {
    let mut rng = TestRng::new(12345);
    for (cap, depth) in [(1usize, 6u32), (4, 4), (8, 2)] {
        let root = Aabb::new(Vec3::splat(-64.0), Vec3::splat(64.0));
        let mut tree = Octree::new(root, cap, depth);
        let mut items: Vec<(Aabb, u32)> = Vec::new();
        for i in 0..400u32 {
            let c = Vec3::new(
                rng.range(-70.0, 70.0),
                rng.range(-20.0, 20.0),
                rng.range(-70.0, 70.0),
            );
            let h = Vec3::new(
                rng.range(0.0, 4.0),
                rng.range(0.0, 2.0),
                rng.range(0.0, 4.0),
            );
            let b = Aabb::from_center_half(c, h);
            tree.insert(b, i);
            items.push((b, i));
        }
        assert_eq!(tree.len(), 400);
        let st = tree.stats();
        assert_eq!(st.items, 400);
        assert!(st.nodes >= 1);
        assert!(st.max_depth_reached <= depth);
        let mut out = Vec::new();
        for _ in 0..60 {
            let c = Vec3::new(
                rng.range(-75.0, 75.0),
                rng.range(-25.0, 25.0),
                rng.range(-75.0, 75.0),
            );
            let h = Vec3::new(
                rng.range(0.0, 10.0),
                rng.range(0.0, 10.0),
                rng.range(0.0, 10.0),
            );
            let q = Aabb::from_center_half(c, h);
            tree.query_aabb(&q, &mut out);
            let expect: Vec<u32> = items
                .iter()
                .filter(|(b, _)| b.intersects(&q))
                .map(|(_, v)| *v)
                .collect();
            assert_eq!(out, expect);
        }
        // Exact duplicate boxes must preserve insertion order deterministically.
        let same = Aabb::new(Vec3::splat(1.0), Vec3::splat(2.0));
        let mut t2: Octree<u32> = Octree::new(root, 1, 4);
        for v in [9u32, 3, 7, 1] {
            t2.insert(same, v);
        }
        t2.query_aabb(&same, &mut out);
        assert_eq!(out, vec![9, 3, 7, 1]);
    }
}

#[test]
fn octree_raycast_matches_bruteforce() {
    let mut rng = TestRng::new(777);
    let root = Aabb::new(Vec3::splat(-32.0), Vec3::splat(32.0));
    let mut tree = Octree::new(root, 3, 5);
    let mut items: Vec<(Aabb, u32)> = Vec::new();
    for i in 0..250u32 {
        let c = Vec3::new(
            rng.range(-30.0, 30.0),
            rng.range(-10.0, 10.0),
            rng.range(-30.0, 30.0),
        );
        let h = Vec3::new(
            rng.range(0.1, 2.0),
            rng.range(0.1, 2.0),
            rng.range(0.1, 2.0),
        );
        let b = Aabb::from_center_half(c, h);
        tree.insert(b, i);
        items.push((b, i));
    }
    let dirs = [
        Vec3::X,
        Vec3::NEG_X,
        Vec3::Y,
        Vec3::NEG_Y,
        Vec3::Z,
        Vec3::NEG_Z,
        Vec3::new(1.0, 0.3, 0.7).normalize(),
        Vec3::new(-0.4, -0.2, 0.9).normalize(),
    ];
    for _ in 0..200 {
        let o = Vec3::new(
            rng.range(-40.0, 40.0),
            rng.range(-15.0, 15.0),
            rng.range(-40.0, 40.0),
        );
        let d = dirs[rng.next_u64() as usize % dirs.len()];
        let maxd = rng.range(0.0, 120.0);
        let got = tree.raycast(o, d, maxd);
        let expect = brute_ray(o, d, maxd, &items);
        match (got, expect) {
            (None, None) => {}
            (Some((gv, gd)), Some((ev, ed))) => {
                assert_eq!(gv, ev, "dir={d:?} o={o:?}");
                assert!((gd - ed).abs() < 1e-4, "gd={gd} ed={ed}");
            }
            (g, e) => panic!("mismatch got={g:?} expect={e:?}"),
        }
    }
}

#[test]
fn octree_raycast_tie_breaks_by_insertion_order() {
    let root = Aabb::new(Vec3::splat(-10.0), Vec3::splat(10.0));
    let mut tree = Octree::new(root, 1, 3);
    let b1 = Aabb::new(Vec3::new(2.0, -1.0, -1.0), Vec3::new(3.0, 1.0, 1.0));
    let b2 = Aabb::new(Vec3::new(4.0, -1.0, -1.0), Vec3::new(5.0, 1.0, 1.0));
    tree.insert(b1, 100);
    tree.insert(b2, 50);
    let (v, d) = tree
        .raycast(Vec3::new(0.0, 0.0, 0.0), Vec3::X, 10.0)
        .unwrap();
    assert_eq!(v, 100);
    assert!((d - 2.0).abs() < 1e-5);
    assert!(tree.raycast(Vec3::ZERO, Vec3::X, 1.9).is_none());
    let (v2, d2) = tree.raycast(Vec3::ZERO, Vec3::X, 2.0).unwrap();
    assert_eq!(v2, 100);
    assert!((d2 - 2.0).abs() < 1e-5);
    // Origin inside the box hits at distance 0.
    let (v3, d3) = tree
        .raycast(Vec3::new(2.5, 0.0, 0.0), Vec3::X, 10.0)
        .unwrap();
    assert_eq!(v3, 100);
    assert_eq!(d3, 0.0);
}

#[test]
fn spatial_huge_queries_match_full_scan_and_return_fast() {
    let mut rng = TestRng::new(4242);
    let mut s = SpatialHash::new(2.0);
    let mut points: Vec<(u32, Vec2)> = Vec::new();
    for i in 0..200u32 {
        let p = Vec2::new(rng.range(-1000.0, 1000.0), rng.range(-1000.0, 1000.0));
        s.insert(i, p);
        points.push((i, p));
    }
    // Huge radii / AABBs must match a brute-force scan and not iterate a huge
    // grid of empty cells.
    let mut out = Vec::new();
    for &(center, radius) in &[
        (Vec2::new(0.0, 0.0), 1e6f32),
        (Vec2::new(-500.0, 300.0), 2500.0),
        (Vec2::new(0.0, 0.0), f32::INFINITY),
    ] {
        let t0 = std::time::Instant::now();
        s.query_radius(center, radius, &mut out);
        assert!(t0.elapsed().as_millis() < 500, "huge query too slow");
        let mut expect: Vec<u32> = points
            .iter()
            .filter(|(_, p)| (*p - center).length_squared() <= radius * radius)
            .map(|(id, _)| *id)
            .collect();
        expect.sort_unstable();
        assert_eq!(out, expect);
    }
    for &(lo, hi) in &[
        (Vec2::new(-1e6, -1e6), Vec2::new(1e6, 1e6)),
        (Vec2::new(-2e5, -2e5), Vec2::new(2e5, 2e5)),
        (Vec2::new(5000.0, 5000.0), Vec2::new(6000.0, 6000.0)),
    ] {
        let t0 = std::time::Instant::now();
        s.query_aabb(lo, hi, &mut out);
        assert!(t0.elapsed().as_millis() < 500, "huge query too slow");
        let mut expect: Vec<u32> = points
            .iter()
            .filter(|(_, p)| p.x >= lo.x && p.x <= hi.x && p.y >= lo.y && p.y <= hi.y)
            .map(|(id, _)| *id)
            .collect();
        expect.sort_unstable();
        assert_eq!(out, expect);
    }
    // Very small entry count with astronomically distant positions.
    let mut tiny = SpatialHash::new(1.0);
    tiny.insert(3, Vec2::new(1e7, 2e7));
    tiny.insert(1, Vec2::new(-1e7, -2e7));
    tiny.query_radius(Vec2::new(0.0, 0.0), 1e9, &mut out);
    assert_eq!(out, vec![1, 3]);
    tiny.query_aabb(Vec2::new(-1e8, -1e8), Vec2::new(1e8, 1e8), &mut out);
    assert_eq!(out, vec![1, 3]);
}

#[test]
fn spatial_many_moves_keep_invariants() {
    let mut rng = TestRng::new(31337);
    let mut s = SpatialHash::new(1.0);
    let mut positions: Vec<(u32, Vec2)> = Vec::new();
    for id in 0..200u32 {
        let p = Vec2::new(rng.range(-20.0, 20.0), rng.range(-20.0, 20.0));
        s.insert(id, p);
        positions.push((id, p));
    }
    for _ in 0..5000 {
        let idx = rng.next_u64() as usize % positions.len();
        let p = Vec2::new(rng.range(-200.0, 200.0), rng.range(-200.0, 200.0));
        positions[idx].1 = p;
        s.insert(positions[idx].0, p);
    }
    let st = s.stats();
    assert_eq!(s.len(), 200);
    assert_eq!(st.entries, 200);
    assert!(st.occupied_cells <= 200);
    assert!(st.max_bucket <= 200);
    // A full-map AABB must return all ids sorted.
    let mut out = vec![999];
    s.query_aabb(
        Vec2::new(-1000.0, -1000.0),
        Vec2::new(1000.0, 1000.0),
        &mut out,
    );
    let mut expect: Vec<u32> = (0..200).collect();
    expect.sort_unstable();
    assert_eq!(out, expect);
    // Replacing an id with a duplicate position must not duplicate results.
    let p = positions[0].1;
    s.insert(positions[1].0, p);
    s.query_radius(p, 0.0, &mut out);
    assert!(out.len() <= 2);
    assert!(out.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn octree_smoke_large() {
    let root = Aabb::new(Vec3::splat(-128.0), Vec3::splat(128.0));
    let mut tree = Octree::new(root, 8, 6);
    for i in 0..3000u32 {
        let c = Vec3::new(
            ((i % 100) as f32 - 50.0) * 2.0,
            ((i / 100) as f32) * 0.5,
            (((i * 7) % 100) as f32 - 50.0) * 2.0,
        );
        tree.insert(Aabb::from_center_half(c, Vec3::splat(0.4)), i);
    }
    let mut out = Vec::with_capacity(256);
    let mut hits = 0usize;
    for i in 0..200 {
        let c = Vec3::new(
            ((i % 20) as f32 - 10.0) * 8.0,
            0.0,
            ((i % 17) as f32 - 8.0) * 8.0,
        );
        tree.query_aabb(&Aabb::from_center_half(c, Vec3::splat(3.0)), &mut out);
        hits += out.len();
    }
    assert!(hits > 0);
    let _ = tree.raycast(Vec3::new(-200.0, 0.0, 0.0), Vec3::X, 500.0);
}
