/* src/container_compat/thermal.rs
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

use std::path::Path;

use crate::util::MK_TO_0_C;

const THERMAL_SYSFS_ROOT: &str = "/sys/class/thermal";

// Reject disconnected/placeholder sensors (e.g. -40960) and non-temperature zones
// such as battery voltage/current/BCL limits exposed under /sys/class/thermal.
const MIN_VALID_MILLI_C: i64 = 1_000;
const MAX_VALID_MILLI_C: i64 = 150_000;

/// Exact or prefix matcher for thermal zone `type` strings (compared in lowercase).
#[derive(Clone, Copy)]
enum ZoneMatch {
    Exact(&'static str),
    Prefix(&'static str),
}

impl ZoneMatch {
    fn matches(self, zone_type: &str) -> bool {
        match self {
            Self::Exact(s) => zone_type == s,
            Self::Prefix(p) => zone_type.starts_with(p),
        }
    }
}

pub fn cpu_temperature_c() -> Option<f32> {
    cpu_temperature_c_in(Path::new(THERMAL_SYSFS_ROOT))
}

pub fn memory_temperature_milli_k() -> Option<u32> {
    memory_temperature_milli_k_in(Path::new(THERMAL_SYSFS_ROOT))
}

pub(crate) fn cpu_temperature_c_in(root: &Path) -> Option<f32> {
    const PRIMARY: &[ZoneMatch] = &[
        ZoneMatch::Prefix("cpu-"),
        ZoneMatch::Prefix("cpuss-"),
        ZoneMatch::Prefix("cpu_"),
        ZoneMatch::Exact("cpu"),
        ZoneMatch::Exact("x86_pkg_temp"),
        ZoneMatch::Prefix("tcpu"),
        ZoneMatch::Prefix("big-cluster"),
        ZoneMatch::Prefix("little-cluster"),
        ZoneMatch::Prefix("prime-cluster"),
    ];
    const SECONDARY: &[ZoneMatch] = &[
        ZoneMatch::Prefix("soc_thermal"),
        ZoneMatch::Prefix("soc-thermal"),
        ZoneMatch::Exact("soc"),
    ];

    max_zone_temp_milli_c(root, PRIMARY)
        .or_else(|| max_zone_temp_milli_c(root, SECONDARY))
        .map(|milli_c| milli_c as f32 / 1000.0)
}

pub(crate) fn gpu_temperature_c_in(root: &Path) -> Option<f32> {
    const MATCHERS: &[ZoneMatch] = &[
        ZoneMatch::Prefix("gpuss-"),
        ZoneMatch::Prefix("gpu-"),
        ZoneMatch::Prefix("gpu_"),
        ZoneMatch::Exact("gpu"),
        ZoneMatch::Prefix("kgsl"),
    ];

    max_zone_temp_milli_c(root, MATCHERS).map(|milli_c| milli_c as f32 / 1000.0)
}

pub(crate) fn memory_temperature_milli_k_in(root: &Path) -> Option<u32> {
    const MATCHERS: &[ZoneMatch] = &[
        ZoneMatch::Exact("ddr"),
        ZoneMatch::Prefix("ddr-"),
        ZoneMatch::Prefix("ddr_"),
        ZoneMatch::Exact("dram"),
        ZoneMatch::Prefix("dram-"),
        ZoneMatch::Prefix("dram_"),
    ];

    max_zone_temp_milli_c(root, MATCHERS).map(|milli_c| (milli_c + MK_TO_0_C) as u32)
}

fn max_zone_temp_milli_c(root: &Path, matchers: &[ZoneMatch]) -> Option<i64> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut max_temp: Option<i64> = None;

    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("thermal_zone") {
            continue;
        }

        let path = entry.path();
        let Ok(zone_type) = std::fs::read_to_string(path.join("type")) else {
            continue;
        };
        let zone_type = zone_type.trim().to_ascii_lowercase();
        if !matchers.iter().any(|m| m.matches(&zone_type)) {
            continue;
        }

        let Ok(temp_str) = std::fs::read_to_string(path.join("temp")) else {
            continue;
        };
        let Ok(milli_c) = temp_str.trim().parse::<i64>() else {
            continue;
        };

        if !(MIN_VALID_MILLI_C..=MAX_VALID_MILLI_C).contains(&milli_c) {
            continue;
        }

        if max_temp.is_none_or(|cur| milli_c > cur) {
            max_temp = Some(milli_c);
        }
    }

    max_temp
}
