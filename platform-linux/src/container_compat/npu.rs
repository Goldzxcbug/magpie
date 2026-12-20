/* src/container_compat/npu.rs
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

use magpie_platform::npus::{Npu, NpuPowerState};

const QUALCOMM_VENDOR_ID: u32 = 0x5143;

/// Appends Qualcomm Hexagon NPU / CDSP fallback entries when `/sys/class/accel`
/// yields no NPUs (typical on Android/Qualcomm downstream kernels).
pub fn append_fallback_npus(npus: &mut Vec<Npu>) {
    if !npus.is_empty() {
        return;
    }

    append_fallback_npus_in(
        npus,
        Path::new("/sys/class/remoteproc"),
        Path::new("/sys/class/misc"),
        Path::new("/sys/devices/soc0/chip_id"),
    );
}

pub(crate) fn append_fallback_npus_in(
    npus: &mut Vec<Npu>,
    remoteproc_dir: &Path,
    misc_dir: &Path,
    soc_chip_id_path: &Path,
) {
    let Ok(entries) = std::fs::read_dir(remoteproc_dir) else {
        return;
    };

    let has_fastrpc = misc_dir.join("fastrpc-cdsp").exists()
        || misc_dir.join("fastrpc-cdsp-secure").exists()
        || misc_dir.join("fastrpc-nsp1000").exists();
    let driver = if has_fastrpc {
        "qcom-fastrpc"
    } else {
        "qcom-remoteproc"
    };

    let chip_id = std::fs::read_to_string(soc_chip_id_path)
        .ok()
        .map(|s| {
            s.trim_matches(|c: char| c == '\0' || c.is_whitespace())
                .to_owned()
        })
        .filter(|s| !s.is_empty());

    let device_name = match chip_id {
        Some(chip) => format!("Qualcomm Hexagon NPU ({chip})"),
        None => "Qualcomm Hexagon NPU".to_owned(),
    };

    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(name) = std::fs::read_to_string(path.join("name")) else {
            continue;
        };
        let name = name.trim().to_owned();
        let lower = name.to_ascii_lowercase();
        if !(lower.contains("cdsp") || lower.contains("nsp") || lower.contains("npu")) {
            continue;
        }

        let power_state = match std::fs::read_to_string(path.join("state"))
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("running") => NpuPowerState::Active,
            Some("suspended") | Some("offline") => NpuPowerState::Suspended,
            Some("crashed") => NpuPowerState::Error,
            _ => NpuPowerState::Unknown,
        };

        let mut npu = Npu {
            id: name,
            driver: driver.to_owned(),
            device_name: Some(device_name.clone()),
            vendor_id: QUALCOMM_VENDOR_ID,
            device_id: 0,
            ..Default::default()
        };
        npu.set_power_state(power_state);
        npus.push(npu);
    }
}
