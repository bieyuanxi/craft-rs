// GPU Compute 部件展开：把紧凑单位状态（80B/单位）按静态模型模板展开为 64B 实例。
// 部件动画逻辑与 CPU 路径（render/animation/attack.rs、pose.rs）保持一致。

struct GpuArrow {
    // pos.xyz, pad
    pos_kind: vec4<f32>,
    // quat xyzw（局部 +Z = 飞行方向）
    rot: vec4<f32>,
    // kind(0=Arrow,1=LongArrow), lod, absolute output slot, pad
    info: vec4<u32>,
}

struct GpuUnit {
    // pos.xyz, bob
    a: vec4<f32>,
    // yaw, lunge, lean, charge
    b: vec4<f32>,
    // walk_swing, spin_progress, aim_pitch_clamped, weapon_swap_progress
    c: vec4<f32>,
    // attack_progress, attack_envelope, pad, pad
    d: vec4<f32>,
    // kind, team, lod, flags(archetype | weapon_mode<<4 | attack_present<<5)
    info: vec4<u32>,
}

struct PartTemplate {
    // offset.xyz, color_index as f32
    offset_color: vec4<f32>,
    // size.xyz, pad
    size_pad: vec4<f32>,
    // quat xyzw
    rot: vec4<f32>,
}

struct ModelRange {
    start: u32,
    count: u32,
}

struct ExpandParams {
    unit_count: u32,
    extra_count: u32,
    max_instances: u32,
    arrow_count: u32,
    alpha: f32,
    elapsed: f32,
    pad_f32_a: f32,
    pad_f32_b: f32,
}

struct ActionParams {
    duration: f32,
    body_lunge: f32,
    body_lean: f32,
    decay: u32,
}

struct Instance {
    pos_scale: vec4<f32>,
    rot: vec4<f32>,
    color: vec4<f32>,
    shape: vec4<f32>,
}

struct PartState {
    offset: vec4<f32>,
    rot: vec4<f32>,
    size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> params: ExpandParams;
@group(0) @binding(1) var<storage, read> units: array<GpuUnit>;
@group(0) @binding(2) var<storage, read> parts: array<PartTemplate>;
@group(0) @binding(3) var<storage, read> ranges: array<ModelRange>;
@group(0) @binding(4) var<storage, read> palette: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read_write> out_instances: array<Instance>;
@group(0) @binding(6) var<storage, read> actions: array<ActionParams>;
@group(0) @binding(7) var<storage, read> arrows: array<GpuArrow>;

const PI: f32 = 3.141592653589793;
const TAU: f32 = 6.283185307179586;
const SPEAR_REST_PIVOT = vec3<f32>(0.0, 0.98, 0.50);
const SPEAR_GRIP_FRONT_Y: f32 = 1.12;
const SPEAR_GRIP_REAR_Y: f32 = 0.82;
const SPEAR_SHOULDER_LEFT = vec3<f32>(-0.24, 0.94, 0.22);
const SPEAR_SHOULDER_RIGHT = vec3<f32>(0.24, 0.94, 0.22);
const SPEAR_THRUST_TILT: f32 = 1.45;
const SPEAR_CHARGE_TILT: f32 = 1.12;
const ARCHER_AIM_PIVOT = vec3<f32>(0.0, 0.93, 0.0);
const GS_SWORD_START: u32 = 13u;
const GS_SWORD_END: u32 = 19u;
const GS_LEFT_ARM: u32 = 10u;
const GS_RIGHT_ARM: u32 = 11u;
const GS_LEFT_LEG: u32 = 0u;
const GS_RIGHT_LEG: u32 = 12u;
const GS_REST_PIVOT = vec3<f32>(0.46, 1.06, 0.16);
const GS_GRIP_L = vec3<f32>(0.42, 0.90, 0.20);
const GS_GRIP_R = vec3<f32>(0.46, 1.06, 0.20);
const GS_SHOULDER_L = vec3<f32>(-0.30, 1.24, 0.0);
const GS_SHOULDER_R = vec3<f32>(0.30, 1.24, 0.0);
const GS_SPIN_HAND_L = vec3<f32>(0.24, 1.06, 0.22);
const GS_SPIN_HAND_R = vec3<f32>(0.40, 1.06, 0.22);

fn quat_mul(a: vec4<f32>, b: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(
        a.w * b.xyz + b.w * a.xyz + cross(a.xyz, b.xyz),
        a.w * b.w - dot(a.xyz, b.xyz),
    );
}

fn quat_from_rotation_x(angle: f32) -> vec4<f32> {
    let half = angle * 0.5;
    return vec4<f32>(sin(half), 0.0, 0.0, cos(half));
}

fn quat_from_rotation_y(angle: f32) -> vec4<f32> {
    let half = angle * 0.5;
    return vec4<f32>(0.0, sin(half), 0.0, cos(half));
}

fn quat_from_rotation_z(angle: f32) -> vec4<f32> {
    let half = angle * 0.5;
    return vec4<f32>(0.0, 0.0, sin(half), cos(half));
}

fn rotate_vec(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let u = q.xyz;
    let s = q.w;
    return v + 2.0 * cross(u, cross(u, v) + s * v);
}

fn quat_from_rotation_arc(src_in: vec3<f32>, dst_in: vec3<f32>) -> vec4<f32> {
    let src = normalize(src_in);
    let dst = normalize(dst_in);
    let d = dot(src, dst);
    if (d > 0.999999) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    if (d < -0.999999) {
        var axis = cross(vec3<f32>(1.0, 0.0, 0.0), src);
        if (dot(axis, axis) < 1e-8) {
            axis = cross(vec3<f32>(0.0, 0.0, 1.0), src);
        }
        let a = normalize(axis);
        return vec4<f32>(a, 0.0);
    }
    return normalize(vec4<f32>(cross(src, dst), 1.0 + d));
}

fn lerp_yaw(a: f32, b: f32, t: f32) -> f32 {
    var delta = b - a;
    while (delta > PI) {
        delta -= TAU;
    }
    while (delta < -PI) {
        delta += TAU;
    }
    return a + delta * t;
}

fn smooth01(t_in: f32) -> f32 {
    let t = clamp(t_in, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn archer_pose(p: f32) -> vec3<f32> {
    var aim = 0.0;
    if (p < 0.12) {
        aim = 1.0;
    } else if (p < 0.38) {
        aim = 1.0 - smooth01((p - 0.12) / 0.26);
    } else if (p < 0.45) {
        aim = 0.0;
    } else {
        aim = smooth01((p - 0.45) / 0.35);
    }
    var draw = 0.0;
    if (p >= 0.45) {
        draw = smooth01((p - 0.45) / 0.45);
    }
    var recoil = 0.0;
    if (p < 0.10) {
        recoil = 1.0 - p / 0.10;
    }
    return vec3<f32>(aim, draw, recoil);
}

fn rotate_part_about(part: PartState, pivot: vec3<f32>, delta: vec4<f32>) -> PartState {
    var p = part;
    p.offset = vec4<f32>(pivot + rotate_vec(delta, p.offset.xyz - pivot), 0.0);
    p.rot = quat_mul(delta, p.rot);
    return p;
}

fn place_segment_between(part: PartState, src: vec3<f32>, dst: vec3<f32>) -> PartState {
    var p = part;
    let diff = dst - src;
    let len = max(length(diff), 0.001);
    p.offset = vec4<f32>((src + dst) * 0.5, 0.0);
    if (length(diff) > 1e-6) {
        p.rot = quat_from_rotation_arc(vec3<f32>(0.0, 1.0, 0.0), diff / len);
    }
    p.size.y = len;
    return p;
}

fn spear_grip_point(y: f32) -> vec3<f32> {
    return vec3<f32>(SPEAR_REST_PIVOT.x, y, SPEAR_REST_PIVOT.z);
}

fn apply_greatsword_slash(part: PartState, index: u32, env: f32) -> PartState {
    if (env <= 0.0) {
        return part;
    }
    var p = part;
    let delta = quat_mul(quat_from_rotation_x(env * 1.55), quat_from_rotation_z(env * -0.28));
    let pivot = vec3<f32>(0.36, 1.20, 0.02);
    let shift = vec3<f32>(0.0, 0.0, 0.16 * env);
    if (index >= GS_SWORD_START && index <= GS_SWORD_END) {
        let pt = pivot + shift + rotate_vec(delta, p.offset.xyz - pivot);
        p.offset = vec4<f32>(pt, 0.0);
        p.rot = quat_mul(delta, p.rot);
    } else if (index == GS_LEFT_ARM) {
        let pt = pivot + shift + rotate_vec(delta, GS_GRIP_L - pivot);
        p = place_segment_between(p, GS_SHOULDER_L, pt);
    } else if (index == GS_RIGHT_ARM) {
        let pt = pivot + shift + rotate_vec(delta, GS_GRIP_R - pivot);
        p = place_segment_between(p, GS_SHOULDER_R, pt);
    }
    return p;
}

fn apply_greatsword_spin(part: PartState, index: u32) -> PartState {
    var p = part;
    let tilt = quat_from_rotation_z(-PI * 0.5);
    if (index >= GS_SWORD_START && index <= GS_SWORD_END) {
        let pt = GS_REST_PIVOT + rotate_vec(tilt, p.offset.xyz - GS_REST_PIVOT);
        p.offset = vec4<f32>(pt, 0.0);
        p.rot = quat_mul(tilt, p.rot);
    } else if (index == GS_LEFT_ARM) {
        p = place_segment_between(p, GS_SHOULDER_L, GS_SPIN_HAND_L);
    } else if (index == GS_RIGHT_ARM) {
        p = place_segment_between(p, GS_SHOULDER_R, GS_SPIN_HAND_R);
    }
    return p;
}

fn apply_mounted_archer_attack(
    part: PartState,
    index: u32,
    progress: f32,
    envelope: f32,
    aim_pitch: f32,
    weapon_mode: u32,
    swap_raw: f32,
) -> PartState {
    var p = part;
    let env = envelope;
    let prog = progress;
    let swap = clamp(swap_raw, 0.0, 1.0);
    if (weapon_mode == 1u) {
        let pivot = vec3<f32>(0.24, 1.42, 0.02);
        let delta = quat_from_rotation_x(env * 1.45 + swap * 0.35);
        let shift = vec3<f32>(0.0, 0.0, 0.18 * env);
        if (index == 18u || index == 19u) {
            let pt = pivot + shift + rotate_vec(delta, p.offset.xyz - pivot);
            p.offset = vec4<f32>(pt, 0.0);
            p.rot = quat_mul(delta, p.rot);
        } else if (index == 14u) {
            let to = pivot + shift + rotate_vec(delta, vec3<f32>(0.30, 1.30, 0.20) - pivot);
            p = place_segment_between(p, vec3<f32>(-0.24, 1.46, 0.0), to);
        } else if (index == 15u) {
            let to = pivot + shift + rotate_vec(delta, vec3<f32>(0.36, 1.36, 0.20) - pivot);
            p = place_segment_between(p, vec3<f32>(0.24, 1.46, 0.0), to);
        }
    } else {
        let ap = archer_pose(prog);
        let aim = ap.x;
        let draw = ap.y;
        let recoil = ap.z;
        let lift = sin(PI * swap);
        let shoulder_l = vec3<f32>(-0.24, 1.46, 0.0);
        let shoulder_r = vec3<f32>(0.24, 1.46, 0.0);
        let grip = vec3<f32>(0.28, 1.40 + 0.06 * lift, 0.30 + 0.08 * aim - 0.05 * lift);
        let nock = grip + vec3<f32>(0.0, 0.0, -0.18 * draw);
        let pitch_delta = quat_from_rotation_x(-aim_pitch * aim);
        let pivot = vec3<f32>(0.24, 1.42, 0.0);
        if (index == 16u) {
            let pt = pivot + rotate_vec(pitch_delta, grip - pivot) - vec3<f32>(0.0, 0.0, 0.04 * recoil);
            p.offset = vec4<f32>(pt, 0.0);
            p.rot = quat_mul(quat_mul(quat_from_rotation_z(0.25 * lift), quat_from_rotation_x(-aim_pitch * aim)), p.rot);
            p.size = vec4<f32>(0.06, 0.86 + 0.16 * aim, 0.06, 0.0);
        } else if (index == 17u) {
            if (prog < 0.10) {
                p.size = vec4<f32>(0.001, 0.001, 0.001, 0.0);
            } else {
                let pt = pivot + rotate_vec(pitch_delta, nock - pivot);
                p.offset = vec4<f32>(pt.x, pt.y, pt.z + 0.12, 0.0);
                p.size = vec4<f32>(0.026, 0.52, 0.026, 0.0);
            }
        } else if (index == 14u) {
            let to = pivot + rotate_vec(pitch_delta, grip - pivot);
            p = place_segment_between(p, shoulder_l, to);
        } else if (index == 15u) {
            let to = pivot + rotate_vec(pitch_delta, nock - pivot);
            p = place_segment_between(p, shoulder_r, to);
        }
    }
    return p;
}

fn apply_part_attack(
    part: PartState,
    index: u32,
    archetype: u32,
    progress: f32,
    envelope: f32,
    aim_pitch: f32,
    spin_progress: f32,
    weapon_mode: u32,
    swap: f32,
) -> PartState {
    var p = part;
    if (archetype == 6u && spin_progress > 0.0) {
        return apply_greatsword_spin(p, index);
    }
    let env = envelope;
    let prog = progress;
    let pitch = aim_pitch;
    if (archetype == 0u) {
        if ((index == 6u || index == 7u) && env > 0.0) {
            p = rotate_part_about(p, vec3<f32>(0.30, 0.72, 0.05), quat_from_rotation_x(env * 1.35));
        }
    } else if (archetype == 1u) {
        let lower = smooth01(min(prog / 0.22, 1.0));
        var recover = 1.0;
        if (prog > 0.72) {
            recover = 1.0 - smooth01((prog - 0.72) / 0.28);
        }
        let level = lower * recover;
        let rot_delta = quat_from_rotation_x(SPEAR_THRUST_TILT * level);
        let thrust = vec3<f32>(0.0, 0.02, 0.52) * env;
        if (index == 4u || index == 5u) {
            let pt = SPEAR_REST_PIVOT + thrust + rotate_vec(rot_delta, p.offset.xyz - SPEAR_REST_PIVOT);
            p.offset = vec4<f32>(pt, 0.0);
            p.rot = quat_mul(rot_delta, p.rot);
        } else if (index == 7u) {
            let pt = SPEAR_REST_PIVOT + thrust + rotate_vec(rot_delta, spear_grip_point(SPEAR_GRIP_FRONT_Y) - SPEAR_REST_PIVOT);
            p = place_segment_between(p, SPEAR_SHOULDER_LEFT, pt);
        } else if (index == 8u) {
            let pt = SPEAR_REST_PIVOT + thrust + rotate_vec(rot_delta, spear_grip_point(SPEAR_GRIP_REAR_Y) - SPEAR_REST_PIVOT);
            p = place_segment_between(p, SPEAR_SHOULDER_RIGHT, pt);
        }
    } else if (archetype == 4u) {
        let ap = archer_pose(prog);
        let aim = ap.x;
        let draw = ap.y;
        let recoil = ap.z;
        if (index >= 4u && index <= 12u) {
            let nock = vec3<f32>(0.30, 0.84, 0.12 - 0.15 * draw);
            if (index == 5u) {
                p = place_segment_between(p, vec3<f32>(0.30, 1.33, 0.12), nock);
            } else if (index == 6u) {
                p = place_segment_between(p, vec3<f32>(0.30, 0.35, 0.12), nock);
            } else if (index == 11u || index == 12u) {
                if (prog < 0.10) {
                    p.size = vec4<f32>(0.001, 0.001, 0.001, 0.0);
                } else {
                    p.offset.z -= 0.15 * draw;
                }
            }
            p.offset.x -= 0.16 * aim;
            p.offset.y += 0.09 * aim;
            p.offset.z += 0.20 * aim - 0.035 * recoil;
        }
        let bow_offset = vec3<f32>(-0.16 * aim, 0.09 * aim, 0.20 * aim - 0.035 * recoil);
        let pitch_delta = quat_from_rotation_x(-pitch * aim);
        if (index >= 4u && index <= 12u) {
            p = rotate_part_about(p, ARCHER_AIM_PIVOT, pitch_delta);
        }
        if (index == 16u) {
            let pt = ARCHER_AIM_PIVOT + rotate_vec(pitch_delta, vec3<f32>(0.30, 0.84, 0.26) + bow_offset - ARCHER_AIM_PIVOT);
            p = place_segment_between(p, vec3<f32>(-0.25, 0.93, 0.0), pt);
        } else if (index == 17u) {
            let pt = ARCHER_AIM_PIVOT + rotate_vec(pitch_delta, vec3<f32>(0.30, 0.84, 0.12 - 0.15 * draw) + bow_offset - ARCHER_AIM_PIVOT);
            p = place_segment_between(p, vec3<f32>(0.24, 0.93, -0.10), pt);
        }
    } else if (archetype == 5u) {
        let ap = archer_pose(prog);
        let aim = ap.x;
        let draw = ap.y;
        let recoil = ap.z;
        if (index >= 5u && index <= 13u) {
            let nock = vec3<f32>(0.30, 0.84, 0.10 - 0.14 * draw);
            if (index == 6u) {
                p = place_segment_between(p, vec3<f32>(0.30, 1.48, 0.10), nock);
            } else if (index == 7u) {
                p = place_segment_between(p, vec3<f32>(0.30, 0.20, 0.10), nock);
            } else if (index == 12u || index == 13u) {
                if (prog < 0.10) {
                    p.size = vec4<f32>(0.001, 0.001, 0.001, 0.0);
                } else {
                    p.offset.z -= 0.14 * draw;
                }
            }
            p.offset.x -= 0.16 * aim;
            p.offset.y += 0.09 * aim;
            p.offset.z += 0.20 * aim - 0.035 * recoil;
        }
        let bow_offset = vec3<f32>(-0.16 * aim, 0.09 * aim, 0.20 * aim - 0.035 * recoil);
        let pitch_delta = quat_from_rotation_x(-pitch * aim);
        if (index >= 5u && index <= 13u) {
            p = rotate_part_about(p, ARCHER_AIM_PIVOT, pitch_delta);
        }
        if (index == 17u) {
            let pt = ARCHER_AIM_PIVOT + rotate_vec(pitch_delta, vec3<f32>(0.30, 0.84, 0.28) + bow_offset - ARCHER_AIM_PIVOT);
            p = place_segment_between(p, vec3<f32>(-0.25, 0.93, 0.0), pt);
        } else if (index == 18u) {
            let pt = ARCHER_AIM_PIVOT + rotate_vec(pitch_delta, vec3<f32>(0.30, 0.84, 0.10 - 0.14 * draw) + bow_offset - ARCHER_AIM_PIVOT);
            p = place_segment_between(p, vec3<f32>(0.24, 0.93, -0.10), pt);
        }
    } else if (archetype == 2u) {
        if ((index == 12u || index == 13u) && env > 0.0) {
            let c0 = vec3<f32>(0.30, 1.20, 0.06);
            let c1 = vec3<f32>(0.30, 1.22, 0.26);
            let delta = quat_from_rotation_x(1.15 * env);
            let pt = c0 + (c1 - c0) * env + vec3<f32>(0.0, -0.04 * env, 0.34 * env) + rotate_vec(delta, p.offset.xyz - c0);
            p.offset = vec4<f32>(pt, 0.0);
            p.rot = quat_mul(delta, p.rot);
        }
    } else if (archetype == 3u) {
        if (index >= 3u && index <= 5u && env > 0.0) {
            p.offset.z -= 0.24 * env;
            p.offset.y += 0.015 * env;
            p.rot = quat_mul(quat_from_rotation_x(-0.06 * env), p.rot);
        }
    } else if (archetype == 6u) {
        p = apply_greatsword_slash(p, index, env);
    } else if (archetype == 7u) {
        p = apply_mounted_archer_attack(p, index, prog, env, pitch, weapon_mode, swap);
    } else if (archetype == 8u) {
        var swing = 0.0;
        if (prog < 0.30) {
            swing = -smooth01(prog / 0.30);
        } else if (prog < 0.55) {
            swing = -1.0 + 2.0 * smooth01((prog - 0.30) / 0.25);
        } else {
            swing = 1.0 - smooth01((prog - 0.55) / 0.45);
        }
        let delta = quat_from_rotation_x(swing * 1.15);
        if (index == 7u) {
            p = rotate_part_about(p, vec3<f32>(0.25, 0.90, 0.0), delta);
        } else if (index == 8u) {
            p = rotate_part_about(p, vec3<f32>(0.25, 0.90, 0.0), delta);
            if (prog >= 0.50) {
                p.size = vec4<f32>(0.001, 0.001, 0.001, 0.0);
            }
        }
    }
    return p;
}

fn apply_charge_pose(part: PartState, index: u32, archetype: u32, charge_in: f32) -> PartState {
    if (charge_in <= 0.0) {
        return part;
    }
    var p = part;
    let c = clamp(charge_in, 0.0, 1.0);
    if (archetype == 2u) {
        if (index == 12u || index == 13u) {
            let c0 = vec3<f32>(0.30, 1.20, 0.06);
            let c1 = vec3<f32>(0.30, 1.16, 0.34);
            let delta = quat_from_rotation_x(1.30 * c);
            let pt = c0 + (c1 - c0) * c + rotate_vec(delta, p.offset.xyz - c0);
            p.offset = vec4<f32>(pt, 0.0);
            p.rot = quat_mul(delta, p.rot);
        }
    } else if (archetype == 1u) {
        let delta = quat_from_rotation_x(SPEAR_CHARGE_TILT * c);
        let shift = vec3<f32>(0.0, 0.0, 0.15) * c;
        if (index == 4u || index == 5u) {
            let pt = SPEAR_REST_PIVOT + shift + rotate_vec(delta, p.offset.xyz - SPEAR_REST_PIVOT);
            p.offset = vec4<f32>(pt, 0.0);
            p.rot = quat_mul(delta, p.rot);
        } else if (index == 7u) {
            let pt = SPEAR_REST_PIVOT + shift + rotate_vec(delta, spear_grip_point(SPEAR_GRIP_FRONT_Y) - SPEAR_REST_PIVOT);
            p = place_segment_between(p, SPEAR_SHOULDER_LEFT, pt);
        } else if (index == 8u) {
            let pt = SPEAR_REST_PIVOT + shift + rotate_vec(delta, spear_grip_point(SPEAR_GRIP_REAR_Y) - SPEAR_REST_PIVOT);
            p = place_segment_between(p, SPEAR_SHOULDER_RIGHT, pt);
        }
    }
    return p;
}

fn apply_walk_limbs(
    part: PartState,
    index: u32,
    archetype: u32,
    swing: f32,
    charge: f32,
    attacking: bool,
) -> PartState {
    if (abs(swing) < 1e-5) {
        return part;
    }
    var p = part;
    if (archetype == 0u) {
        if (index == 0u) {
            p = rotate_part_about(p, vec3<f32>(-0.09, 0.46, 0.0), quat_from_rotation_x(swing * 0.55));
        } else if (index == 8u) {
            p = rotate_part_about(p, vec3<f32>(0.09, 0.46, 0.0), quat_from_rotation_x(-swing * 0.55));
        } else if (index == 9u) {
            p = rotate_part_about(p, vec3<f32>(-0.27, 0.94, 0.0), quat_from_rotation_x(-swing * 0.42));
        } else if (index == 10u) {
            p = rotate_part_about(p, vec3<f32>(0.27, 0.94, 0.0), quat_from_rotation_x(swing * 0.42));
        } else if ((index == 4u || index == 5u) && !attacking) {
            p = rotate_part_about(p, vec3<f32>(-0.27, 0.94, 0.0), quat_from_rotation_x(-swing * 0.42));
        } else if ((index == 6u || index == 7u) && !attacking) {
            p = rotate_part_about(p, vec3<f32>(0.27, 0.94, 0.0), quat_from_rotation_x(swing * 0.42));
        }
    } else if (archetype == 1u) {
        if (index == 0u) {
            p = rotate_part_about(p, vec3<f32>(-0.09, 0.46, 0.0), quat_from_rotation_x(swing * 0.52));
        } else if (index == 6u) {
            p = rotate_part_about(p, vec3<f32>(0.09, 0.46, 0.0), quat_from_rotation_x(-swing * 0.52));
        }
    } else if (archetype == 4u) {
        if (index == 0u) {
            p = rotate_part_about(p, vec3<f32>(-0.08, 0.44, 0.0), quat_from_rotation_x(swing * 0.52));
        } else if (index == 15u) {
            p = rotate_part_about(p, vec3<f32>(0.08, 0.44, 0.0), quat_from_rotation_x(-swing * 0.52));
        } else if (index == 16u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(-0.25, 0.93, 0.0), quat_from_rotation_x(-swing * 0.40));
        } else if (index == 17u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(0.25, 0.93, 0.0), quat_from_rotation_x(swing * 0.40));
        } else if (index >= 4u && index <= 12u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(0.25, 0.93, 0.0), quat_from_rotation_x(swing * 0.32));
        }
    } else if (archetype == 5u) {
        if (index == 0u) {
            p = rotate_part_about(p, vec3<f32>(-0.08, 0.44, 0.0), quat_from_rotation_x(swing * 0.52));
        } else if (index == 16u) {
            p = rotate_part_about(p, vec3<f32>(0.08, 0.44, 0.0), quat_from_rotation_x(-swing * 0.52));
        } else if (index == 17u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(-0.25, 0.93, 0.0), quat_from_rotation_x(-swing * 0.40));
        } else if (index == 18u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(0.25, 0.93, 0.0), quat_from_rotation_x(swing * 0.40));
        } else if (index >= 5u && index <= 13u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(0.25, 0.93, 0.0), quat_from_rotation_x(swing * 0.32));
        }
    } else if (archetype == 2u) {
        let horse_amp = 0.72 * (1.0 + 0.35 * charge);
        let steady = max(1.0 - 0.7 * charge, 0.15);
        if (index == 4u || index == 7u) {
            p = rotate_part_about(p, vec3<f32>(p.offset.x, 0.60, p.offset.z), quat_from_rotation_x(swing * horse_amp));
        } else if (index == 5u || index == 6u) {
            p = rotate_part_about(p, vec3<f32>(p.offset.x, 0.60, p.offset.z), quat_from_rotation_x(-swing * horse_amp));
        } else if (index == 14u) {
            p = rotate_part_about(p, vec3<f32>(-0.28, 1.25, 0.04), quat_from_rotation_x(swing * 0.10));
        } else if (index == 15u) {
            p = rotate_part_about(p, vec3<f32>(0.28, 1.25, 0.04), quat_from_rotation_x(-swing * 0.10));
        } else if (index == 16u) {
            p = rotate_part_about(p, vec3<f32>(-0.24, 1.46, 0.0), quat_from_rotation_x(-swing * 0.18 * steady));
        } else if (index == 17u) {
            p = rotate_part_about(p, vec3<f32>(0.24, 1.46, 0.0), quat_from_rotation_x(swing * 0.18 * steady));
        }
    } else if (archetype == 8u) {
        if (index == 0u) {
            p = rotate_part_about(p, vec3<f32>(-0.09, 0.44, 0.0), quat_from_rotation_x(swing * 0.50));
        } else if (index == 5u) {
            p = rotate_part_about(p, vec3<f32>(0.09, 0.44, 0.0), quat_from_rotation_x(-swing * 0.50));
        } else if (index == 6u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(-0.25, 0.90, 0.0), quat_from_rotation_x(-swing * 0.38));
        } else if ((index == 7u || index == 8u) && !attacking) {
            p = rotate_part_about(p, vec3<f32>(0.25, 0.90, 0.0), quat_from_rotation_x(swing * 0.38));
        }
    } else if (archetype == 7u) {
        let horse_amp = 0.72;
        if (index == 4u || index == 7u) {
            p = rotate_part_about(p, vec3<f32>(p.offset.x, 0.60, p.offset.z), quat_from_rotation_x(swing * horse_amp));
        } else if (index == 5u || index == 6u) {
            p = rotate_part_about(p, vec3<f32>(p.offset.x, 0.60, p.offset.z), quat_from_rotation_x(-swing * horse_amp));
        } else if (index == 12u) {
            p = rotate_part_about(p, vec3<f32>(-0.28, 1.25, 0.04), quat_from_rotation_x(swing * 0.10));
        } else if (index == 13u) {
            p = rotate_part_about(p, vec3<f32>(0.28, 1.25, 0.04), quat_from_rotation_x(-swing * 0.10));
        } else if (index == 14u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(-0.24, 1.46, 0.0), quat_from_rotation_x(-swing * 0.18));
        } else if (index == 15u && !attacking) {
            p = rotate_part_about(p, vec3<f32>(0.24, 1.46, 0.0), quat_from_rotation_x(swing * 0.18));
        }
    } else if (archetype == 6u) {
        if (index == GS_LEFT_LEG) {
            p = rotate_part_about(p, vec3<f32>(-0.14, 0.62, 0.0), quat_from_rotation_x(swing * 0.50));
        } else if (index == GS_RIGHT_LEG) {
            p = rotate_part_about(p, vec3<f32>(0.14, 0.62, 0.0), quat_from_rotation_x(-swing * 0.50));
        }
    }
    return p;
}

fn srgb_to_linear(c_in: f32) -> f32 {
    if (c_in <= 0.04045) {
        return c_in / 12.92;
    }
    return pow((c_in + 0.055) / 1.055, 2.4);
}

fn write_arrow_instance(
    out_slot: u32,
    arrow_pos: vec3<f32>,
    arrow_rot: vec4<f32>,
    local_pos: vec3<f32>,
    local_rot: vec4<f32>,
    color: vec4<f32>,
    shape: vec3<f32>,
) {
    if (out_slot < params.max_instances) {
        let world_pos = arrow_pos + rotate_vec(arrow_rot, local_pos);
        let world_rot = quat_mul(arrow_rot, local_rot);
        out_instances[out_slot] = Instance(
            vec4<f32>(world_pos, 0.0),
            world_rot,
            color,
            vec4<f32>(shape, 0.0),
        );
    }
}

fn expand_arrow(arrow_index: u32) {
    let a = arrows[arrow_index];
    let pos = a.pos_kind.xyz;
    let rot = a.rot;
    let kind = a.info.x;
    let lod = a.info.y;
    let base_slot = a.info.z;
    var scale = 0.62;
    var fletch_srgb = vec3<f32>(0.98, 0.82, 0.32);
    if (kind == 1u) {
        scale = 0.72;
        fletch_srgb = vec3<f32>(0.72, 0.95, 0.42);
    }
    let fletch = vec4<f32>(
        srgb_to_linear(fletch_srgb.r),
        srgb_to_linear(fletch_srgb.g),
        srgb_to_linear(fletch_srgb.b),
        1.0,
    );
    let shaft = vec4<f32>(0.42, 0.18, 0.045, 1.0);
    let head = vec4<f32>(0.67, 0.75, 0.86, 1.0);
    let identity = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    if (lod >= 2u) {
        write_arrow_instance(
            base_slot,
            pos,
            rot,
            vec3<f32>(0.0, 0.0, 0.02 * scale),
            identity,
            fletch,
            vec3<f32>(0.10, 0.10, 0.95 * scale),
        );
        return;
    }
    if (lod == 1u) {
        write_arrow_instance(
            base_slot,
            pos,
            rot,
            vec3<f32>(0.0, 0.0, -0.04 * scale),
            identity,
            shaft,
            vec3<f32>(0.055, 0.055, 0.78 * scale),
        );
        write_arrow_instance(
            base_slot + 1u,
            pos,
            rot,
            vec3<f32>(0.0, 0.0, 0.36 * scale),
            quat_from_rotation_z(PI * 0.25),
            head,
            vec3<f32>(0.095, 0.095, 0.28 * scale),
        );
        return;
    }
    write_arrow_instance(
        base_slot,
        pos,
        rot,
        vec3<f32>(0.0, 0.0, -0.04 * scale),
        identity,
        shaft,
        vec3<f32>(0.055, 0.055, 0.78 * scale),
    );
    let head_rot = quat_from_rotation_z(PI * 0.25);
    write_arrow_instance(
        base_slot + 1u,
        pos,
        rot,
        vec3<f32>(0.0, 0.0, 0.355 * scale),
        head_rot,
        head,
        vec3<f32>(0.095, 0.095, 0.17 * scale),
    );
    write_arrow_instance(
        base_slot + 2u,
        pos,
        rot,
        vec3<f32>(0.0, 0.0, 0.455 * scale),
        head_rot,
        head,
        vec3<f32>(0.052, 0.052, 0.14 * scale),
    );
    for (var i = 0u; i < 3u; i = i + 1u) {
        let angle = TAU * f32(i) / 3.0;
        let radial = vec3<f32>(cos(angle), sin(angle), 0.0);
        let offset = (radial * 0.080 + vec3<f32>(0.0, 0.0, -0.315)) * scale;
        write_arrow_instance(
            base_slot + 3u + i,
            pos,
            rot,
            offset,
            quat_from_rotation_z(angle),
            fletch,
            vec3<f32>(0.115 * scale, 0.016, 0.22 * scale),
        );
    }
}

@compute @workgroup_size(64)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    let total_items = params.unit_count + params.arrow_count;
    if (idx >= total_items) {
        return;
    }
    if (idx >= params.unit_count) {
        expand_arrow(idx - params.unit_count);
        return;
    }
    let u = units[idx];
    let info = u.info;
    let kind = info.x;
    let id = info.y;
    let team = info.z & 255u;
    let lod = (info.z >> 8u) & 255u;
    let flags = info.w;
    let archetype = flags & 15u;
    let weapon_mode = (flags >> 4u) & 1u;
    let attack_valid = ((flags >> 5u) & 1u) != 0u;
    let moving_flag = ((flags >> 6u) & 1u) != 0u;
    let can_charge = ((flags >> 7u) & 1u) != 0u;
    let range = ranges[kind * 3u + lod];
    if (range.count == 0u) {
        return;
    }
    let start = params.extra_count + u32(u.d.y);

    let alpha = params.alpha;
    let elapsed = params.elapsed;
    let pos = u.b.xyz + (u.a.xyz - u.b.xyz) * alpha;
    let spin_raw = u.c.z;
    let spin_progress = clamp(spin_raw, 0.0, 1.0);
    var yaw = lerp_yaw(u.b.w, u.a.w, alpha);
    if (spin_progress > 0.0) {
        yaw += spin_progress * TAU * 2.0;
    }
    let moving = moving_flag && spin_progress <= 0.0;
    var charge = 0.0;
    if (can_charge && moving) {
        charge = clamp(u.c.y, 0.0, 1.0);
    }
    var walk_sin = 0.0;
    var bob = 0.0;
    if (moving) {
        let phase = elapsed * (9.0 + 2.5 * charge) + f32(id) * 0.37;
        walk_sin = sin(phase);
        bob = walk_sin * (0.06 + 0.05 * charge);
    }
    let attack_elapsed = u.c.x;
    let att = actions[kind * 2u + weapon_mode];
    let attack_present = attack_valid && spin_progress <= 0.0 && attack_elapsed < att.duration;
    var attack_progress = 0.0;
    var attack_envelope = 0.0;
    if (attack_present) {
        let prog = clamp(attack_elapsed / att.duration, 0.0, 1.0);
        attack_progress = prog;
        if (att.decay != 0u) {
            let t = 1.0 - prog;
            attack_envelope = t * t;
        } else {
            attack_envelope = sin(PI * prog);
        }
    }
    var lunge = 0.0;
    var lean = 0.0;
    if (attack_present) {
        lunge = att.body_lunge * attack_envelope;
        lean = att.body_lean * attack_envelope;
    }
    if (spin_progress > 0.0) {
        lean += 0.06 * abs(sin(spin_progress * TAU * 2.0));
    }
    if (charge > 0.0) {
        lunge += 0.14 * charge;
        lean += 0.18 * charge + walk_sin * 0.035 * charge;
    }
    let yaw_q = quat_from_rotation_y(yaw);
    let base = pos + vec3<f32>(0.0, bob, 0.0)
        + rotate_vec(yaw_q, vec3<f32>(0.0, 0.0, lunge));
    let lean_q = quat_mul(yaw_q, quat_from_rotation_x(lean));
    let body_q = select(lean_q, yaw_q, lean == 0.0);
    let walk_swing = walk_sin;
    let aim_pitch = u.c.w;
    let swap = u.d.x;
    let attack_active = attack_present || spin_progress > 0.0 || swap > 0.0;
    for (var i = 0u; i < range.count; i = i + 1u) {
        let t = parts[range.start + i];
        let color_idx = u32(t.offset_color.w);
        var part = PartState(t.offset_color, t.rot, t.size_pad);
        var final_pos = base + rotate_vec(yaw_q, part.offset.xyz);
        var final_rot = yaw_q;
        if (lod < 2u) {
            if (lod == 0u) {
                if (attack_active) {
                    part = apply_part_attack(
                        part,
                        i,
                        archetype,
                        attack_progress,
                        attack_envelope,
                        aim_pitch,
                        spin_progress,
                        weapon_mode,
                        swap,
                    );
                } else {
                    part = apply_charge_pose(part, i, archetype, charge);
                }
                part = apply_walk_limbs(part, i, archetype, walk_swing, charge, attack_active);
            }
            final_pos = base + rotate_vec(body_q, part.offset.xyz);
            final_rot = quat_mul(body_q, part.rot);
        }
        let slot = start + i;
        if (slot < params.max_instances) {
            let c = palette[team * 12u + color_idx];
            out_instances[slot] = Instance(
                vec4<f32>(final_pos, 0.0),
                final_rot,
                vec4<f32>(c.rgb, 0.0),
                vec4<f32>(part.size.xyz, 0.0),
            );
        }
    }
}
