//! GPU Compute 渲染路径的 opt-in 细粒度剖析（`CRAFT_PROFILE=1`）。
//!
//! 默认关闭，不改变 `[perf]` 行格式。开启后在主世界每 2 秒输出一行 `[profile]`：
//! 主世界打包各阶段、RenderWorld prepare 的上传/重建计数、GPU timestamp（可用时）
//! 或 ablation 采样；所有时间均为每帧平均毫秒数（`gpu_*` 为每次采样的 GPU 毫秒）。

use std::sync::{Arc, Mutex};

use bevy::prelude::Resource;

pub const PROFILE_ENV: &str = "CRAFT_PROFILE";
pub const ABLATE_ENV: &str = "CRAFT_PROFILE_ABLATE";
pub const GPU_STRIDE_ENV: &str = "CRAFT_PROFILE_GPU_STRIDE";

/// 仅在 `CRAFT_PROFILE=1` 时生效的 GPU 对照消融模式（用于无 timestamp 时估算 GPU 成本）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuAblation {
    #[default]
    None,
    /// 跳过 GPU Compute dispatch，仍绘制输出缓冲（读取上一帧单位输出），用于估算 compute 成本。
    Compute,
    /// 执行 Compute dispatch，但跳过单位绘制 pass（含 extras 前缀），用于估算绘制成本。
    Draw,
    /// 同时跳过 Compute dispatch 与单位绘制。
    Units,
}

impl GpuAblation {
    pub fn from_value(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "compute" => Self::Compute,
            "draw" => Self::Draw,
            "units" => Self::Units,
            _ => Self::None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Compute => "compute",
            Self::Draw => "draw",
            Self::Units => "units",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuPackTimings {
    pub visibility_ms: f64,
    pub lod_ms: f64,
    pub encode_ms: f64,
}

pub type ProfileHandle = Arc<Mutex<ProfileAccum>>;

#[derive(Debug, Default)]
pub struct ProfileAccum {
    main_frames: u32,
    visibility_ms: f64,
    lod_ms: f64,
    encode_ms: f64,
    extras_ms: f64,
    fire_fx_ms: f64,
    render_frames: u32,
    prepare_ms: f64,
    upload_bytes: u64,
    write_calls: u64,
    vec_allocs: u64,
    buffer_rebuilds: u64,
    bind_group_rebuilds: u64,
    gpu_timestamps: bool,
    gpu_samples: u32,
    gpu_compute_ms: f64,
    gpu_draw_ms: f64,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ProfileReport {
    pub main_frames: u32,
    pub visibility_ms: f64,
    pub lod_ms: f64,
    pub encode_ms: f64,
    pub extras_ms: f64,
    pub fire_fx_ms: f64,
    pub render_frames: u32,
    pub prepare_ms: f64,
    pub upload_kb: f64,
    pub writes_per_frame: f64,
    pub vec_allocs_per_frame: f64,
    pub buffer_rebuilds: u64,
    pub bind_group_rebuilds: u64,
    pub gpu_timestamps: bool,
    pub gpu_samples: u32,
    pub gpu_compute_ms: f64,
    pub gpu_draw_ms: f64,
}

#[derive(Resource, Clone)]
pub struct RenderProfile {
    enabled: bool,
    ablate: GpuAblation,
    shared: Arc<Mutex<ProfileAccum>>,
}

impl Default for RenderProfile {
    fn default() -> Self {
        Self::from_env_values(
            std::env::var(PROFILE_ENV).unwrap_or_default().as_str(),
            std::env::var(ABLATE_ENV).unwrap_or_default().as_str(),
        )
    }
}

impl RenderProfile {
    fn from_env_values(enabled: &str, ablate: &str) -> Self {
        let enabled = matches!(
            enabled.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        );
        let ablate = if enabled {
            GpuAblation::from_value(ablate)
        } else {
            GpuAblation::None
        };
        Self {
            enabled,
            ablate,
            shared: Arc::new(Mutex::new(ProfileAccum::default())),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn ablate(&self) -> GpuAblation {
        self.ablate
    }

    pub fn handle(&self) -> Option<ProfileHandle> {
        self.enabled.then(|| self.shared.clone())
    }

    pub fn record_main(&self, timings: GpuPackTimings, extras_ms: f64, fire_fx_ms: f64) {
        if !self.enabled {
            return;
        }
        if let Ok(mut acc) = self.shared.lock() {
            acc.main_frames += 1;
            acc.visibility_ms += timings.visibility_ms;
            acc.lod_ms += timings.lod_ms;
            acc.encode_ms += timings.encode_ms;
            acc.extras_ms += extras_ms;
            acc.fire_fx_ms += fire_fx_ms;
        }
    }

    pub fn take_report(&self) -> ProfileReport {
        let Ok(mut acc) = self.shared.lock() else {
            return ProfileReport::default();
        };
        let gpu_timestamps = acc.gpu_timestamps;
        let report = ProfileAccum::from_accum(&acc);
        *acc = ProfileAccum::default();
        acc.gpu_timestamps = gpu_timestamps;
        report
    }
}

impl ProfileAccum {
    fn from_accum(acc: &ProfileAccum) -> ProfileReport {
        let main_n = acc.main_frames.max(1) as f64;
        let render_n = acc.render_frames.max(1) as f64;
        ProfileReport {
            main_frames: acc.main_frames,
            visibility_ms: acc.visibility_ms / main_n,
            lod_ms: acc.lod_ms / main_n,
            encode_ms: acc.encode_ms / main_n,
            extras_ms: acc.extras_ms / main_n,
            fire_fx_ms: acc.fire_fx_ms / main_n,
            render_frames: acc.render_frames,
            prepare_ms: acc.prepare_ms / render_n,
            upload_kb: acc.upload_bytes as f64 / render_n / 1024.0,
            writes_per_frame: acc.write_calls as f64 / render_n,
            vec_allocs_per_frame: acc.vec_allocs as f64 / render_n,
            buffer_rebuilds: acc.buffer_rebuilds,
            bind_group_rebuilds: acc.bind_group_rebuilds,
            gpu_timestamps: acc.gpu_timestamps,
            gpu_samples: acc.gpu_samples,
            gpu_compute_ms: if acc.gpu_samples > 0 {
                acc.gpu_compute_ms / acc.gpu_samples as f64
            } else {
                0.0
            },
            gpu_draw_ms: if acc.gpu_samples > 0 {
                acc.gpu_draw_ms / acc.gpu_samples as f64
            } else {
                0.0
            },
        }
    }

    pub fn record_prepare(
        &mut self,
        prepare_ms: f64,
        upload_bytes: u64,
        write_calls: u64,
        vec_allocs: u64,
        buffer_rebuilds: u64,
        bind_group_rebuilds: u64,
    ) {
        self.render_frames += 1;
        self.prepare_ms += prepare_ms;
        self.upload_bytes += upload_bytes;
        self.write_calls += write_calls;
        self.vec_allocs += vec_allocs;
        self.buffer_rebuilds += buffer_rebuilds;
        self.bind_group_rebuilds += bind_group_rebuilds;
    }

    pub fn set_gpu_timestamps(&mut self, available: bool) {
        self.gpu_timestamps = available;
    }

    pub fn record_gpu(&mut self, compute_ms: f64, draw_ms: f64) {
        self.gpu_samples += 1;
        self.gpu_compute_ms += compute_ms;
        self.gpu_draw_ms += draw_ms;
    }
}

pub fn gpu_profile_stride() -> u64 {
    std::env::var(GPU_STRIDE_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_options_parse_and_stay_disabled_by_default() {
        let off = RenderProfile::from_env_values("", "units");
        assert!(!off.enabled());
        assert_eq!(off.ablate(), GpuAblation::None);
        assert!(off.handle().is_none());

        let on = RenderProfile::from_env_values("1", "compute");
        assert!(on.enabled());
        assert_eq!(on.ablate(), GpuAblation::Compute);
        assert!(on.handle().is_some());
    }

    #[test]
    fn profile_report_averages_per_frame() {
        let profile = RenderProfile::from_env_values("1", "");
        profile.record_main(
            GpuPackTimings {
                visibility_ms: 1.0,
                lod_ms: 2.0,
                encode_ms: 3.0,
            },
            0.5,
            0.25,
        );
        profile.record_main(
            GpuPackTimings {
                visibility_ms: 3.0,
                lod_ms: 4.0,
                encode_ms: 5.0,
            },
            1.5,
            0.75,
        );
        {
            let mut acc = profile.shared.lock().unwrap();
            acc.record_prepare(2.0, 2048, 4, 2, 1, 2);
            acc.record_prepare(4.0, 4096, 6, 4, 0, 1);
            acc.set_gpu_timestamps(true);
            acc.record_gpu(1.0, 2.0);
            acc.record_gpu(3.0, 6.0);
        }
        let report = profile.take_report();
        assert_eq!(report.main_frames, 2);
        assert!((report.visibility_ms - 2.0).abs() < 1e-6);
        assert!((report.lod_ms - 3.0).abs() < 1e-6);
        assert!((report.encode_ms - 4.0).abs() < 1e-6);
        assert!((report.extras_ms - 1.0).abs() < 1e-6);
        assert!((report.fire_fx_ms - 0.5).abs() < 1e-6);
        assert_eq!(report.render_frames, 2);
        assert!((report.prepare_ms - 3.0).abs() < 1e-6);
        assert!((report.upload_kb - 3.0).abs() < 1e-6);
        assert!((report.writes_per_frame - 5.0).abs() < 1e-6);
        assert!((report.vec_allocs_per_frame - 3.0).abs() < 1e-6);
        assert_eq!(report.buffer_rebuilds, 1);
        assert_eq!(report.bind_group_rebuilds, 3);
        assert!(report.gpu_timestamps);
        assert_eq!(report.gpu_samples, 2);
        assert!((report.gpu_compute_ms - 2.0).abs() < 1e-6);
        assert!((report.gpu_draw_ms - 4.0).abs() < 1e-6);
        let cleared = profile.take_report();
        assert_eq!(cleared.main_frames, 0);
        assert!(cleared.gpu_timestamps, "gpu_ts 能力标记应跨日志周期保留");
        assert_eq!(cleared.gpu_samples, 0);
    }
}
