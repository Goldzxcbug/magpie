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

use std::path::Path;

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
