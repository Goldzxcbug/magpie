/* src/npus/intel_vpu.rs
 *
 * Copyright 2026 Mission Center Developers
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

use std::path::Path;
use std::time::{Duration, Instant};

use magpie_platform::npus::Npu;

use super::NpuBackend;
use crate::read_u64;

/// Intel NPU (`intel_vpu` driver, drivers/accel/ivpu).
///
/// Utilization comes from `npu_busy_time_us`, a cumulative counter of the time the NPU had jobs
/// submitted to firmware. None of the reads resume a runtime-suspended device. From kernel 6.17,
/// reading the current frequency while the NPU is awake postpones its autosuspend.
pub(super) struct IntelVpu {
    busy_time_path: String,
    used_memory_path: Option<String>,
    current_freq_path: Option<String>,
    max_freq_path: Option<String>,
    last_busy: Option<(u64, Instant)>,
}

impl IntelVpu {
    /// Returns `None` on kernels older than 6.11, which have no NPU sysfs attributes
    pub(super) fn new(device: &Path) -> Option<Self> {
        Some(Self {
            busy_time_path: attribute(device, &["npu_busy_time_us"])?,
            used_memory_path: attribute(device, &["npu_memory_utilization"]),
            current_freq_path: attribute(
                device,
                &["freq/current_freq", "npu_current_frequency_mhz"],
            ),
            max_freq_path: attribute(device, &["freq/hw_max_freq", "npu_max_frequency_mhz"]),
            last_busy: None,
        })
    }
}

impl NpuBackend for IntelVpu {
    fn update(&mut self, npu: &mut Npu) {
        let busy_us = read_u64(self.busy_time_path.as_str(), "NPU busy time");
        let now = Instant::now();

        npu.utilization_percent = match busy_us {
            Some(busy_us) => {
                let utilization = self.last_busy.map(|(last_busy_us, last_instant)| {
                    // The counter restarts from 0 when the driver is reloaded
                    let busy_delta_us = busy_us.saturating_sub(last_busy_us);
                    busy_percent(busy_delta_us, now.saturating_duration_since(last_instant))
                });
                self.last_busy = Some((busy_us, now));
                utilization
            }
            None => {
                self.last_busy = None;
                None
            }
        };

        npu.used_memory_bytes = self
            .used_memory_path
            .as_deref()
            .and_then(|path| read_u64(path, "NPU memory usage"));
        npu.clock_speed_mhz = read_mhz(self.current_freq_path.as_deref(), "NPU current frequency");
        npu.max_clock_speed_mhz = read_mhz(self.max_freq_path.as_deref(), "NPU maximum frequency");
    }
}

/// The first of `names` that exists under `device`
fn attribute(device: &Path, names: &[&str]) -> Option<String> {
    names
        .iter()
        .map(|name| device.join(name))
        .find(|path| path.exists())
        .map(|path| path.to_string_lossy().into_owned())
}

fn read_mhz(path: Option<&str>, what: &str) -> Option<u32> {
    read_u64(path?, what).and_then(|mhz| u32::try_from(mhz).ok())
}

fn busy_percent(busy_delta_us: u64, elapsed: Duration) -> f32 {
    let elapsed_us = elapsed.as_micros() as f64;
    if elapsed_us <= 0. {
        return 0.;
    }

    (busy_delta_us as f64 * 100. / elapsed_us).clamp(0., 100.) as f32
}

#[cfg(test)]
mod tests {
    use super::super::tests::TestDir;
    use super::*;

    fn npu() -> Npu {
        Npu::default()
    }

    #[test]
    fn busy_percent_is_the_share_of_elapsed_time() {
        assert_eq!(busy_percent(100_000, Duration::from_millis(200)), 50.);
        assert_eq!(busy_percent(0, Duration::from_millis(200)), 0.);
    }

    #[test]
    fn busy_percent_handles_zero_elapsed_time() {
        assert_eq!(busy_percent(1_000, Duration::ZERO), 0.);
    }

    #[test]
    fn busy_percent_is_clamped() {
        assert_eq!(busy_percent(10_000_000, Duration::from_millis(200)), 100.);
    }

    #[test]
    fn needs_the_busy_time_attribute() {
        let dir = TestDir::new("vpu-old-kernel");
        dir.write("npu_memory_utilization", "4096\n");

        assert!(IntelVpu::new(dir.path()).is_none());
    }

    #[test]
    fn first_sample_has_no_utilization() {
        let dir = TestDir::new("vpu-first-sample");
        dir.write("npu_busy_time_us", "1000\n");
        let mut vpu = IntelVpu::new(dir.path()).unwrap();
        let mut npu = npu();

        vpu.update(&mut npu);
        assert_eq!(npu.utilization_percent, None);

        dir.write("npu_busy_time_us", "2000\n");
        vpu.update(&mut npu);
        assert!(npu.utilization_percent.is_some());
    }

    #[test]
    fn counter_reset_reads_as_idle() {
        let dir = TestDir::new("vpu-reset");
        dir.write("npu_busy_time_us", "5000000\n");
        let mut vpu = IntelVpu::new(dir.path()).unwrap();
        let mut npu = npu();

        vpu.update(&mut npu);
        dir.write("npu_busy_time_us", "100\n");
        vpu.update(&mut npu);

        assert_eq!(npu.utilization_percent, Some(0.));
    }

    #[test]
    fn primes_again_after_a_failed_read() {
        let dir = TestDir::new("vpu-reprime");
        dir.write("npu_busy_time_us", "1000\n");
        let mut vpu = IntelVpu::new(dir.path()).unwrap();
        let mut npu = npu();
        vpu.update(&mut npu);

        dir.write("npu_busy_time_us", "-1\n");
        vpu.update(&mut npu);
        assert_eq!(npu.utilization_percent, None);

        dir.write("npu_busy_time_us", "2000\n");
        vpu.update(&mut npu);
        assert_eq!(npu.utilization_percent, None);

        dir.write("npu_busy_time_us", "2000\n");
        vpu.update(&mut npu);
        assert_eq!(npu.utilization_percent, Some(0.));
    }

    #[test]
    fn reads_memory_and_prefers_the_freq_directory() {
        let dir = TestDir::new("vpu-freq");
        dir.write("npu_busy_time_us", "0\n");
        dir.write("npu_memory_utilization", "68722688\n");
        dir.write("npu_current_frequency_mhz", "800\n");
        dir.write("npu_max_frequency_mhz", "1200\n");
        dir.write("freq/current_freq", "1566\n");
        dir.write("freq/hw_max_freq", "1600\n");
        let mut vpu = IntelVpu::new(dir.path()).unwrap();
        let mut npu = npu();

        vpu.update(&mut npu);

        assert_eq!(npu.used_memory_bytes, Some(68722688));
        assert_eq!(npu.clock_speed_mhz, Some(1566));
        assert_eq!(npu.max_clock_speed_mhz, Some(1600));
    }

    #[test]
    fn falls_back_to_the_legacy_frequency_attributes() {
        let dir = TestDir::new("vpu-legacy-freq");
        dir.write("npu_busy_time_us", "0\n");
        dir.write("npu_current_frequency_mhz", "0\n");
        dir.write("npu_max_frequency_mhz", "1600\n");
        let mut vpu = IntelVpu::new(dir.path()).unwrap();
        let mut npu = npu();

        vpu.update(&mut npu);

        assert_eq!(npu.used_memory_bytes, None);
        assert_eq!(npu.clock_speed_mhz, Some(0));
        assert_eq!(npu.max_clock_speed_mhz, Some(1600));
    }

    #[test]
    fn rejects_frequencies_that_do_not_fit_u32() {
        let dir = TestDir::new("vpu-freq-overflow");
        dir.write("npu_busy_time_us", "0\n");
        dir.write("freq/hw_max_freq", "4294967297\n");
        let mut vpu = IntelVpu::new(dir.path()).unwrap();
        let mut npu = npu();

        vpu.update(&mut npu);

        assert_eq!(npu.max_clock_speed_mhz, None);
    }
}
