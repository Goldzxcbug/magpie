/* src/container_compat/cpu.rs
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

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::thermal;

/// Resolves a human-readable CPU/SoC name when upstream `sysinfo` returns an empty
/// string or an unresolved ARM implementer/part fallback (e.g. hex part IDs like `0x001`).
///
/// Returns `None` if `upstream_name` already looks valid and human-readable.
pub fn resolve_name(upstream_name: &str) -> Option<String> {
    resolve_name_in(
        upstream_name,
        Path::new("/sys/devices/soc0"),
        Path::new("/proc/cpuinfo"),
        Path::new("/proc/device-tree/model"),
    )
}

/// Fallback base/boost frequency in kHz when `base_frequency`, `bios_limit`, and
/// `acpi_cppc/nominal_freq` are absent (common on ARM/Android SoCs).
pub fn base_freq_khz() -> Option<u64> {
    base_freq_khz_in(Path::new("/sys/devices/system/cpu/cpufreq"))
}

/// Fallback CPU temperature in °C via `/sys/class/thermal` when `/sys/class/hwmon`
/// has no desktop CPU sensor (`k10temp`, `coretemp`, `zenpower`).
pub fn temperature() -> Option<f32> {
    thermal::cpu_temperature_c()
}

/// Two-tier fallback for CPU cache sizes (in bytes, indexed by cache level 1..=4)
/// when `/sys/devices/system/cpu/cpu*/cache/index*/size` is absent:
/// 1. Device Tree (`/proc/device-tree/cpus/`) `i-cache-size`, `d-cache-size`, and `cache-size`
/// 2. Known SoC cache specifications matched by `soc0/chip_id` + actual CPU cluster topology
pub fn fallback_cache_info() -> [Option<u64>; 5] {
    fallback_cache_info_in(
        Path::new("/proc/device-tree/cpus"),
        Path::new("/sys/devices/soc0"),
        Path::new("/sys/devices/system/cpu"),
    )
}

pub(crate) fn resolve_name_in(
    upstream_name: &str,
    soc0_dir: &Path,
    cpuinfo_path: &Path,
    dt_model_path: &Path,
) -> Option<String> {
    if !needs_cpu_name_fallback(upstream_name) {
        return None;
    }

    let core_arch = parse_arm_core_name(cpuinfo_path);

    if let Some(soc_name) = read_soc0_name(soc0_dir) {
        if let Some(arch) = core_arch {
            let short_arch = arch
                .strip_prefix("Qualcomm ")
                .filter(|_| soc_name.to_ascii_lowercase().starts_with("qualcomm "))
                .unwrap_or(&arch);
            if !soc_name
                .to_ascii_lowercase()
                .contains(&short_arch.to_ascii_lowercase())
            {
                if let Some(prefix) = soc_name.strip_suffix(')') {
                    return Some(format!("{prefix}, {short_arch})"));
                }
                return Some(format!("{soc_name} ({short_arch})"));
            }
        }
        return Some(soc_name);
    }

    if let Some(hw) = parse_cpuinfo_hardware(cpuinfo_path) {
        if let Some(arch) = core_arch {
            return Some(format!("{hw} ({arch})"));
        }
        return Some(hw);
    }

    if let Some(arch) = core_arch {
        return Some(arch);
    }

    read_trimmed_nul(dt_model_path)
}

fn needs_cpu_name_fallback(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return true;
    }

    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "arm" | "aarch64" | "arm64" | "qualcomm" | "unknown" | "unknown cpu"
    ) {
        return true;
    }

    // Detect unresolved hex CPU part/implementer tokens such as `Qualcomm 0x001` or `0x51/0x001`
    // without false-matching desktop CPU names like `Ryzen 9 7950X`.
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| {
            tok.strip_prefix("0x")
                .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        })
}

fn read_soc0_name(soc0_dir: &Path) -> Option<String> {
    let chip_id = read_trimmed_nul(&soc0_dir.join("chip_id"));
    let family = read_trimmed_nul(&soc0_dir.join("family"));
    let machine = read_trimmed_nul(&soc0_dir.join("machine"));

    if let Some(ref chip) = chip_id {
        if let Some(marketing) = known_qualcomm_soc(chip) {
            return Some(format!("{marketing} ({chip})"));
        }
    }

    match (family, chip_id, machine) {
        (Some(fam), Some(chip), _) => {
            if fam.eq_ignore_ascii_case("snapdragon") {
                Some(format!("Qualcomm {fam} {chip}"))
            } else {
                Some(format!("{fam} {chip}"))
            }
        }
        (Some(fam), None, Some(mach)) => {
            if fam.eq_ignore_ascii_case("snapdragon") {
                Some(format!("Qualcomm {fam} {mach}"))
            } else {
                Some(format!("{fam} {mach}"))
            }
        }
        (None, Some(chip), _) => Some(chip),
        (None, None, Some(mach)) => Some(mach),
        (Some(fam), None, None) => Some(fam),
        (None, None, None) => None,
    }
}

fn known_qualcomm_soc(chip_id: &str) -> Option<&'static str> {
    let upper = chip_id.trim().to_ascii_uppercase();
    match upper.as_str() {
        "SM8750" | "SM8750P" | "SM8750-AB" | "SM8750-AC" => Some("Qualcomm Snapdragon 8 Elite"),
        "SM8650" | "SM8650P" | "SM8650-AB" | "SM8650-AC" => Some("Qualcomm Snapdragon 8 Gen 3"),
        "SM8550" | "SM8550P" | "SM8550-AB" | "SM8550-AC" => Some("Qualcomm Snapdragon 8 Gen 2"),
        "SM8475" | "SM8475P" => Some("Qualcomm Snapdragon 8+ Gen 1"),
        "SM8450" => Some("Qualcomm Snapdragon 8 Gen 1"),
        "SM8635" => Some("Qualcomm Snapdragon 8s Gen 3"),
        "SM8735" => Some("Qualcomm Snapdragon 8s Gen 4"),
        "SM8850" | "SM8850P" => Some("Qualcomm Snapdragon 8 Elite Gen 5"),
        _ => None,
    }
}

fn parse_arm_core_name(cpuinfo_path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(cpuinfo_path).ok()?;
    let mut implementer: Option<u32> = None;
    let mut parts: Vec<(u32, u32)> = Vec::new();

    for line in content.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("CPU implementer") {
            implementer = parse_hex_or_dec(val);
        } else if key.eq_ignore_ascii_case("CPU part") {
            if let (Some(imp), Some(part)) = (implementer, parse_hex_or_dec(val)) {
                if !parts.contains(&(imp, part)) {
                    parts.push((imp, part));
                }
            }
        }
    }

    let names: Vec<&'static str> = parts
        .into_iter()
        .filter_map(|(imp, part)| lookup_arm_part(imp, part))
        .collect();

    if names.is_empty() {
        None
    } else {
        let mut deduped = Vec::new();
        for name in names {
            if !deduped.contains(&name) {
                deduped.push(name);
            }
        }
        Some(deduped.join(" / "))
    }
}

fn lookup_arm_part(implementer: u32, part: u32) -> Option<&'static str> {
    match (implementer, part) {
        // Qualcomm
        (0x51, 0x001) => Some("Qualcomm Oryon"),
        (0x51, 0x002) => Some("Qualcomm Oryon 2"),
        (0x51, 0x800 | 0x801) => Some("Qualcomm Kryo 2xx"),
        (0x51, 0x802 | 0x803) => Some("Qualcomm Kryo 3xx"),
        (0x51, 0x804 | 0x805) => Some("Qualcomm Kryo 4xx"),
        // ARM
        (0x41, 0xd85) => Some("ARM Cortex-X925"),
        (0x41, 0xd87) => Some("ARM Cortex-A725"),
        (0x41, 0xd82) => Some("ARM Cortex-X4"),
        (0x41, 0xd81) => Some("ARM Cortex-A720"),
        (0x41, 0xd80) => Some("ARM Cortex-A520"),
        (0x41, 0xd4e) => Some("ARM Cortex-X3"),
        (0x41, 0xd4d) => Some("ARM Cortex-A715"),
        (0x41, 0xd48) => Some("ARM Cortex-X2"),
        (0x41, 0xd47) => Some("ARM Cortex-A710"),
        (0x41, 0xd46) => Some("ARM Cortex-A510"),
        (0x41, 0xd44) => Some("ARM Cortex-X1"),
        (0x41, 0xd41) => Some("ARM Cortex-A78"),
        (0x41, 0xd0d) => Some("ARM Cortex-A77"),
        (0x41, 0xd0b) => Some("ARM Cortex-A76"),
        (0x41, 0xd05) => Some("ARM Cortex-A55"),
        (0x41, 0xd4f) => Some("ARM Neoverse V2"),
        (0x41, 0xd49) => Some("ARM Neoverse N2"),
        (0x41, 0xd0c) => Some("ARM Neoverse N1"),
        _ => None,
    }
}

fn parse_cpuinfo_hardware(cpuinfo_path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(cpuinfo_path).ok()?;
    for line in content.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.eq_ignore_ascii_case("Hardware") || key.eq_ignore_ascii_case("Model") {
            let val = val.trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

pub(crate) fn base_freq_khz_in(cpufreq_dir: &Path) -> Option<u64> {
    let entries = std::fs::read_dir(cpufreq_dir).ok()?;
    let mut max_khz: Option<u64> = None;

    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("policy") {
            continue;
        }
        let policy_dir = entry.path();
        let freq = read_u64_file(&policy_dir.join("cpuinfo_max_freq"))
            .or_else(|| read_u64_file(&policy_dir.join("scaling_max_freq")));

        if let Some(freq) = freq.filter(|&f| f > 0) {
            max_khz = Some(max_khz.map_or(freq, |cur| cur.max(freq)));
        }
    }

    max_khz
}

fn parse_hex_or_dec(s: &str) -> Option<u32> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

fn read_u64_file(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_trimmed_nul(path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    let cleaned = content.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

pub(crate) fn fallback_cache_info_in(
    dt_cpus_dir: &Path,
    soc0_dir: &Path,
    sys_cpu_dir: &Path,
) -> [Option<u64>; 5] {
    let dt_caches = read_dt_cache_info(dt_cpus_dir);
    if dt_caches[1..].iter().any(Option::is_some) {
        return dt_caches;
    }

    lookup_soc_cache_info(soc0_dir, sys_cpu_dir)
}

fn read_dt_cache_info(dt_cpus_dir: &Path) -> [Option<u64>; 5] {
    let mut result = [None; 5];
    let Ok(entries) = std::fs::read_dir(dt_cpus_dir) else {
        return result;
    };

    let mut phandles: HashMap<u32, PathBuf> = HashMap::new();
    let mut cpu_dirs: Vec<PathBuf> = Vec::new();

    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        index_dt_phandles(&path, &mut phandles, 2);

        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("cpu@") {
            cpu_dirs.push(path);
        }
    }

    let mut visited_cache_nodes: HashSet<PathBuf> = HashSet::new();

    for cpu_dir in cpu_dirs {
        let l1i = read_dt_be_u32(&cpu_dir.join("i-cache-size")).unwrap_or(0) as u64;
        let l1d = read_dt_be_u32(&cpu_dir.join("d-cache-size")).unwrap_or(0) as u64;
        let l1_core = l1i.saturating_add(l1d);
        if l1_core > 0 {
            result[1] = Some(result[1].unwrap_or(0).saturating_add(l1_core));
        }

        if let Some(next_phandle) = read_dt_be_u32(&cpu_dir.join("next-level-cache")) {
            let mut cur_phandle = Some(next_phandle);
            let mut hops = 0;
            while let Some(ph) = cur_phandle {
                if hops >= 4 {
                    break;
                }
                hops += 1;
                let Some(node_path) = phandles.get(&ph) else {
                    break;
                };
                if !visited_cache_nodes.insert(node_path.clone()) {
                    break;
                }
                accumulate_dt_cache_node(node_path, &mut result);
                cur_phandle = read_dt_be_u32(&node_path.join("next-level-cache"));
            }
        } else if let Ok(sub_entries) = std::fs::read_dir(&cpu_dir) {
            for sub in sub_entries.filter_map(Result::ok) {
                let sub_path = sub.path();
                if !sub_path.is_dir() {
                    continue;
                }
                let sub_name = sub.file_name().to_string_lossy().to_ascii_lowercase();
                if sub_name.contains("cache") && visited_cache_nodes.insert(sub_path.clone()) {
                    accumulate_dt_cache_node(&sub_path, &mut result);
                }
            }
        }
    }

    result
}

fn index_dt_phandles(dir: &Path, map: &mut HashMap<u32, PathBuf>, depth: u8) {
    if let Some(ph) = read_dt_be_u32(&dir.join("phandle")) {
        map.insert(ph, dir.to_path_buf());
    }
    if depth == 0 {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                index_dt_phandles(&path, map, depth - 1);
            }
        }
    }
}

fn accumulate_dt_cache_node(node_path: &Path, result: &mut [Option<u64>; 5]) {
    let Some(size) = read_dt_be_u32(&node_path.join("cache-size")).filter(|&s| s > 0) else {
        return;
    };
    let level = read_dt_be_u32(&node_path.join("cache-level")).or_else(|| {
        let name = node_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.contains("l2") {
            Some(2)
        } else if name.contains("l3") {
            Some(3)
        } else if name.contains("l4") {
            Some(4)
        } else {
            None
        }
    });

    if let Some(level @ 2..=4) = level {
        let idx = level as usize;
        result[idx] = Some(result[idx].unwrap_or(0).saturating_add(size as u64));
    }
}

fn lookup_soc_cache_info(soc0_dir: &Path, sys_cpu_dir: &Path) -> [Option<u64>; 5] {
    let Some(chip_id) = read_trimmed_nul(&soc0_dir.join("chip_id")) else {
        return [None; 5];
    };
    let upper = chip_id.to_ascii_uppercase();
    let (cpu_count, l2_cluster_sizes) = detect_cpu_l2_topology(sys_cpu_dir);

    match upper.as_str() {
        // Qualcomm Snapdragon 8 Elite (Oryon V2):
        // - Prime cluster (2 cores): 192 KiB L1I + 96 KiB L1D per core (288 KiB), 12 MiB shared L2
        // - Performance cluster (5-6 cores): 64 KiB L1I + 64 KiB L1D per core (128 KiB), 12 MiB shared L2
        // - No CPU L3 cache (8 MiB SoC SLC is not CPU L3 -> keep None / N/A)
        "SM8750" | "SM8750P" | "SM8750-AB" | "SM8750-AC" | "SM8750-3-AB" => {
            if l2_cluster_sizes.len() == 2 && l2_cluster_sizes[0] == 2 {
                let prime_cores = l2_cluster_sizes[0] as u64;
                let perf_cores = l2_cluster_sizes[1] as u64;
                let l1_bytes = (prime_cores * 288 + perf_cores * 128) * 1024;
                let l2_bytes = 24 * 1024 * 1024;
                return [None, Some(l1_bytes), Some(l2_bytes), None, None];
            }
            if l2_cluster_sizes.is_empty() && cpu_count == 8 {
                let l1_bytes = (2 * 288 + 6 * 128) * 1024;
                let l2_bytes = 24 * 1024 * 1024;
                return [None, Some(l1_bytes), Some(l2_bytes), None, None];
            }
            [None; 5]
        }
        _ => [None; 5],
    }
}

fn detect_cpu_l2_topology(sys_cpu_dir: &Path) -> (usize, Vec<usize>) {
    let Ok(entries) = std::fs::read_dir(sys_cpu_dir) else {
        return (0, Vec::new());
    };

    let mut cpu_count = 0usize;
    let mut l2_clusters: BTreeSet<Vec<u16>> = BTreeSet::new();

    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(num_str) = name.strip_prefix("cpu") else {
            continue;
        };
        if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        cpu_count += 1;

        let cache_dir = entry.path().join("cache");
        let Ok(cache_entries) = std::fs::read_dir(cache_dir) else {
            continue;
        };

        for idx_entry in cache_entries.filter_map(Result::ok) {
            let idx_name = idx_entry.file_name().to_string_lossy().into_owned();
            if !idx_name.starts_with("index") {
                continue;
            }
            let idx_path = idx_entry.path();
            if read_u64_file(&idx_path.join("level")) != Some(2) {
                continue;
            }
            if let Ok(scl) = std::fs::read_to_string(idx_path.join("shared_cpu_list")) {
                let cpus = parse_cpu_list(&scl);
                if !cpus.is_empty() {
                    l2_clusters.insert(cpus);
                }
            }
        }
    }

    let mut cluster_sizes: Vec<usize> = l2_clusters.into_iter().map(|c| c.len()).collect();
    cluster_sizes.sort_unstable();
    (cpu_count, cluster_sizes)
}

fn parse_cpu_list(spec: &str) -> Vec<u16> {
    let mut cpus = Vec::new();
    for part in spec.trim().split(',') {
        let part = part.trim();
        if let Some((start, end)) = part.split_once('-') {
            if let (Ok(s), Ok(e)) = (start.parse::<u16>(), end.parse::<u16>()) {
                for id in s..=e {
                    cpus.push(id);
                }
            }
        } else if let Ok(id) = part.parse::<u16>() {
            cpus.push(id);
        }
    }
    cpus.sort_unstable();
    cpus.dedup();
    cpus
}

fn read_dt_be_u32(path: &Path) -> Option<u32> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() == 4 {
        Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else {
        None
    }
}
