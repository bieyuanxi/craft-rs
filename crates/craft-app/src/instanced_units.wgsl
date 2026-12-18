// GPU 实例化单位/投射物着色器（FR-UNIT-05 / FR-BALLISTIC-05）：
// 顶点由 vertex_index 生成单位立方体，实例变换/配色/尺寸来自 storage buffer，
// 全部单位与投射物在一次 draw 调用内完成（单实例批次）。

struct ViewUniform {
    clip_from_world: mat4x4<f32>,
    // xyz = 指向太阳的方向，w = 环境强度系数
    sun_dir: vec4<f32>,
    // rgb = 太阳光颜色
    sun_color: vec4<f32>,
    // rgb = 环境光颜色
    ambient_color: vec4<f32>,
};

@group(0) @binding(0) var<uniform> view: ViewUniform;

struct Instance {
    // xyz = 世界位置（单位中心），w 保留
    pos_scale: vec4<f32>,
    // 旋转四元数 xyzw（单位旋转）
    rot: vec4<f32>,
    // rgb = 基础线性颜色，a > 0.5 表示自发光（不受光照）
    color: vec4<f32>,
    // xyz = 局部立方体全尺寸（宽/高/深）
    shape: vec4<f32>,
};

@group(0) @binding(1) var<storage, read> instances: array<Instance>;

// 单位立方体（[-0.5, 0.5]^3）36 个顶点位置（每面 2 个三角形，CCW 朝外）。
const CUBE_POS = array<vec3<f32>, 36>(
    // +Z
    vec3<f32>(-0.5, -0.5, 0.5), vec3<f32>(0.5, -0.5, 0.5), vec3<f32>(0.5, 0.5, 0.5),
    vec3<f32>(-0.5, -0.5, 0.5), vec3<f32>(0.5, 0.5, 0.5), vec3<f32>(-0.5, 0.5, 0.5),
    // -Z
    vec3<f32>(0.5, -0.5, -0.5), vec3<f32>(-0.5, -0.5, -0.5), vec3<f32>(-0.5, 0.5, -0.5),
    vec3<f32>(0.5, -0.5, -0.5), vec3<f32>(-0.5, 0.5, -0.5), vec3<f32>(0.5, 0.5, -0.5),
    // +X
    vec3<f32>(0.5, -0.5, 0.5), vec3<f32>(0.5, -0.5, -0.5), vec3<f32>(0.5, 0.5, -0.5),
    vec3<f32>(0.5, -0.5, 0.5), vec3<f32>(0.5, 0.5, -0.5), vec3<f32>(0.5, 0.5, 0.5),
    // -X
    vec3<f32>(-0.5, -0.5, -0.5), vec3<f32>(-0.5, -0.5, 0.5), vec3<f32>(-0.5, 0.5, 0.5),
    vec3<f32>(-0.5, -0.5, -0.5), vec3<f32>(-0.5, 0.5, 0.5), vec3<f32>(-0.5, 0.5, -0.5),
    // +Y
    vec3<f32>(-0.5, 0.5, 0.5), vec3<f32>(0.5, 0.5, 0.5), vec3<f32>(0.5, 0.5, -0.5),
    vec3<f32>(-0.5, 0.5, 0.5), vec3<f32>(0.5, 0.5, -0.5), vec3<f32>(-0.5, 0.5, -0.5),
    // -Y
    vec3<f32>(-0.5, -0.5, -0.5), vec3<f32>(0.5, -0.5, -0.5), vec3<f32>(0.5, -0.5, 0.5),
    vec3<f32>(-0.5, -0.5, -0.5), vec3<f32>(0.5, -0.5, 0.5), vec3<f32>(-0.5, -0.5, 0.5),
);

const CUBE_NORM = array<vec3<f32>, 36>(
    vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.0, 1.0),
    vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.0, 1.0),
    vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, -1.0),
    vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, -1.0),
    vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(1.0, 0.0, 0.0),
    vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(1.0, 0.0, 0.0),
    vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0),
    vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0),
    vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 1.0, 0.0),
    vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 1.0, 0.0),
    vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0),
    vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0),
);

struct VertexOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) color: vec4<f32>,
};

fn rotate_quat(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let u = q.xyz;
    let s = q.w;
    return v + 2.0 * cross(u, cross(u, v) + s * v);
}

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> VertexOut {
    var out: VertexOut;
    let inst = instances[instance_index];
    let q = normalize(inst.rot);
    let local = CUBE_POS[vertex_index] * inst.shape.xyz;
    let world_pos = inst.pos_scale.xyz + rotate_quat(q, local);
    out.clip_position = view.clip_from_world * vec4<f32>(world_pos, 1.0);
    out.world_normal = rotate_quat(q, CUBE_NORM[vertex_index]);
    out.color = inst.color;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    if (in.color.a > 0.5) {
        return vec4<f32>(in.color.rgb, 1.0);
    }
    let n = normalize(in.world_normal);
    let ndl = max(dot(n, normalize(view.sun_dir.xyz)), 0.0);
    let lighting = view.sun_color.rgb * ndl + view.ambient_color.rgb * view.sun_dir.w;
    return vec4<f32>(in.color.rgb * lighting, 1.0);
}
