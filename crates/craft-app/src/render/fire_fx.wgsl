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
    let t = floor(view.time.x * 12.0) / 12.0;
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
    // 与顶点一致的 12fps 阶梯动画，配合硬边色块形成像素风火焰。
    let t = floor(view.time.x * 12.0) / 12.0;
    let fade = smoothstep(0.0, 0.24, life);

    if (in.detail.w > 0.5) {
        // ---- 余烬火星：2×2 亮色像素块，逐帧缺角闪烁 ----
        let cell = floor((in.uv * 0.5 + 0.5) * 2.0);
        let frame = floor(t * 4.0);
        let drop = floor(hash11(seed * 1.7 + frame * 3.1) * 4.0);
        let idx = cell.y * 2.0 + cell.x;
        if (idx == drop) {
            discard;
        }
        let col = select(vec3<f32>(3.0, 0.85, 0.10), vec3<f32>(3.8, 2.35, 0.75), idx == 1.0 || idx == 2.0);
        return vec4<f32>(col, 1.0);
    }

    if (kind < 0.5) {
        // ---- 地面焦痕：13×13 像素格，硬边不规则圆形炭化地表 + 像素余烬 ----
        let grid = 15.0;
        let cell = floor((in.uv * 0.5 + 0.5) * grid);
        if (cell.x < 0.0 || cell.y < 0.0 || cell.x >= grid || cell.y >= grid) {
            discard;
        }
        let cq = (cell + 0.5) / grid * 2.0 - 1.0;
        let r = length(cq);
        if (r > 1.02) {
            discard;
        }
        let n = hash21(cell + vec2<f32>(seed * 13.1, 7.0));
        let cluster = fbm(cell * 0.38 + vec2<f32>(seed * 0.31, seed * 0.17));
        let ragged = (cluster - 0.5) * 0.5 + (n - 0.5) * 0.12;
        let edge = r + ragged;
        if (edge > 0.74 || edge < 0.0) {
            discard;
        }
        let ember_frame = floor(t * 4.0);
        let ember = n > 0.86
            && r < 0.52
            && hash21(cell.yx + vec2<f32>(ember_frame, seed * 5.3)) > 0.35;
        let char_col = select(
            vec3<f32>(0.045, 0.034, 0.024),
            vec3<f32>(0.115, 0.078, 0.048),
            cluster > 0.56,
        );
        let col = select(char_col, vec3<f32>(2.3, 0.58, 0.075), ember);
        let alpha = select(0.84, 1.0, ember);
        return vec4<f32>(col * alpha, alpha);
    }

    if (kind > 1.5 && kind < 2.5) {
        // ---- 烟团：6×6 像素格、硬边不规则像素云，逐帧轻微翻动 ----
        let grid = 6.0;
        let cell = floor((in.uv * 0.5 + 0.5) * grid);
        if (cell.x < 0.0 || cell.y < 0.0 || cell.x >= grid || cell.y >= grid) {
            discard;
        }
        let cq = (cell + 0.5) / grid * 2.0 - 1.0;
        let r = length(cq);
        let frame = floor(t * 2.0);
        let n = hash21(cell + vec2<f32>(seed * 17.0, frame * 3.7));
        let age = 1.0 - life;
        if (r > 0.68 + 0.26 * n || r < 0.16) {
            discard;
        }
        if n < 0.20 + age * 0.34 {
            discard;
        }
        let col = select(
            vec3<f32>(0.20, 0.19, 0.18),
            vec3<f32>(0.43, 0.39, 0.35),
            n > 0.62,
        );
        let alpha = 0.24 * fade;
        return vec4<f32>(col * alpha, alpha);
    }

    // ---- 火焰（kind=1 地面火舌 / kind=3 单位灼烧）：像素网格 + 硬边色带 ----
    let cols = select(8.0, 6.0, kind > 2.5);
    let rows = select(11.0, 8.0, kind > 2.5);
    let cell = floor(vec2<f32>((in.uv.x * 0.5 + 0.5) * cols, in.uv.y * rows));
    let cx = (cell.x + 0.5) / cols * 2.0 - 1.0;
    let cy = (cell.y + 0.5) / rows;
    let frame = floor(t * 3.0);
    let sway_noise = hash21(vec2<f32>(seed * 0.73, frame)) - 0.5;
    let sway = (sin(t * 2.6 + seed * 1.7 + cy * 3.1) * 0.13 + sway_noise * 0.22)
        * select(1.0, 0.7, kind > 2.5);
    let x = cx - sway * (0.2 + 1.0 * cy);
    let width_noise = 0.64 + 0.56 * hash21(vec2<f32>(seed * 0.83, frame + cy * 7.0));
    let width = mix(0.96, 0.05, pow(cy, 0.85)) * width_noise;
    let flow = hash21(cell * 0.71 + vec2<f32>(seed * 1.9, frame * 2.3));
    if (abs(x) + (flow - 0.5) * (0.18 + 0.28 * cy) > width) {
        discard;
    }
    // 顶端像素撕裂成火舌分叉。
    if (cy > 0.5 && flow < (cy - 0.45) * 0.55) {
        discard;
    }
    if (life < 0.06) {
        discard;
    }
    let core = (1.0 - abs(x) / max(width, 0.001)) * (1.0 - cy * 0.62);
    let heat = core + (flow - 0.5) * 0.34;
    var col = vec3<f32>(0.62, 0.035, 0.005);
    if (heat > 0.14) {
        col = vec3<f32>(1.35, 0.22, 0.02);
    }
    if (heat > 0.30) {
        col = vec3<f32>(2.35, 0.72, 0.06);
    }
    if (heat > 0.52) {
        col = vec3<f32>(3.2, 1.9, 0.48);
    }
    let alpha = 0.96 * fade;
    return vec4<f32>(col * alpha, alpha);
}
