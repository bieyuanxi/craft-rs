// 火场与灼烧 GPU 特效着色器（#43 视觉升级）：
// - CPU 只上传少量元数据实例（每个火场 3 条：焦痕/火焰/烟柱；每个灼烧单位 1 条）；
// - 顶点的多张 billboard 展开、火焰摆动、噪声变化与寿命淡出全部在 GPU 端完成；
// - 片元使用程序化 fbm 噪声生成不规则焦痕/火裂纹、火焰舌与软烟团，输出预乘 alpha。

const TAU: f32 = 6.28318530718;

struct FireView {
    clip_from_world: mat4x4<f32>,
    // xyz = 相机世界右方向（billboard 水平轴）
    camera_right: vec4<f32>,
    // xyz = 相机世界上方向（billboard 垂直轴）
    camera_up: vec4<f32>,
    // x = 真实 elapsed 秒，用于 GPU 端火焰摆动/噪声流动
    time: vec4<f32>,
};

@group(0) @binding(0) var<uniform> view: FireView;

struct FireInstance {
    // xyz = 火场/单位底部中心，w = 半径（或单位火焰尺度）
    pos_radius: vec4<f32>,
    // x = 确定性种子，y = 剩余寿命比例 0..1，z = 类型（0 焦痕 / 1 火焰 / 2 烟 / 3 单位灼烧），w 保留
    params: vec4<f32>,
};

@group(0) @binding(1) var<storage, read> instances: array<FireInstance>;

const QUAD = array<vec2<f32>, 6>(
    vec2<f32>(-1.0, -1.0),
    vec2<f32>(1.0, -1.0),
    vec2<f32>(1.0, 1.0),
    vec2<f32>(-1.0, -1.0),
    vec2<f32>(1.0, 1.0),
    vec2<f32>(-1.0, 1.0),
);

struct VertexOut {
    @builtin(position) clip_position: vec4<f32>,
    // 焦痕为平面 -1..1 坐标；火焰/烟为 x ∈ [-1,1]、y ∈ [0,1] 或 -1..1
    @location(0) uv: vec2<f32>,
    // x = kind，y = 卡片种子，z = 寿命比例，w = 1 时表示余烬火星
    @location(1) detail: vec4<f32>,
};

fn hash11(p: f32) -> f32 {
    return fract(sin(p * 127.1) * 43758.5453123);
}

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> VertexOut {
    var out: VertexOut;
    let inst = instances[instance_index];
    let corner = QUAD[vertex_index % 6u];
    let card_index = vertex_index / 6u;
    let kind = inst.params.z;
    let seed = inst.params.x;
    let life = clamp(inst.params.y, 0.0, 1.0);
    let radius = max(inst.pos_radius.w, 0.05);
    let center = inst.pos_radius.xyz;
    let t = view.time.x;
    let right = view.camera_right.xyz;
    let up = view.camera_up.xyz;

    var active_cards = 1u;
    if (kind > 0.5 && kind < 1.5) {
        active_cards = 7u; // 5 团火舌 + 2 颗余烬火星
    } else if (kind > 1.5 && kind < 2.5) {
        active_cards = 2u;
    } else if (kind > 2.5) {
        active_cards = 6u; // 4 团单位火舌 + 2 颗余烬火星
    }
    if (card_index >= active_cards) {
        // 超出该类型的卡片数量：退化到裁剪空间外，不产生像素开销。
        out.clip_position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
        out.uv = vec2<f32>(0.0);
        out.detail = vec4<f32>(kind, seed, life, 0.0);
        return out;
    }

    let fade = smoothstep(0.0, 0.24, life);
    let card = f32(card_index);
    // 合并后的集群覆盖范围按 radius 展开，但单条火舌高度按原始火场尺度封顶。
    let flame_scale = min(radius, 3.2);
    var world = center;
    var uv = corner;
    var card_seed = seed;
    var ember = 0.0;

    if (kind > 0.5 && kind < 1.5 && card_index >= 5u) {
        // 地面火场余烬火星：沿火场中心随机半径向上飘散，快速闪烁。
        let ec = card - 5.0;
        let h1 = hash11(seed * 1.71 + ec * 8.23 + 13.0);
        let h2 = hash11(seed * 2.37 + ec * 4.51 + 17.0);
        let rise = fract(t * (0.42 + 0.26 * h1) + h2);
        let angle = h1 * TAU + t * 0.3;
        let dist = radius * (0.15 + 0.55 * h2) * (0.6 + 0.4 * rise);
        let pos = center + vec3<f32>(
            cos(angle) * dist,
            flame_scale * (0.25 + rise * 1.65) * fade,
            sin(angle) * dist,
        );
        let size = flame_scale * (0.045 + 0.045 * h2) * (1.0 - rise * 0.55) * fade;
        world = pos + right * (corner.x * size) + up * (corner.y * size);
        uv = corner;
        card_seed = seed + ec * 5.31;
        ember = 1.0;
    } else if (kind > 2.5 && card_index >= 4u) {
        // 灼烧单位余烬火星：从单位脚底火团上方飘起。
        let ec = card - 4.0;
        let h1 = hash11(seed * 1.43 + ec * 7.67 + 19.0);
        let h2 = hash11(seed * 2.83 + ec * 3.29 + 23.0);
        let rise = fract(t * (0.68 + 0.32 * h1) + h2);
        let angle = h1 * TAU + t * 0.6;
        let dist = radius * (0.12 + 0.38 * h2);
        let pos = center + vec3<f32>(
            cos(angle) * dist,
            radius * (0.45 + rise * 2.0) * (0.55 + 0.45 * life),
            sin(angle) * dist,
        );
        let size = radius * (0.055 + 0.045 * h2) * (1.0 - rise * 0.5) * (0.6 + 0.4 * life);
        world = pos + right * (corner.x * size) + up * (corner.y * size);
        uv = corner;
        card_seed = seed + ec * 6.17;
        ember = 1.0;
    } else if (kind < 0.5) {
        // 地面焦痕 decal：水平贴地薄片，片元再按径向与噪声裁剪成软边不规则圆形。
        let r = radius * 1.22;
        world = center + vec3<f32>(corner.x * r, 0.055, corner.y * r);
        uv = corner;
    } else if (kind < 1.5) {
        // 地面火场：5 张竖直 billboard 火舌卡片，高低错落并随 GPU 时间摆动。
        let h1 = hash11(seed * 1.37 + card * 7.13 + 1.0);
        let h2 = hash11(seed * 2.11 + card * 3.71 + 5.0);
        let h3 = hash11(seed * 0.73 + card * 9.37 + 11.0);
        let angle = h1 * TAU;
        let dist = radius * (0.08 + 0.62 * h2);
        let base = center + vec3<f32>(cos(angle) * dist, 0.02, sin(angle) * dist);
        let height = flame_scale * (0.58 + 0.72 * h3) * fade;
        let width = flame_scale * (0.22 + 0.22 * h2) * fade;
        let sway = sin(t * (3.1 + 1.5 * h3) + card * 1.7 + h1 * 6.0) * width * 0.42;
        let v = corner.y * 0.5 + 0.5;
        world = base + right * (corner.x * width + sway * v) + up * (v * height);
        uv = vec2<f32>(corner.x, v);
        card_seed = seed + card * 3.17;
    } else if (kind < 2.5) {
        // 烟柱：2 张向上扩张的软烟 billboard，随寿命推进缓慢上升。
        let h1 = hash11(seed * 1.13 + card * 5.71 + 2.0);
        let h2 = hash11(seed * 1.91 + card * 2.67 + 9.0);
        let age = 1.0 - life;
        let angle = h1 * TAU;
        let dist = radius * (0.16 + 0.34 * h2);
        let base = center + vec3<f32>(
            cos(angle) * dist,
            flame_scale * (0.55 + age * 1.0 + card * 0.35),
            sin(angle) * dist,
        );
        let width = flame_scale * (0.40 + 0.30 * h2) * (0.72 + age * 0.65) * fade;
        let height = width * 0.95;
        let drift = sin(t * 1.15 + card * 2.1 + h1 * 5.0) * width * 0.22 + age * width * 0.4;
        world = base + right * (corner.x * width + drift) + up * (corner.y * height * 0.55);
        uv = corner;
        card_seed = seed + card * 1.93;
    } else {
        // 灼烧单位：4 张较小的火舌围绕单位脚底向上舔舐，不再粗暴染橙整个模型。
        let h1 = hash11(seed * 1.57 + card * 4.33 + 3.0);
        let h2 = hash11(seed * 2.29 + card * 6.17 + 7.0);
        let angle = h1 * TAU;
        let dist = radius * (0.16 + 0.46 * h2);
        let base = center + vec3<f32>(cos(angle) * dist, 0.01, sin(angle) * dist);
        let height = radius * (1.45 + 1.15 * h2) * (0.5 + 0.5 * life);
        let width = radius * (0.72 + 0.42 * h2) * (0.72 + 0.28 * life);
        let sway = sin(t * (4.2 + 1.2 * h2) + card * 1.9 + h1 * 5.0) * width * 0.45;
        let v = corner.y * 0.5 + 0.5;
        world = base + right * (corner.x * width + sway * v) + up * (v * height);
        uv = vec2<f32>(corner.x, v);
        card_seed = seed + card * 2.41;
    }

    out.clip_position = view.clip_from_world * vec4<f32>(world, 1.0);
    out.uv = uv;
    out.detail = vec4<f32>(kind, card_seed, life, ember);
    return out;
}

fn hash21(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453123);
}

fn vnoise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn fbm(p: vec2<f32>) -> f32 {
    var v = 0.0;
    var amp = 0.5;
    var q = p;
    for (var i = 0; i < 3; i += 1) {
        v += amp * vnoise(q);
        q = q * 2.03 + vec2<f32>(17.1, 9.7);
        amp *= 0.5;
    }
    return v;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let kind = in.detail.x;
    let seed = in.detail.y;
    let life = in.detail.z;
    let t = view.time.x;
    let fade = smoothstep(0.0, 0.28, life);

    if (in.detail.w > 0.5) {
        // 余烬火星：径向柔光点，随时间闪烁。
        let r = length(in.uv);
        if (r > 1.0) {
            discard;
        }
        let twinkle = 0.65 + 0.35 * sin(t * 9.0 + seed * 4.7);
        let alpha = clamp((1.0 - smoothstep(0.08, 1.0, r)) * twinkle * fade * 0.95, 0.0, 1.0);
        if (alpha < 0.02) {
            discard;
        }
        let col = mix(vec3<f32>(3.0, 1.15, 0.2), vec3<f32>(3.6, 2.2, 0.75), 1.0 - r);
        return vec4<f32>(col * alpha, alpha);
    }

    if (kind < 0.5) {
        // ---- 焦痕：不规则软边、深褐炭化地表 + 程序化余烬裂纹 ----
        let r = length(in.uv);
        if (r > 1.02) {
            discard;
        }
        let n = fbm(in.uv * 2.5 + vec2<f32>(seed * 0.31, seed * 0.17));
        let edge = r + (n - 0.5) * 0.55;
        let mask = 1.0 - smoothstep(0.55, 1.0, edge);
        if (mask < 0.012) {
            discard;
        }
        let char_col = mix(vec3<f32>(0.05, 0.034, 0.022), vec3<f32>(0.15, 0.09, 0.05), n);
        let crack_noise = fbm(in.uv * 4.6 + vec2<f32>(seed * 0.73, seed * 0.41));
        let crack = smoothstep(0.62, 0.82, crack_noise)
            * (1.0 - smoothstep(0.35, 0.92, r))
            * smoothstep(0.05, 0.2, life);
        let ember = vec3<f32>(1.35, 0.34, 0.04) * crack * 1.25;
        let inner_glow = vec3<f32>(0.65, 0.13, 0.012)
            * (1.0 - smoothstep(0.0, 0.85, r))
            * 0.35
            * fade;
        let col = char_col + ember + inner_glow;
        let alpha = clamp(mask * fade * (0.68 + 0.22 * n) + crack * 0.35, 0.0, 0.88);
        return vec4<f32>(col * alpha, alpha);
    } else if (kind > 1.5 && kind < 2.5) {
        // ---- 烟团：软边 fbm 噪声，低透明灰褐 ----
        let r = length(in.uv);
        if (r > 1.0) {
            discard;
        }
        let n = fbm(in.uv * 2.1 + vec2<f32>(seed * 0.53, t * 0.22 + seed * 0.19));
        let shape = 1.0 - smoothstep(0.22, 1.0, r + (n - 0.5) * 0.55);
        let age = 1.0 - life;
        let alpha = clamp(shape * (0.07 + 0.10 * n) * fade * (0.55 + 0.45 * age), 0.0, 0.20);
        if (alpha < 0.006) {
            discard;
        }
        let col = mix(vec3<f32>(0.16, 0.145, 0.13), vec3<f32>(0.36, 0.32, 0.28), n);
        return vec4<f32>(col * alpha, alpha);
    } else {
        // ---- 火焰（kind=1 地面火舌 / kind=3 单位灼烧）：程序化舌形 + 噪声卷曲 ----
        let u = in.uv.x;
        let v = clamp(in.uv.y, 0.0, 1.0);
        let flow = fbm(vec2<f32>(u * 2.3 + seed * 0.61, v * 3.4 - t * 2.8));
        let flow2 = fbm(vec2<f32>(seed * 1.13 + 3.0, v * 4.2 - t * 2.1));
        // 火舌尖端摆动大于根部，并叠加横向噪声卷曲，打破规则三角形轮廓。
        let sway = sin(t * (2.3 + 0.4 * flow2) + v * 3.4 + seed * 1.7) * 0.11 * select(1.0, 0.75, kind > 2.5)
            + (flow2 - 0.5) * 0.62;
        let x = u - sway * (0.2 + 1.0 * v);
        let taper = pow(v, 0.82);
        let width_noise = fbm(vec2<f32>(seed * 0.83 + 5.0, v * 3.1 - t * 2.3));
        let width = mix(1.02, 0.035, taper) * (0.56 + 0.72 * width_noise);
        let ragged = fbm(vec2<f32>(u * 3.5 + seed * 2.1, v * 5.1 - t * 3.5));
        let d = abs(x) + (ragged - 0.5) * (0.16 + 0.34 * v);
        let body = 1.0 - smoothstep(width * 0.04, width, d);
        let wisp = smoothstep(0.18, 0.62, fbm(vec2<f32>(u * 2.6 + seed * 1.9, v * 4.4 - t * 4.0)));
        let core = body * (0.62 + 0.48 * wisp);
        let n = 0.55 + 0.6 * flow;
        let vertical = smoothstep(0.0, 0.06, v)
            * (1.0 - smoothstep(0.52, 1.0, v + (1.0 - flow2) * 0.28));
        let alpha = clamp(core * n * vertical * fade * 0.86, 0.0, 0.93);
        if (alpha < 0.012) {
            discard;
        }
        let hot = vec3<f32>(3.4, 2.0, 0.62);
        let mid = vec3<f32>(2.45, 0.58, 0.04);
        let tip = vec3<f32>(0.52, 0.022, 0.003);
        var col = mix(mid, tip, smoothstep(0.26, 0.94, v + (1.0 - body) * 0.34));
        col = mix(hot, col, smoothstep(0.02, 0.5, v + (1.0 - body) * 0.3));
        col *= 0.82 + 0.35 * flow;
        return vec4<f32>(col * alpha, alpha);
    }
}
