/* src/container_compat/gpu.rs
 *
 * Copyright 2026 Mission Center Contributors
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <http://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use magpie_platform::gpus::{ApiVersion, Gpu, OpenGLVariant};
use nix::libc::c_void;

use super::thermal;

const KGSL_CLASS_ROOT: &str = "/sys/class/kgsl";
const QUALCOMM_VENDOR_ID: u32 = 0x5143;

const EGL_CONTEXT_MAJOR_VERSION_KHR: egl::Int = 0x3098;
const EGL_CONTEXT_MINOR_VERSION_KHR: egl::Int = 0x30FB;
const EGL_PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;
const EGL_OPENGL_ES3_BIT: egl::Int = 0x0040;

#[derive(Debug, Clone)]
struct KgslDevice {
    id: String,
    sysfs_dir: PathBuf,
}

#[derive(Default)]
pub struct KgslGpuBackend {
    devices: Vec<KgslDevice>,
}

impl KgslGpuBackend {
    /// Discovers Qualcomm KGSL 3D GPUs under `/sys/class/kgsl` that are not already
    /// tracked by `nvtop` (so mainline `msm` DRM GPUs are never duplicated).
    pub fn discover(
        gpus: &mut HashMap<String, Gpu>,
        vulkan_ids_and_versions: &[(u32, ApiVersion)],
        probe_opengl: impl Fn() -> Option<(OpenGLVariant, ApiVersion)>,
    ) -> Self {
        Self::discover_in(
            Path::new(KGSL_CLASS_ROOT),
            gpus,
            vulkan_ids_and_versions,
            probe_opengl,
        )
    }

    pub(crate) fn discover_in(
        kgsl_root: &Path,
        gpus: &mut HashMap<String, Gpu>,
        vulkan_ids_and_versions: &[(u32, ApiVersion)],
        probe_opengl: impl Fn() -> Option<(OpenGLVariant, ApiVersion)>,
    ) -> Self {
        let Ok(entries) = std::fs::read_dir(kgsl_root) else {
            return Self::default();
        };

        // If nvtop already detected a Qualcomm GPU (e.g. mainline `msm` driver), skip KGSL.
        let has_qualcomm_gpu = gpus.values().any(|g| {
            g.vendor_id == QUALCOMM_VENDOR_ID
                || g.device_name
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains("adreno"))
        });
        if has_qualcomm_gpu {
            return Self::default();
        }

        let mut devices = Vec::new();
        let mut probed_gl: Option<Option<(OpenGLVariant, ApiVersion)>> = None;

        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("kgsl-"))
            })
            .collect();
        dirs.sort();

        for sysfs_dir in dirs {
            if !sysfs_dir.join("gpu_model").exists()
                && !sysfs_dir.join("clock_mhz").exists()
                && !sysfs_dir.join("gpuclk").exists()
            {
                continue;
            }

            let id = resolve_kgsl_id(&sysfs_dir);
            if gpus.contains_key(&id) {
                continue;
            }

            let raw_model = read_trimmed(&sysfs_dir.join("gpu_model"));
            let device_name = raw_model
                .as_deref()
                .map(format_adreno_model)
                .or_else(|| Some("Qualcomm Adreno".to_owned()));

            let matched_vulkan = vulkan_ids_and_versions
                .iter()
                .find(|(ids_key, _)| (ids_key >> 16) == QUALCOMM_VENDOR_ID);

            let (vendor_id, device_id, vulkan_version) = match matched_vulkan {
                Some(&(ids_key, version)) => (QUALCOMM_VENDOR_ID, ids_key & 0xffff, Some(version)),
                None => (QUALCOMM_VENDOR_ID, 0, None),
            };

            let gl = *probed_gl.get_or_insert_with(&probe_opengl);
            let (opengl_variant, opengl_version) = match gl {
                Some((variant, version)) => (Some(variant as i32), Some(version)),
                None => (None, None),
            };

            let mut gpu = Gpu {
                id: id.clone(),
                device_name,
                vendor_id,
                device_id,
                opengl_variant,
                opengl_version,
                vulkan_version,
                encode_decode_shared: false,
                ..Default::default()
            };

            let dev = KgslDevice {
                id: id.clone(),
                sysfs_dir,
            };
            update_kgsl_gpu(&dev, &mut gpu, Path::new("/sys/class/thermal"));

            gpus.insert(id, gpu);
            devices.push(dev);
        }

        Self { devices }
    }

    pub fn refresh(&mut self, gpus: &mut HashMap<String, Gpu>) {
        self.refresh_with_thermal(gpus, Path::new("/sys/class/thermal"));
    }

    pub(crate) fn refresh_with_thermal(
        &mut self,
        gpus: &mut HashMap<String, Gpu>,
        thermal_root: &Path,
    ) {
        for dev in &self.devices {
            let Some(gpu) = gpus.get_mut(&dev.id) else {
                continue;
            };
            update_kgsl_gpu(dev, gpu, thermal_root);
        }
    }
}

fn update_kgsl_gpu(dev: &KgslDevice, gpu: &mut Gpu, thermal_root: &Path) {
    gpu.utilization_percent = read_kgsl_utilization(&dev.sysfs_dir);
    gpu.clock_speed_mhz = read_kgsl_clock_mhz(&dev.sysfs_dir, "clock_mhz", "gpuclk");
    gpu.max_clock_speed_mhz = read_kgsl_clock_mhz(&dev.sysfs_dir, "max_clock_mhz", "max_gpuclk");
    gpu.temperature_c =
        read_kgsl_temp_c(&dev.sysfs_dir).or_else(|| thermal::gpu_temperature_c_in(thermal_root));
}

fn resolve_kgsl_id(sysfs_dir: &Path) -> String {
    if let Ok(canonical) = std::fs::canonicalize(sysfs_dir.join("device")) {
        if let Some(name) = canonical.file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() {
                return name.to_owned();
            }
        }
    }

    sysfs_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("kgsl-3d0")
        .to_owned()
}

pub(crate) fn format_adreno_model(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Qualcomm Adreno".to_owned();
    }

    // e.g. "Adreno830v2" -> "Qualcomm Adreno 830"
    if let Some(rest) = trimmed
        .strip_prefix("Adreno")
        .or_else(|| trimmed.strip_prefix("adreno"))
    {
        let rest = rest.trim();
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return format!("Qualcomm Adreno {digits}");
        }
        if !rest.is_empty() {
            return format!("Qualcomm Adreno {rest}");
        }
        return "Qualcomm Adreno".to_owned();
    }

    trimmed.to_owned()
}

fn read_kgsl_utilization(sysfs_dir: &Path) -> Option<f32> {
    // Prefer `gpubusy` ("<busy_us> <total_us>") when total > 0;
    // fall back to `gpu_busy_percentage` ("0 %"). Rounded to whole percent to match nvtop.
    if let Some(raw) = read_trimmed(&sysfs_dir.join("gpubusy")) {
        let mut parts = raw.split_whitespace();
        if let (Some(busy), Some(total)) = (
            parts.next().and_then(|v| v.parse::<u64>().ok()),
            parts.next().and_then(|v| v.parse::<u64>().ok()),
        ) {
            if total > 0 {
                return Some(
                    ((busy as f32 / total as f32) * 100.0)
                        .clamp(0.0, 100.0)
                        .round(),
                );
            }
        }
    }

    if let Some(raw) = read_trimmed(&sysfs_dir.join("gpu_busy_percentage")) {
        let cleaned = raw.trim_end_matches('%').trim();
        if let Ok(pct) = cleaned.parse::<f32>() {
            return Some(pct.clamp(0.0, 100.0).round());
        }
    }

    Some(0.0)
}

fn read_kgsl_clock_mhz(sysfs_dir: &Path, mhz_file: &str, hz_file: &str) -> Option<u32> {
    if let Some(mhz) = read_u64_file(&sysfs_dir.join(mhz_file)) {
        return u32::try_from(mhz).ok();
    }
    if let Some(hz) = read_u64_file(&sysfs_dir.join(hz_file)) {
        return u32::try_from(hz / 1_000_000).ok();
    }
    None
}

fn read_kgsl_temp_c(sysfs_dir: &Path) -> Option<f32> {
    let raw = read_trimmed(&sysfs_dir.join("temp"))?;
    let val = raw.parse::<i64>().ok()?;
    if (1_000..=150_000).contains(&val) {
        Some(val as f32 / 1000.0)
    } else if (1..=150).contains(&val) {
        Some(val as f32)
    } else {
        None
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn read_u64_file(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

/// Probes OpenGL / OpenGL ES version without requiring a DRM card/render node
/// (using Mesa's surfaceless EGL platform or `EGL_DEFAULT_DISPLAY`).
///
/// Intended to be called inside `run_forked` so driver faults cannot crash magpie.
pub unsafe fn probe_opengl_surfaceless() -> Option<(OpenGLVariant, ApiVersion)> {
    static EGL: OnceLock<Option<egl::DynamicInstance<egl::EGL1_2>>> = OnceLock::new();
    let egl = EGL
        .get_or_init(|| {
            let lib = unsafe { libloading::Library::new("libEGL.so.1") }.ok()?;
            unsafe { egl::DynamicInstance::<egl::EGL1_2>::load_required_from(lib) }.ok()
        })
        .as_ref()?;

    #[allow(clippy::missing_transmute_annotations)]
    let get_platform_display: Option<
        extern "C" fn(egl::Enum, *mut c_void, *const egl::Int) -> egl::EGLDisplay,
    > = egl
        .get_proc_address("eglGetPlatformDisplayEXT")
        .or_else(|| egl.get_proc_address("eglGetPlatformDisplay"))
        .map(|f| unsafe { std::mem::transmute(f) });

    let mut candidate_displays = Vec::with_capacity(2);
    if let Some(func) = get_platform_display {
        let ptr = func(
            EGL_PLATFORM_SURFACELESS_MESA,
            egl::DEFAULT_DISPLAY,
            std::ptr::null(),
        );
        if !ptr.is_null() {
            candidate_displays.push(unsafe { egl::Display::from_ptr(ptr) });
        }
    }
    if let Some(default_display) = unsafe { egl.get_display(egl::DEFAULT_DISPLAY) } {
        candidate_displays.push(default_display);
    }

    let display = candidate_displays.into_iter().find(|&candidate| {
        matches!(
            egl.initialize(candidate),
            Ok((major, minor)) if major > 1 || (major == 1 && minor >= 4)
        )
    })?;

    for (gl_api, variant, init_major, init_minor, renderable_bits) in [
        (
            egl::OPENGL_API,
            OpenGLVariant::OpenGl,
            4,
            6,
            &[egl::OPENGL_BIT][..],
        ),
        (
            egl::OPENGL_ES_API,
            OpenGLVariant::OpenGles,
            3,
            2,
            &[EGL_OPENGL_ES3_BIT, egl::OPENGL_ES2_BIT, egl::OPENGL_ES_BIT][..],
        ),
    ] {
        if egl.bind_api(gl_api).is_err() {
            continue;
        }

        let mut egl_configs = Vec::with_capacity(8);
        for &bit in renderable_bits {
            for attrs in [
                &[
                    egl::SURFACE_TYPE,
                    egl::PBUFFER_BIT,
                    egl::RENDERABLE_TYPE,
                    bit,
                    egl::NONE,
                ][..],
                &[egl::RENDERABLE_TYPE, bit, egl::NONE][..],
            ] {
                egl_configs.clear();
                if egl.choose_config(display, attrs, &mut egl_configs).is_ok()
                    && !egl_configs.is_empty()
                {
                    break;
                }
            }
            if !egl_configs.is_empty() {
                break;
            }
        }

        let Some(config) = egl_configs.into_iter().next() else {
            continue;
        };

        let mut ver_major = init_major;
        let mut ver_minor = init_minor;
        loop {
            let attribs = [
                EGL_CONTEXT_MAJOR_VERSION_KHR,
                ver_major,
                EGL_CONTEXT_MINOR_VERSION_KHR,
                ver_minor,
                egl::NONE,
            ];
            if let Ok(ctx) = egl.create_context(display, config, None, &attribs) {
                let _ = egl.destroy_context(display, ctx);
                return Some((
                    variant,
                    ApiVersion {
                        major: ver_major as u32,
                        minor: ver_minor as u32,
                        patch: None,
                    },
                ));
            }
            if ver_major == 1 && ver_minor == 0 {
                break;
            }
            if ver_minor > 0 {
                ver_minor -= 1;
            } else {
                ver_major -= 1;
                ver_minor = 9;
            }
        }
    }

    None
}
