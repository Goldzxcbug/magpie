/* src/container_compat/battery.rs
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

use magpie_platform::battery::Battery;

const POWER_SUPPLY_ROOT: &str = "/sys/class/power_supply";
const DEFAULT_LIION_NOMINAL_VOLTAGE: f32 = 3.85;

/// Normalizes missing or unit-mismatched battery readings commonly seen on Android /
/// mobile SoC kernels (e.g. `Li-ion` sysfs technology string, `charge_now` in mAh vs
/// `charge_full` in uAh, `current_now` in mA vs uA when `power_now == 0`, and `temp`
/// in tenths of °C).
///
/// On standard desktop/laptop kernels where sysfs/UPower values are already valid,
/// this function leaves all fields untouched.
pub fn normalize_battery(battery: &mut Battery) {
    normalize_battery_in(battery, Path::new(POWER_SUPPLY_ROOT));
}

pub(crate) fn normalize_battery_in(battery: &mut Battery, power_supply_root: &Path) {
    let dir = power_supply_root.join(&battery.name);
    if !dir.is_dir() {
        return;
    }

    if battery.power_supply.is_none()
        && read_trimmed(&dir.join("type")).as_deref() == Some("Battery")
    {
        battery.power_supply = Some(true);
    }

    if battery.technology.is_none() {
        battery.technology = read_trimmed(&dir.join("technology"))
            .as_deref()
            .and_then(map_sysfs_technology);
    }

    if battery.voltage.is_none() {
        battery.voltage = read_i64_file(&dir.join("voltage_now"))
            .filter(|&uv| uv > 0)
            .map(|uv| uv as f32 / 1_000_000.0);
    }

    let ref_voltage = battery
        .voltage
        .filter(|&v| v > 0.5)
        .or_else(|| {
            read_i64_file(&dir.join("voltage_ocv"))
                .filter(|&uv| uv > 0)
                .map(|uv| uv as f32 / 1_000_000.0)
        })
        .unwrap_or(DEFAULT_LIION_NOMINAL_VOLTAGE);

    if battery.energy_full.is_none() {
        if let Some(uah) = read_charge_uah(&dir.join("charge_full")) {
            battery.energy_full =
                Some(((uah as f64 * ref_voltage as f64) / 1_000_000.0).round() as u32);
        }
    }

    if battery.energy_full_design.is_none() {
        if let Some(uah) = read_charge_uah(&dir.join("charge_full_design")) {
            battery.energy_full_design =
                Some(((uah as f64 * ref_voltage as f64) / 1_000_000.0).round() as u32);
        }
    }

    if battery.capacity.is_none() {
        if let (Some(full), Some(design)) = (battery.energy_full, battery.energy_full_design) {
            if design > 0 {
                battery.capacity = Some(full as f32 / design as f32);
            }
        }
    }

    // Fix Android/Oplus driver quirk where `charge_now` is exposed in mAh while `charge_full`
    // is in uAh, causing UPower to report ~0.02 Wh when the battery is ~89% charged.
    if let Some(full_mwh) = battery.energy_full.filter(|&ef| ef >= 500) {
        let energy_implausible = match battery.energy {
            None => true,
            Some(cur_mwh) => battery.percentage >= 0.05 && cur_mwh < (full_mwh / 100),
        };
        if energy_implausible && battery.percentage > 0.0 {
            let clamped_pct = battery.percentage.clamp(0.0, 1.0);
            battery.energy = Some((full_mwh as f32 * clamped_pct).round() as u32);
        }
    }

    // Fix Android/Oplus quirk where `power_now == 0` and `current_now` is reported in mA
    // instead of uA, leading to `0 W` or `0.001 W` readings while actively charging/discharging.
    let active_state = matches!(battery.state, Some(1) | Some(2));
    let power_missing_or_tiny = battery.power.is_none_or(|p| p.abs() < 0.05);
    if active_state && power_missing_or_tiny {
        if let Some(raw_current) = read_i64_file(&dir.join("current_now")) {
            let abs_current = raw_current.unsigned_abs();
            let amps = if abs_current >= 50_000 {
                // Standard Linux power_supply unit: microamps (uA)
                Some(abs_current as f32 / 1_000_000.0)
            } else if abs_current >= 10 {
                // Mobile kernel quirk: milliamps (mA)
                Some(abs_current as f32 / 1_000.0)
            } else {
                None
            };

            if let Some(amps) = amps {
                let watts = amps * ref_voltage;
                if watts >= 0.05 && watts <= 300.0 {
                    battery.power = Some(watts);
                }
            }
        }
    }

    if battery.temp.is_none() {
        if let Some(raw_temp) = read_i64_file(&dir.join("temp")) {
            // Standard power_supply `temp` is in tenths of °C (e.g. 257 => 25.7 °C)
            if (-200..=1500).contains(&raw_temp) {
                battery.temp = Some(raw_temp as f32 / 10.0);
            }
        }
    }
}

fn map_sysfs_technology(tech: &str) -> Option<i32> {
    // Matches UPower BatteryTechnology enum values
    match tech.trim() {
        "Li-ion" => Some(1),
        "Li-poly" => Some(2),
        "LiFePO4" => Some(3),
        "Lead-acid" => Some(4),
        "NiCd" => Some(5),
        "NiMH" => Some(6),
        _ => None,
    }
}

fn read_charge_uah(path: &Path) -> Option<u64> {
    let val = read_i64_file(path)?;
    if val <= 0 {
        return None;
    }
    let val = val as u64;
    // Normalize mAh quirk (1,000..=50,000) to uAh
    if (1_000..=50_000).contains(&val) {
        Some(val * 1_000)
    } else {
        Some(val)
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn read_i64_file(path: &Path) -> Option<i64> {
    read_trimmed(path)?.parse::<i64>().ok()
}
