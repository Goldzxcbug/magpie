/* src/container_compat/memory.rs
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

use magpie_platform::memory::MemoryDevice;

use super::thermal;

/// Fallback DDR/RAM temperature in milliKelvin from `/sys/class/thermal` when
/// `/sys/class/hwmon` has no `jc42`/`spd5118` DIMM sensors.
pub fn temperature_milli_k() -> Option<u32> {
    thermal::memory_temperature_milli_k()
}

/// Fallback memory module metadata (speed, DDR type, onboard form factor, slot count)
/// when DMI/SMBIOS (`udevadm info -p /sys/devices/virtual/dmi/id`) is unavailable,
/// such as on ARM64 Android/Device-Tree SoCs.
///
/// Only populates a device when real kernel DDR hardware metadata (DDR clock speed or
/// Device Tree `ddr_device_type`) is present so standard DMI-less x86 containers are
/// left untouched.
pub fn fallback_memory_devices(devices: &mut Vec<MemoryDevice>) -> u64 {
    fallback_memory_devices_in(
        devices,
        Path::new("/sys/devices/system/cpu/bus_dcvs/DDR"),
        Path::new("/sys/class/devfreq"),
        Path::new("/proc/device-tree"),
        Path::new("/proc/meminfo"),
    )
}

pub(crate) fn fallback_memory_devices_in(
    devices: &mut Vec<MemoryDevice>,
    bus_dcvs_ddr: &Path,
    devfreq_root: &Path,
    dt_root: &Path,
    meminfo_path: &Path,
) -> u64 {
    let speed = read_ddr_speed_mts(bus_dcvs_ddr, devfreq_root);
    let ram_type = read_dt_ddr_type(dt_root, speed);

    if speed.is_none() && ram_type.is_none() {
        return 0;
    }

    let size = read_mem_total_bytes(meminfo_path);
    devices.push(MemoryDevice {
        size,
        form_factor: "Row of Chips".to_owned(),
        locator: "SoC On-Board".to_owned(),
        bank_locator: String::new(),
        ram_type: ram_type.unwrap_or_default(),
        speed: speed.unwrap_or(0),
        rank: 0,
    });

    1
}

fn read_ddr_speed_mts(bus_dcvs_ddr: &Path, devfreq_root: &Path) -> Option<u64> {
    if let Some(mts) = read_freq_dir_mts(bus_dcvs_ddr, true) {
        return Some(mts);
    }

    let entries = std::fs::read_dir(devfreq_root).ok()?;
    let mut best: Option<u64> = None;
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !(name.contains("ddr") || name.contains("dram") || name.contains("dmc")) {
            continue;
        }
        if let Some(mts) = read_freq_dir_mts(&entry.path(), false) {
            best = Some(best.map_or(mts, |cur| cur.max(mts)));
        }
    }

    best
}

fn read_freq_dir_mts(dir: &Path, prefer_khz: bool) -> Option<u64> {
    let candidates = [
        read_u64_file(&dir.join("hw_max_freq")),
        read_u64_file(&dir.join("max_freq")),
        read_max_freq_list(&dir.join("available_frequencies")),
        read_u64_file(&dir.join("cur_freq")),
    ];

    for raw in candidates.into_iter().flatten() {
        if let Some(mts) = ddr_freq_to_mts(raw, prefer_khz) {
            return Some(mts);
        }
    }

    None
}

fn ddr_freq_to_mts(raw: u64, prefer_khz: bool) -> Option<u64> {
    let mhz = if raw >= 100_000_000 {
        raw / 1_000_000
    } else if raw >= 100_000 {
        raw / 1_000
    } else if !prefer_khz && raw >= 100 {
        raw
    } else {
        return None;
    };

    let mts = mhz.saturating_mul(2);
    (200..=30_000).contains(&mts).then_some(mts)
}

fn read_dt_ddr_type(dt_root: &Path, speed_mts: Option<u64>) -> Option<String> {
    let direct = dt_root.join("memory/ddr_device_type");
    if let Some(t) = parse_ddr_device_type_file(&direct, speed_mts) {
        return Some(t);
    }

    let entries = std::fs::read_dir(dt_root).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("memory") {
            continue;
        }
        if let Some(t) =
            parse_ddr_device_type_file(&entry.path().join("ddr_device_type"), speed_mts)
        {
            return Some(t);
        }
    }

    None
}

fn parse_ddr_device_type_file(path: &Path, speed_mts: Option<u64>) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() == 4 {
        let code = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let ram_type = match code {
            5 => "LPDDR3",
            6 => "LPDDR4",
            7 => "LPDDR4X",
            8 => {
                if speed_mts.is_some_and(|mts| mts > 6_800) {
                    "LPDDR5X"
                } else {
                    "LPDDR5"
                }
            }
            9 => "LPDDR5X",
            _ => return None,
        };
        return Some(ram_type.to_owned());
    }

    let text = std::str::from_utf8(&bytes)
        .ok()?
        .trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if text.to_ascii_uppercase().contains("DDR") {
        return Some(text.to_owned());
    }

    None
}

fn read_mem_total_bytes(meminfo_path: &Path) -> u64 {
    let Ok(content) = std::fs::read_to_string(meminfo_path) else {
        return 0;
    };
    for line in content.lines() {
        let mut split = line.split_whitespace();
        if split.next() == Some("MemTotal:") {
            if let Some(kb) = split.next().and_then(|v| v.parse::<u64>().ok()) {
                return kb.saturating_mul(1024);
            }
        }
    }
    0
}

fn read_u64_file(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_max_freq_list(path: &Path) -> Option<u64> {
    let content = std::fs::read_to_string(path).ok()?;
    content
        .split_whitespace()
        .filter_map(|tok| tok.parse::<u64>().ok())
        .max()
}
