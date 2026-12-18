//! 阵型站位计算。
//!
//! 所有阵型以局部坐标表示：X 为横向（面向 +Z 时的右侧），Z 为纵深（+Z 为前方）。
//! 相邻站位中心距不小于 `spacing`（调用方传入 `2 * radius + 0.4`）。
//! 采用确定性整数排布，同一 (阵型, 人数, 间距) 始终得到相同结果。

use craft_core::Vec2;

use crate::Formation;

/// 返回 (站位偏移列表, 阵型半径)。阵型半径为所有站位偏移到中心的最大距离。
pub(crate) fn formation_offsets(
    formation: Formation,
    count: usize,
    spacing: f32,
) -> (Vec<Vec2>, f32) {
    if count == 0 {
        return (Vec::new(), 0.0);
    }
    let s = if spacing.is_finite() && spacing > 0.0 {
        spacing
    } else {
        1.1
    };
    let mut offsets = Vec::with_capacity(count);
    match formation {
        Formation::Line => {
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                offsets.push(Vec2::new((i as f32 - half) * s, 0.0));
            }
        }
        Formation::Column => {
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                offsets.push(Vec2::new(0.0, (i as f32 - half) * s));
            }
        }
        Formation::Square => {
            let cols = ((count as f32).sqrt().ceil() as usize).max(1);
            let rows = count.div_ceil(cols);
            let half_cols = (cols as f32 - 1.0) * 0.5;
            let half_rows = (rows as f32 - 1.0) * 0.5;
            for i in 0..count {
                let col = i % cols;
                let row = i / cols;
                let x = (col as f32 - half_cols) * s;
                let z = (row as f32 - half_rows) * s;
                offsets.push(Vec2::new(x, z));
            }
        }
        Formation::Wedge => {
            // 楔形：第 r 排有 r+1 个站位，尖端位于 +Z 前方，逐排向后展开。
            let mut rank = 0usize;
            'outer: while offsets.len() < count {
                for j in 0..=rank {
                    if offsets.len() >= count {
                        break 'outer;
                    }
                    let x = (j as f32 - rank as f32 * 0.5) * s;
                    let z = -(rank as f32) * s;
                    offsets.push(Vec2::new(x, z));
                }
                rank += 1;
            }
        }
        Formation::Loose => {
            // 散兵线：较宽横向间距，奇偶交错前后两排，整体居中。
            let loose_s = s * 1.5;
            let half = (count as f32 - 1.0) * 0.5;
            for i in 0..count {
                let x = (i as f32 - half) * loose_s;
                let z = if i % 2 == 0 { -0.6 * s } else { 0.6 * s };
                offsets.push(Vec2::new(x, z));
            }
        }
    }
    let radius = offsets.iter().map(|o| o.length()).fold(0.0f32, f32::max);
    (offsets, radius)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn min_pair_distance(offsets: &[Vec2]) -> f32 {
        let mut min_d = f32::INFINITY;
        for i in 0..offsets.len() {
            for j in (i + 1)..offsets.len() {
                min_d = min_d.min((offsets[i] - offsets[j]).length());
            }
        }
        min_d
    }

    #[test]
    fn all_formations_respect_min_spacing_and_count() {
        let spacing = 2.0 * 0.35 + 0.4;
        for formation in [
            Formation::Line,
            Formation::Column,
            Formation::Square,
            Formation::Wedge,
            Formation::Loose,
        ] {
            for count in [0usize, 1, 2, 5, 8, 32] {
                let (offsets, radius) = formation_offsets(formation, count, spacing);
                assert_eq!(offsets.len(), count, "{formation:?}/{count}");
                if count >= 2 {
                    assert!(
                        min_pair_distance(&offsets) >= spacing - 1e-3,
                        "{formation:?}/{count} spacing {}",
                        min_pair_distance(&offsets)
                    );
                }
                if count == 0 {
                    assert_eq!(radius, 0.0);
                } else {
                    assert!(radius.is_finite() && radius >= 0.0);
                }
            }
        }
    }

    #[test]
    fn formation_is_deterministic() {
        for formation in [
            Formation::Line,
            Formation::Column,
            Formation::Square,
            Formation::Wedge,
            Formation::Loose,
        ] {
            let a = formation_offsets(formation, 17, 1.1);
            let b = formation_offsets(formation, 17, 1.1);
            assert_eq!(a, b);
        }
    }
}
