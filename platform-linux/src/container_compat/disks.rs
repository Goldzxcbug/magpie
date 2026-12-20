/* src/container_compat/disks.rs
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

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use glob::glob;
use magpie_platform::disks::{Disk, DiskKind, PartitionInfo};
use uucore::fsext::{statfs, FsUsage};

use crate::beginning_of_time;
use crate::util::MK_TO_0_C;

const IGNORED_PREFIXES: &[&str] = &["loop", "ram", "zram", "fd", "md", "dm", "zd"];
const MIN_UNMOUNTED_RAW_LUN_BYTES: u64 = 64 * 1024 * 1024; // Filter tiny 8-32 MiB UFS boot LUNs

#[derive(Clone, Debug)]
struct DiskStatSample {
    read_ios: u64,
    sectors_read: u64,
    read_ticks_ms: u64,
    write_ios: u64,
    sectors_written: u64,
    write_ticks_ms: u64,
    io_ticks_ms: u64,
    discard_ios: u64,
    discard_ticks_ms: u64,
    flush_ios: u64,
    flush_ticks_ms: u64,
    timestamp: Instant,
}

impl Default for DiskStatSample {
    fn default() -> Self {
        Self {
            read_ios: 0,
            sectors_read: 0,
            read_ticks_ms: 0,
            write_ios: 0,
            sectors_written: 0,
            write_ticks_ms: 0,
            io_ticks_ms: 0,
            discard_ios: 0,
            discard_ticks_ms: 0,
            flush_ios: 0,
            flush_ticks_ms: 0,
            timestamp: beginning_of_time(),
        }
    }
}

impl DiskStatSample {
    fn read(stat_path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(stat_path) else {
            return Self::default();
        };

        let mut sample = Self {
            timestamp: Instant::now(),
            ..Self::default()
        };

        for (i, token) in raw.split_whitespace().enumerate() {
            let val = token.parse::<u64>().unwrap_or(0);
            match i {
                0 => sample.read_ios = val,
                2 => sample.sectors_read = val,
                3 => sample.read_ticks_ms = val,
                4 => sample.write_ios = val,
                6 => sample.sectors_written = val,
                7 => sample.write_ticks_ms = val,
                9 => sample.io_ticks_ms = val,
                11 => sample.discard_ios = val,
                14 => sample.discard_ticks_ms = val,
                15 => sample.flush_ios = val,
                16 => {
                    sample.flush_ticks_ms = val;
                    break;
                }
                _ => {}
            }
        }

        sample
    }

    fn apply_delta(&self, prev: &Self, disk: &mut Disk) {
        let elapsed = prev.timestamp.elapsed().as_secs_f32();
        if elapsed > 0.0 && prev.timestamp != beginning_of_time() {
            let delta_io_ms = self.io_ticks_ms.saturating_sub(prev.io_ticks_ms);
            disk.busy_percent = (delta_io_ms as f32 / (elapsed * 10.0)).min(100.0);

            let delta_ticks = self.read_ticks_ms.saturating_sub(prev.read_ticks_ms)
                + self.write_ticks_ms.saturating_sub(prev.write_ticks_ms)
                + self.discard_ticks_ms.saturating_sub(prev.discard_ticks_ms)
                + self.flush_ticks_ms.saturating_sub(prev.flush_ticks_ms);
            let delta_ios = self.read_ios.saturating_sub(prev.read_ios)
                + self.write_ios.saturating_sub(prev.write_ios)
                + self.discard_ios.saturating_sub(prev.discard_ios)
                + self.flush_ios.saturating_sub(prev.flush_ios);

            disk.response_time_ms = if delta_ios > 0 {
                delta_ticks as f32 / delta_ios as f32
            } else {
                0.0
            };

            let read_bytes = self.sectors_read.saturating_sub(prev.sectors_read) as f32 * 512.0;
            let write_bytes =
                self.sectors_written.saturating_sub(prev.sectors_written) as f32 * 512.0;
            disk.rx_speed_bytes_ps = (read_bytes / elapsed).round() as u64;
            disk.tx_speed_bytes_ps = (write_bytes / elapsed).round() as u64;
        }

        disk.rx_bytes_total = self.sectors_read.saturating_mul(512);
        disk.tx_bytes_total = self.sectors_written.saturating_mul(512);
    }
}

#[derive(Clone, Debug)]
struct MountEntry {
    dev_path: String,
    mount_point: String,
    fs_type: String,
}

#[derive(Default)]
pub struct SysfsDiskFallback {
    stats: HashMap<String, DiskStatSample>,
}

impl SysfsDiskFallback {
    /// Populates disks directly from `/sys/block` and `/proc/mounts` for any block devices
    /// missed by UDisks2 (e.g. containers without udev or `/dev/sd*` nodes).
    pub fn refresh(&mut self, disks: &mut Vec<Disk>) {
        self.refresh_in(
            disks,
            Path::new("/sys/block"),
            Path::new("/proc/mounts"),
            true,
        );
    }

    pub(crate) fn refresh_in(
        &mut self,
        disks: &mut Vec<Disk>,
        sys_block: &Path,
        proc_mounts: &Path,
        allow_statfs: bool,
    ) {
        let Ok(entries) = std::fs::read_dir(sys_block) else {
            return;
        };

        let existing_ids: HashSet<String> = disks.iter().map(|d| d.id.clone()).collect();
        let has_system_disk = disks.iter().any(|d| d.is_system);

        let mounts_by_dev = parse_proc_mounts(proc_mounts);
        let root_dev_name = mounts_by_dev
            .iter()
            .find(|(_, entries)| entries.iter().any(|m| m.mount_point == "/"))
            .map(|(dev, _)| dev.clone());

        let mut seen_fallback = HashSet::new();

        let mut block_entries: Vec<(String, std::path::PathBuf)> = entries
            .filter_map(Result::ok)
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        block_entries.sort_by(|a, b| a.0.cmp(&b.0));

        for (disk_id, block_dir) in block_entries {
            if existing_ids.contains(&disk_id) {
                continue;
            }

            let is_root_backing_device = !has_system_disk
                && root_dev_name
                    .as_deref()
                    .is_some_and(|root_dev| device_matches_disk(root_dev, &disk_id));

            let is_ignored_prefix = IGNORED_PREFIXES
                .iter()
                .any(|prefix| disk_id.starts_with(prefix));

            if is_ignored_prefix && !is_root_backing_device {
                continue;
            }

            let capacity_bytes = read_u64_file(&block_dir.join("size"))
                .unwrap_or(0)
                .saturating_mul(512);
            if capacity_bytes == 0 {
                continue;
            }

            let child_parts = list_child_partitions(&block_dir, &disk_id);
            let mut matching_mounts: Vec<(&str, &Vec<MountEntry>)> = Vec::new();
            if let Some(m) = mounts_by_dev.get(&disk_id) {
                matching_mounts.push((&disk_id, m));
            }
            for part_name in &child_parts {
                if let Some(m) = mounts_by_dev.get(part_name) {
                    matching_mounts.push((part_name, m));
                }
            }

            // Skip tiny unmounted boot/firmware LUNs (e.g. 8-12 MiB UFS boot LUNs sdb/sdc/sdd),
            // even when they carry small Android firmware partitions.
            if !is_root_backing_device
                && capacity_bytes < MIN_UNMOUNTED_RAW_LUN_BYTES
                && matching_mounts.is_empty()
            {
                continue;
            }

            let mut partitions: HashMap<String, PartitionInfo> = HashMap::new();
            let mut is_system = false;

            for (dev_name, entries) in &matching_mounts {
                let Some(first) = entries.first() else {
                    continue;
                };
                let mut mountpoints: Vec<String> =
                    entries.iter().map(|e| e.mount_point.clone()).collect();
                mountpoints.sort_by_key(String::len);
                mountpoints.dedup();

                if mountpoints.iter().any(|m| m == "/") {
                    is_system = true;
                }

                let (size, used) = if allow_statfs {
                    statfs(Path::new(&first.mount_point).as_os_str())
                        .map(FsUsage::new)
                        .ok()
                        .map(|s| {
                            (
                                s.blocks.saturating_mul(s.blocksize),
                                s.blocksize.saturating_mul(s.blocks.saturating_sub(s.bfree)),
                            )
                        })
                        .unzip()
                } else {
                    (None, None)
                };

                partitions.insert(
                    first.dev_path.clone(),
                    PartitionInfo {
                        devname: format!("/dev/{dev_name}"),
                        size,
                        used,
                        filesystem: Some(first.fs_type.clone()),
                        mountpoints,
                    },
                );
            }

            let formatted_bytes = compute_formatted_bytes(&block_dir, &child_parts, &partitions);

            let sector_size = read_u64_file(&block_dir.join("queue/logical_block_size"))
                .filter(|&s| s > 0)
                .unwrap_or(512);

            let ejectable = read_u64_file(&block_dir.join("removable")).is_some_and(|v| v != 0);

            let mut disk = Disk {
                id: disk_id.clone(),
                model: read_disk_model(&block_dir, &disk_id, is_root_backing_device),
                kind: detect_disk_kind(&block_dir, &disk_id).map(|k| k.into()),
                smart_interface: None,
                capacity_bytes,
                formatted_bytes,
                is_system,
                busy_percent: 0.0,
                response_time_ms: 0.0,
                rx_speed_bytes_ps: 0,
                rx_bytes_total: 0,
                tx_speed_bytes_ps: 0,
                tx_bytes_total: 0,
                ejectable,
                temperature_milli_k: read_disk_temp_milli_k(&block_dir),
                serial_number: read_trimmed(&block_dir.join("device/serial")),
                world_wide_name: read_trimmed(&block_dir.join("device/wwid")),
                rotation_rate: None,
                sector_size,
                partitions,
            };

            let new_sample = DiskStatSample::read(&block_dir.join("stat"));
            if let Some(prev) = self.stats.get(&disk_id) {
                new_sample.apply_delta(prev, &mut disk);
            } else {
                disk.rx_bytes_total = new_sample.sectors_read.saturating_mul(512);
                disk.tx_bytes_total = new_sample.sectors_written.saturating_mul(512);
            }
            self.stats.insert(disk_id.clone(), new_sample);
            seen_fallback.insert(disk_id);

            disks.push(disk);
        }

        self.stats.retain(|id, _| seen_fallback.contains(id));
    }
}

fn parse_proc_mounts(proc_mounts: &Path) -> HashMap<String, Vec<MountEntry>> {
    let mut map: HashMap<String, Vec<MountEntry>> = HashMap::new();
    let Ok(content) = std::fs::read_to_string(proc_mounts) else {
        return map;
    };

    for line in content.lines() {
        let mut fields = line.split_whitespace();
        let (Some(dev), Some(mount_point), Some(fs_type)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };

        if !dev.starts_with("/dev/") {
            continue;
        }

        let canonical_dev = std::fs::canonicalize(dev)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| dev.to_owned());

        let Some(dev_basename) = Path::new(&canonical_dev)
            .file_name()
            .and_then(|n| n.to_str())
        else {
            continue;
        };

        map.entry(dev_basename.to_owned())
            .or_default()
            .push(MountEntry {
                dev_path: canonical_dev,
                mount_point: unescape_mount_field(mount_point),
                fs_type: fs_type.to_owned(),
            });
    }

    map
}

fn unescape_mount_field(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn device_matches_disk(dev_name: &str, disk_id: &str) -> bool {
    if dev_name == disk_id {
        return true;
    }
    if let Some(rest) = dev_name.strip_prefix(disk_id) {
        if rest.chars().all(|c| c.is_ascii_digit()) && !rest.is_empty() {
            return true;
        }
        if let Some(after_p) = rest.strip_prefix('p') {
            if !after_p.is_empty() && after_p.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn list_child_partitions(block_dir: &Path, disk_id: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(block_dir) else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name != disk_id
            && device_matches_disk(&name, disk_id)
            && entry.path().join("size").exists()
        {
            parts.push(name);
        }
    }
    parts.sort();
    parts
}

fn compute_formatted_bytes(
    block_dir: &Path,
    child_parts: &[String],
    partitions: &HashMap<String, PartitionInfo>,
) -> Option<u64> {
    if !child_parts.is_empty() {
        let total: u64 = child_parts
            .iter()
            .filter_map(|p| read_u64_file(&block_dir.join(p).join("size")))
            .map(|sectors| sectors.saturating_mul(512))
            .sum();
        if total > 0 {
            return Some(total);
        }
    }

    let mounted_total: u64 = partitions.values().filter_map(|p| p.size).sum();
    (mounted_total > 0).then_some(mounted_total)
}

fn read_disk_model(block_dir: &Path, disk_id: &str, is_root_backing: bool) -> Option<String> {
    let vendor = read_trimmed(&block_dir.join("device/vendor"));
    let model = read_trimmed(&block_dir.join("device/model"));

    match (vendor, model) {
        (Some(v), Some(m)) if m.starts_with(&v) => Some(m),
        (Some(v), Some(m)) => Some(format!("{v} {m}")),
        (Some(v), None) => Some(v),
        (None, Some(m)) => Some(m),
        (None, None) => {
            if disk_id.starts_with("loop") {
                if let Some(backing) = read_trimmed(&block_dir.join("loop/backing_file")) {
                    let file_name = Path::new(&backing)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&backing);
                    return Some(format!("Container Root ({file_name})"));
                }
                if is_root_backing {
                    return Some("Container RootFS".to_owned());
                }
            }
            None
        }
    }
}

fn detect_disk_kind(block_dir: &Path, disk_id: &str) -> Option<DiskKind> {
    if disk_id.starts_with("nvme") {
        return Some(DiskKind::NvMe);
    }
    if disk_id.starts_with("mmcblk") {
        return Some(DiskKind::EMmc);
    }
    if disk_id.starts_with("sr") {
        return Some(DiskKind::Optical);
    }
    if disk_id.starts_with("fd") {
        return Some(DiskKind::Floppy);
    }

    match read_u64_file(&block_dir.join("queue/rotational")) {
        Some(0) => Some(DiskKind::Ssd),
        Some(_) => Some(DiskKind::Hdd),
        None => None,
    }
}

fn read_disk_temp_milli_k(block_dir: &Path) -> Option<u32> {
    let pattern = format!(
        "{}/device/hwmon[0-9]*/temp[0-9]*_input",
        block_dir.display()
    );
    let paths = glob(&pattern).ok()?;
    for path in paths.filter_map(Result::ok) {
        if let Some(milli_c) = read_trimmed(&path).and_then(|s| s.parse::<i64>().ok()) {
            return Some((milli_c + MK_TO_0_C) as u32);
        }
    }
    None
}

fn read_trimmed(path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn read_u64_file(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}
