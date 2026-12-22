// 火场与灼烧 GPU 像素特效着色器（#43）：
// - CPU 只上传少量元数据实例（每个火场集群 2 条：焦痕/火焰群；每个灼烧单位 1 条）；
// - GPU 顶点端把一个火场集群展开成多团小像素火舌与余烬，不再生成少数巨大的“树状”火焰；
// - 片元以像素网格 + 硬边色带渲染，顶点摆动幅度很小，主要靠逐帧像素噪声产生跳动。

const TAU: f32 = 6.28318530718;

struct FireView {
    clip_from_world: mat4x4<f32>,
    // xyz = 相机世界右方向（billboard 水平轴）
    camera_right: vec4<f32>,
    // xyz = 相机世界上方向（billboard 垂直轴）
    camera_up: vec4<f32>,
    // x = 真实 elapsed 秒，用于 GPU 端 12fps 阶梯动画
    time: vec4<f32>,
};

@group(0) @binding(0) var<uniform> view: FireView;

struct FireInstance {
    // xyz = 火场/单位底部中心，w = 半径（或单位火焰尺度）
    pos_radius: vec4<f32>,
    // x = 确定性种子，y = 剩余寿命比例 0..1，z = 类型（0 焦痕 / 1 地面火焰群 / 3 单位灼烧）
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
    @location(0) uv: vec2<f32>,
    // x = kind，y = 卡片种子，z = 寿命比例，w = 1 时表示余烬火星
    @location(1) detail: vec4<f32>,
};

fn hash11(p: f32) -> f32 {
    return fract(sin(p * 127.1) * 43758.5453123);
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

    var active_cards = 0u;
    if (kind < 0.5) {
        active_cards = 1u; // 地面焦痕 decal
    } else if (kind > 0.5 && kind < 1.5) {
        active_cards = 26u; // 24 团随机位置的小像素火舌 + 2 颗余烬
    } else if (kind > 2.5) {
        active_cards = 6u; // 5 团单位小火舌 + 1 颗余烬
    }
    if (card_index >= active_cards) {
        out.clip_position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
        out.uv = vec2<f32>(0.0);
        out.detail = vec4<f32>(kind, seed, life, 0.0);
        return out;
    }

    let fade = smoothstep(0.0, 0.24, life);
    let card = f32(card_index);
    // 单团火舌高度按原始火场尺度封顶，合并集群只增加分布范围，不放大单团火焰。
    let flame_scale = min(radius, 2.8);
    var world = center;
    var uv = corner;
    var card_seed = seed;
    var ember = 0.0;

    if (kind < 0.5) {
        // 地面焦痕 decal：水平贴地，抬高 0.18m 并使用深度偏移避免与地形深度条纹；
        // 按世界尺寸计算像素格数量（约 0.32m/格）编码进 detail.y 传给片元。
        let r = radius * 1.22;
        let grid = clamp(round(radius * 2.44 / 0.32), 8.0, 28.0);
        world = center + vec3<f32>(corner.x * r, 0.025, corner.y * r);
        uv = corner;
        card_seed = grid * 1000.0 + seed;
    } else if (kind > 0.5 && kind < 1.5 && card_index >= 24u) {
        // 地面火场余烬：从火场各小火焰之间向上飘散的亮色像素点。
        let ec = card - 24.0;
        let h1 = hash11(seed * 1.71 + ec * 8.23 + 13.0);
        let h2 = hash11(seed * 2.37 + ec * 4.51 + 17.0);
        let rise = fract(t * (0.46 + 0.24 * h1) + h2);
        let angle = h1 * TAU + t * 0.35;
        let dist = radius * (0.18 + 0.62 * h2);
        let pos = center + vec3<f32>(
            cos(angle) * dist,
            flame_scale * (0.18 + rise * 1.3) * fade,
            sin(angle) * dist,
        );
        let size = flame_scale * (0.032 + 0.03 * h2) * (1.0 - rise * 0.5) * fade;
        world = pos + right * (corner.x * size) + up * (corner.y * size);
        uv = corner;
        card_seed = seed + ec * 5.31;
        ember = 1.0;
    } else if (kind > 2.5 && card_index >= 5u) {
        // 灼烧单位余烬：从单位脚底火团上方飘起的小亮点。
        let ec = card - 5.0;
        let h1 = hash11(seed * 1.43 + ec * 7.67 + 19.0);
        let h2 = hash11(seed * 2.83 + ec * 3.29 + 23.0);
        let rise = fract(t * (0.7 + 0.3 * h1) + h2);
        let angle = h1 * TAU + t * 0.5;
        let dist = radius * (0.12 + 0.34 * h2);
        let pos = center + vec3<f32>(
            cos(angle) * dist,
            radius * (0.4 + rise * 1.5) * (0.55 + 0.45 * life),
            sin(angle) * dist,
        );
        let size = radius * (0.065 + 0.045 * h2) * (1.0 - rise * 0.5) * (0.65 + 0.35 * life);
        world = pos + right * (corner.x * size) + up * (corner.y * size);
        uv = corner;
        card_seed = seed + ec * 6.17;
        ember = 1.0;
    } else if (kind > 0.5 && kind < 1.5) {
        // 地面火场：24 团小火舌在火场范围内随机位置/随机大小/分时明灭，单团约 0.55–1.35m 高。
        let rate = 0.9 + 0.6 * hash11(seed * 0.91 + card * 3.17);
        let cycle = floor(t * rate + hash11(seed * 5.31 + card * 2.63) * 11.0);
        let alive = hash11(seed * 4.37 + card * 6.71 + cycle * 7.3) > 0.16;
        let h1 = hash11(seed * 1.37 + card * 7.13 + cycle * 13.7 + 1.0);
        let h2 = hash11(seed * 2.11 + card * 3.71 + cycle * 5.3 + 5.0);
        let h3 = hash11(seed * 0.73 + card * 9.37 + cycle * 7.9 + 11.0);
        if (alive) {
            let angle = h1 * TAU;
            let dist = radius * sqrt(h2) * 0.88;
            let base = center + vec3<f32>(cos(angle) * dist, 0.02, sin(angle) * dist);
            let height = flame_scale * (0.20 + 0.28 * h3) * fade;
            let width = flame_scale * (0.070 + 0.060 * h2) * fade;
            // 只做极轻微的整体摆动，火焰跳动主要来自片元逐帧像素噪声与分时随机位置。
            let sway = sin(t * (4.0 + 1.5 * h3) + card * 1.7 + h1 * 5.0) * width * 0.08;
            let v = corner.y * 0.5 + 0.5;
            world = base + right * (corner.x * width + sway * v) + up * (v * height);
            uv = vec2<f32>(corner.x, v);
            card_seed = seed + card * 3.17 + cycle * 2.13;
        } else {
            out.clip_position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
            out.uv = vec2<f32>(0.0);
            out.detail = vec4<f32>(kind, seed, life, 0.0);
            return out;
        }
    } else {
        // 灼烧单位：5 团贴脚小火舌随机围绕单位底部错开、分时跳动。
        let rate = 1.8 + 0.9 * hash11(seed * 0.77 + card * 4.13);
        let cycle = floor(t * rate + hash11(seed * 3.91 + card * 2.27) * 9.0);
        let alive = hash11(seed * 5.17 + card * 6.43 + cycle * 8.1) > 0.12;
        let h1 = hash11(seed * 1.57 + card * 4.33 + cycle * 11.3 + 3.0);
        let h2 = hash11(seed * 2.29 + card * 6.17 + cycle * 4.7 + 7.0);
        if (alive) {
            let angle = h1 * TAU;
            let dist = radius * (0.08 + 0.36 * sqrt(h2));
            let base = center + vec3<f32>(cos(angle) * dist, 0.01, sin(angle) * dist);
            let height = radius * (1.05 + 0.70 * h2) * (0.5 + 0.5 * life);
            let width = radius * (0.36 + 0.20 * h2) * (0.7 + 0.3 * life);
            let sway = sin(t * (4.4 + 1.2 * h2) + card * 1.9 + h1 * 5.0) * width * 0.09;
            let v = corner.y * 0.5 + 0.5;
            world = base + right * (corner.x * width + sway * v) + up * (v * height);
            uv = vec2<f32>(corner.x, v);
            card_seed = seed + card * 2.41 + cycle * 1.77;
        } else {
            out.clip_position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
            out.uv = vec2<f32>(0.0);
            out.detail = vec4<f32>(kind, seed, life, 0.0);
            return out;
        }
    }

    out.clip_position = view.clip_from_world * vec4<f32>(world, 1.0);
    out.uv = uv;
    out.detail = vec4<f32>(kind, card_seed, life, ember);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let kind = in.detail.x;
    let seed = in.detail.y;
    let life = in.detail.z;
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
        // ---- 地面焦痕：按世界尺寸划分像素格（约 0.32m/格），不透明像素炭化斑块 ----
        // 内部不挖洞、不依赖透明度叠加：多个火场集群重叠时同调色板直接覆盖，
        // 不会产生半透明叠加/漏底造成的横向条纹。
        let grid = clamp(floor(seed / 1000.0), 8.0, 28.0);
        let dseed = seed - grid * 1000.0;
        let cell = floor((in.uv * 0.5 + 0.5) * grid);
        if (cell.x < 0.0 || cell.y < 0.0 || cell.x >= grid || cell.y >= grid) {
            discard;
        }
        let cq = (cell + 0.5) / grid * 2.0 - 1.0;
        let r = length(cq);
        if (r > 1.02) {
            discard;
        }
        let n = hash21(cell + vec2<f32>(dseed * 13.1, 7.0));
        let cluster = fbm(cell * 0.42 + vec2<f32>(dseed * 0.31, dseed * 0.17));
        let ragged = (cluster - 0.5) * 0.48 + (n - 0.5) * 0.06;
        let edge = r + ragged;
        if (edge > 0.72) {
            discard;
        }
        let char_col = select(
            vec3<f32>(0.085, 0.062, 0.040),
            vec3<f32>(0.135, 0.098, 0.063),
            cluster > 0.58,
        );
        return vec4<f32>(char_col, 1.0);
    }

    if (kind > 1.5 && kind < 2.5) {
        discard;
    }

    // ---- 像素火舌：小网格 + 硬边 4 档色带，跳动来自逐格噪声而非整体倾斜 ----
    let cols = select(5.0, 4.0, kind > 2.5);
    let rows = select(7.0, 5.0, kind > 2.5);
    let cell = floor(vec2<f32>((in.uv.x * 0.5 + 0.5) * cols, in.uv.y * rows));
    let cx = (cell.x + 0.5) / cols * 2.0 - 1.0;
    let cy = (cell.y + 0.5) / rows;
    let frame = floor(t * 4.0);
    let sway_noise = hash21(vec2<f32>(seed * 0.73 + cell.y * 0.19, frame)) - 0.5;
    let sway = sway_noise * 0.16 + sin(t * 3.2 + seed * 1.7 + cy * 2.8) * 0.04;
    let x = cx - sway * (0.25 + 0.75 * cy);
    let width_noise = 0.66 + 0.5 * hash21(vec2<f32>(seed * 0.83 + cell.y * 0.31, frame + 2.0));
    let width = mix(0.94, 0.08, pow(cy, 0.85)) * width_noise;
    let flow = hash21(cell * 0.71 + vec2<f32>(seed * 1.9, frame * 2.3));
    if (abs(x) + (flow - 0.5) * (0.16 + 0.24 * cy) > width) {
        discard;
    }
    // 顶端偶尔缺格，形成像素火苗分叉/跳动。
    if (cy > 0.55 && flow < (cy - 0.5) * 0.6) {
        discard;
    }
    if (life < 0.06) {
        discard;
    }
    let core = (1.0 - abs(x) / max(width, 0.001)) * (1.0 - cy * 0.6);
    let heat = core + (flow - 0.5) * 0.32;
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
