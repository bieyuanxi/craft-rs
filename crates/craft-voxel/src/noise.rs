//! 自实现的确定性 value noise / fBm（不依赖系统 RNG 与第三方库）。

#[inline]
fn mix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[inline]
fn hash_unit(seed: u64, x: i32, z: i32) -> f32 {
    let a = (x as i64 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let b = (z as i64 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    let h = mix64(seed ^ a ^ b.rotate_left(23));
    (h >> 40) as f32 / (1u32 << 24) as f32
}

#[inline]
fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn value_noise(seed: u64, x: f32, z: f32) -> f32 {
    let x0 = x.floor() as i32;
    let z0 = z.floor() as i32;
    let fx = x - x0 as f32;
    let fz = z - z0 as f32;
    let u = smoothstep(fx);
    let v = smoothstep(fz);
    let n00 = hash_unit(seed, x0, z0);
    let n10 = hash_unit(seed, x0.wrapping_add(1), z0);
    let n01 = hash_unit(seed, x0, z0.wrapping_add(1));
    let n11 = hash_unit(seed, x0.wrapping_add(1), z0.wrapping_add(1));
    let nx0 = lerp(n00, n10, u);
    let nx1 = lerp(n01, n11, u);
    lerp(nx0, nx1, v)
}

/// 多倍频 value noise，输出位于 [0, 1]。
pub(crate) fn fbm(seed: u64, x: f32, z: f32) -> f32 {
    let mut sum = 0.0_f32;
    let mut norm = 0.0_f32;
    let mut amp = 1.0_f32;
    let mut freq = 1.0_f32;
    for octave in 0..3u64 {
        let oct_seed = seed.wrapping_add(octave.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        sum += value_noise(oct_seed, x * freq, z * freq) * amp;
        norm += amp;
        amp *= 0.5;
        freq *= 2.0;
    }
    sum / norm
}
