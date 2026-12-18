//! 单 Chunk 面剔除 + 贪心合并 + 简单顶点 AO 网格生成。

use super::{BlockId, CHUNK_SIZE, MeshData, VoxelWorld};
use craft_core::IVec3;

#[derive(Copy, Clone)]
struct FaceSpec {
    normal: [i32; 3],
    axis: usize,
    u_axis: usize,
    v_axis: usize,
    positive: bool,
}

const FACES: [FaceSpec; 6] = [
    FaceSpec {
        normal: [1, 0, 0],
        axis: 0,
        u_axis: 1,
        v_axis: 2,
        positive: true,
    },
    FaceSpec {
        normal: [-1, 0, 0],
        axis: 0,
        u_axis: 2,
        v_axis: 1,
        positive: false,
    },
    FaceSpec {
        normal: [0, 1, 0],
        axis: 1,
        u_axis: 2,
        v_axis: 0,
        positive: true,
    },
    FaceSpec {
        normal: [0, -1, 0],
        axis: 1,
        u_axis: 0,
        v_axis: 2,
        positive: false,
    },
    FaceSpec {
        normal: [0, 0, 1],
        axis: 2,
        u_axis: 0,
        v_axis: 1,
        positive: true,
    },
    FaceSpec {
        normal: [0, 0, -1],
        axis: 2,
        u_axis: 1,
        v_axis: 0,
        positive: false,
    },
];

const CORNER_SU: [i32; 4] = [-1, 1, 1, -1];
const CORNER_SV: [i32; 4] = [-1, -1, 1, 1];

#[derive(Copy, Clone, PartialEq, Eq)]
struct MaskCell {
    id: BlockId,
    ao: [u8; 4],
}

fn axis_vec(axis: usize) -> [i32; 3] {
    match axis {
        0 => [1, 0, 0],
        1 => [0, 1, 0],
        _ => [0, 0, 1],
    }
}

fn ao_factor(ao: u8) -> f32 {
    match ao {
        0 => 0.50,
        1 => 0.67,
        2 => 0.84,
        _ => 1.0,
    }
}

fn sample_opaque(world: &VoxelWorld, pos: [i32; 3]) -> bool {
    let id = world.get_block(IVec3::new(pos[0], pos[1], pos[2]));
    world.is_opaque_id(id)
}

pub(crate) fn mesh_chunk(world: &VoxelWorld, chunk_pos: IVec3) -> MeshData {
    let mut out = MeshData::default();
    let Some(chunk) = world.chunks.get(&chunk_pos) else {
        return out;
    };
    if chunk.is_empty() {
        return out;
    }
    let origin = [
        chunk_pos.x * CHUNK_SIZE,
        chunk_pos.y * CHUNK_SIZE,
        chunk_pos.z * CHUNK_SIZE,
    ];
    let mut mask = vec![None::<MaskCell>; (CHUNK_SIZE * CHUNK_SIZE) as usize];
    let cs = CHUNK_SIZE as usize;

    for spec in FACES {
        let n = spec.normal;
        let uvec = axis_vec(spec.u_axis);
        let vvec = axis_vec(spec.v_axis);
        let nvec_f = [n[0] as f32, n[1] as f32, n[2] as f32];

        for slice in 0..CHUNK_SIZE {
            mask.fill(None);
            for v in 0..CHUNK_SIZE {
                for u in 0..CHUNK_SIZE {
                    let mut local = [0i32; 3];
                    local[spec.axis] = slice;
                    local[spec.u_axis] = u;
                    local[spec.v_axis] = v;
                    let id = chunk.get(local[0], local[1], local[2]);
                    if id.is_air() {
                        continue;
                    }
                    let nb_local = [
                        local[0] + n[0],
                        local[1] + n[1],
                        local[2] + n[2],
                    ];
                    let nb_world = [
                        origin[0] + nb_local[0],
                        origin[1] + nb_local[1],
                        origin[2] + nb_local[2],
                    ];
                    let nb_id = world.get_block(IVec3::new(
                        nb_world[0],
                        nb_world[1],
                        nb_world[2],
                    ));
                    if world.is_opaque_id(nb_id) {
                        continue;
                    }

                    let cell_world = [
                        origin[0] + local[0],
                        origin[1] + local[1],
                        origin[2] + local[2],
                    ];
                    let nb_base = [
                        cell_world[0] + n[0],
                        cell_world[1] + n[1],
                        cell_world[2] + n[2],
                    ];
                    let mut ao = [3u8; 4];
                    for corner in 0..4 {
                        let su = CORNER_SU[corner];
                        let sv = CORNER_SV[corner];
                        let s1 = sample_opaque(
                            world,
                            [
                                nb_base[0] + uvec[0] * su,
                                nb_base[1] + uvec[1] * su,
                                nb_base[2] + uvec[2] * su,
                            ],
                        );
                        let s2 = sample_opaque(
                            world,
                            [
                                nb_base[0] + vvec[0] * sv,
                                nb_base[1] + vvec[1] * sv,
                                nb_base[2] + vvec[2] * sv,
                            ],
                        );
                        let corner_occ = sample_opaque(
                            world,
                            [
                                nb_base[0] + uvec[0] * su + vvec[0] * sv,
                                nb_base[1] + uvec[1] * su + vvec[1] * sv,
                                nb_base[2] + uvec[2] * su + vvec[2] * sv,
                            ],
                        );
                        ao[corner] = if s1 && s2 {
                            0
                        } else {
                            3 - (s1 as u8 + s2 as u8 + corner_occ as u8)
                        };
                    }
                    mask[(v as usize) * cs + (u as usize)] = Some(MaskCell { id, ao });
                }
            }

            let mut v = 0usize;
            while v < cs {
                let mut u = 0usize;
                while u < cs {
                    let idx = v * cs + u;
                    let Some(cell) = mask[idx] else {
                        u += 1;
                        continue;
                    };
                    let mut w = 1usize;
                    while u + w < cs && mask[idx + w] == Some(cell) {
                        w += 1;
                    }
                    let mut h = 1usize;
                    'grow: while v + h < cs {
                        for k in 0..w {
                            if mask[(v + h) * cs + u + k] != Some(cell) {
                                break 'grow;
                            }
                        }
                        h += 1;
                    }
                    for dv in 0..h {
                        for du in 0..w {
                            mask[(v + dv) * cs + u + du] = None;
                        }
                    }

                    let color = world
                        .registry
                        .get(cell.id)
                        .map_or([1.0, 1.0, 1.0], |d| d.color);
                    let mut base = [0.0f32; 3];
                    base[spec.axis] = (origin[spec.axis] + slice) as f32
                        + if spec.positive { 1.0 } else { 0.0 };
                    base[spec.u_axis] = (origin[spec.u_axis] + u as i32) as f32;
                    base[spec.v_axis] = (origin[spec.v_axis] + v as i32) as f32;

                    let p0 = base;
                    let mut p1 = base;
                    let mut p2 = base;
                    let mut p3 = base;
                    for k in 0..3 {
                        p1[k] += uvec[k] as f32 * w as f32;
                        p2[k] += uvec[k] as f32 * w as f32 + vvec[k] as f32 * h as f32;
                        p3[k] += vvec[k] as f32 * h as f32;
                    }
                    let corners = [p0, p1, p2, p3];
                    let start = out.positions.len() as u32;
                    for (i, pos) in corners.into_iter().enumerate() {
                        let f = ao_factor(cell.ao[i]);
                        out.positions.push(pos);
                        out.normals.push(nvec_f);
                        out.colors
                            .push([color[0] * f, color[1] * f, color[2] * f, 1.0]);
                    }
                    out.indices.extend_from_slice(&[
                        start,
                        start + 1,
                        start + 2,
                        start,
                        start + 2,
                        start + 3,
                    ]);
                    u += w;
                }
                v += 1;
            }
        }
    }
    out
}
