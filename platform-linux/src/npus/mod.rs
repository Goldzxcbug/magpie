/* src/npus/mod.rs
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

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use magpie_platform::npus::{Npu, NpuPowerState};

use crate::hw_db::device_name;
use crate::{link_target_name, parse_u64, read_bytes_fixed};

mod intel_vpu;

const ACCEL_CLASS_PATH: &str = "/sys/class/accel";

/// Vendor specific part of an NPU: fills in the dynamic readings of an already enumerated
/// device. Every kernel driver exposes its counters differently, so each one gets its own backend.
trait NpuBackend: Send {
    fn update(&mut self, npu: &mut Npu);
}

/// The backend for `driver`, or why the device can't be monitored
fn backend_for_driver(driver: &str, device: &Path) -> Result<Box<dyn NpuBackend>, String> {
    match driver {
        "" => Err("no driver is bound".to_owned()),
        "intel_vpu" => match intel_vpu::IntelVpu::new(device) {
            Some(backend) => Ok(Box::new(backend)),
            None => Err("the kernel is too old for `intel_vpu`, it needs 6.11 or newer".to_owned()),
        },
        _ => Err(format!("driver `{driver}` is not supported yet")),
    }
}

struct NpuDevice {
    npu: Npu,
    runtime_status_path: Option<String>,
    backend: Box<dyn NpuBackend>,
}

pub struct NpuCache {
    accel_class: PathBuf,
    // Both keyed by the canonical sysfs path of the device
    devices: HashMap<PathBuf, NpuDevice>,
    unsupported: HashSet<PathBuf>,
    accel_class_missing_logged: bool,
    npus: Vec<Npu>,
}

impl NpuCache {
    fn with_accel_class(accel_class: impl Into<PathBuf>) -> Self {
        Self {
            accel_class: accel_class.into(),
            devices: HashMap::new(),
            unsupported: HashSet::new(),
            accel_class_missing_logged: false,
            npus: Vec::new(),
        }
    }

    fn enumerate(&mut self) {
        let entries = match std::fs::read_dir(&self.accel_class) {
            Ok(entries) => {
                self.accel_class_missing_logged = false;
                entries
            }
            Err(e) => {
                if !self.accel_class_missing_logged {
                    let path = self.accel_class.display();
                    log::debug!("No NPUs found, failed to read `{path}`: {e}");
                    self.accel_class_missing_logged = true;
                }
                self.devices.clear();
                self.unsupported.clear();
                return;
            }
        };

        let mut present = HashSet::new();
        for entry in entries.filter_map(|e| e.ok()) {
            let accel_name = entry.file_name().to_string_lossy().into_owned();
            if !accel_name.starts_with("accel") {
                continue;
            }

            let device_path = match std::fs::canonicalize(entry.path().join("device")) {
                Ok(path) => path,
                Err(e) => {
                    log::debug!("NPU {accel_name} has no backing device: {e}");
                    continue;
                }
            };

            present.insert(device_path.clone());
            if self.devices.contains_key(&device_path) || self.unsupported.contains(&device_path) {
                continue;
            }

            let driver = link_target_name(&device_path.join("driver")).unwrap_or_default();
            let backend = match backend_for_driver(&driver, &device_path) {
                Ok(backend) => backend,
                Err(reason) => {
                    log::info!("Skipping NPU {accel_name}: {reason}");
                    self.unsupported.insert(device_path);
                    continue;
                }
            };

            let npu = Self::static_info(&device_path, driver, &accel_name);
            let runtime_status_path = device_path.join("power/runtime_status");
            let runtime_status_path = runtime_status_path
                .exists()
                .then(|| runtime_status_path.to_string_lossy().into_owned());

            self.devices.insert(
                device_path,
                NpuDevice {
                    npu,
                    runtime_status_path,
                    backend,
                },
            );
        }

        self.devices.retain(|path, _| present.contains(path));
        self.unsupported.retain(|path| present.contains(path));
    }

    fn static_info(device_path: &Path, driver: String, accel_name: &str) -> Npu {
        let id = device_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| accel_name.to_owned());

        let is_pci = link_target_name(&device_path.join("subsystem")).as_deref() == Some("pci");
        let (vendor_id, device_id, pci_slot) = if is_pci {
            (
                read_hex_id(&device_path.join("vendor"), "NPU vendor ID").unwrap_or(0),
                read_hex_id(&device_path.join("device"), "NPU device ID").unwrap_or(0),
                Some(id.clone()),
            )
        } else {
            (0, 0, None)
        };

        let device_name = device_name(&device_path.to_string_lossy());

        Npu {
            id,
            driver,
            device_name,
            vendor_id,
            device_id,
            pci_slot,
            ..Default::default()
        }
    }
}

impl magpie_platform::npus::NpuCache for NpuCache {
    fn new() -> Self
    where
        Self: Sized,
    {
        Self::with_accel_class(ACCEL_CLASS_PATH)
    }

    fn refresh(&mut self) {
        self.enumerate();

        for device in self.devices.values_mut() {
            if let Some(path) = device.runtime_status_path.as_deref() {
                device.npu.set_power_state(read_power_state(path));
            }

            device.backend.update(&mut device.npu);

            log_readings(&device.npu);
        }

        self.npus = self.devices.values().map(|d| d.npu.clone()).collect();
        crate::container_compat::npu::append_fallback_npus(&mut self.npus);
        self.npus.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    }

    fn cached_entries(&self) -> &[Npu] {
        &self.npus
    }
}

fn read_hex_id(path: &Path, what: &str) -> Option<u32> {
    let mut buffer = [0; 16];
    read_bytes_fixed(path.to_string_lossy().as_ref(), what, &mut buffer)?;
    parse_u64(&buffer, 16, what).and_then(|id| u32::try_from(id).ok())
}

fn read_power_state(path: &str) -> NpuPowerState {
    let mut buffer = [0; 32];
    match read_bytes_fixed(path, "NPU runtime status", &mut buffer) {
        Some(len) => power_state(&buffer[..len.get()]),
        None => NpuPowerState::Unknown,
    }
}

fn power_state(runtime_status: &[u8]) -> NpuPowerState {
    match runtime_status.trim_ascii() {
        b"active" => NpuPowerState::Active,
        b"suspending" => NpuPowerState::Suspending,
        b"suspended" => NpuPowerState::Suspended,
        b"resuming" => NpuPowerState::Resuming,
        b"error" => NpuPowerState::Error,
        b"unsupported" => NpuPowerState::Unsupported,
        _ => NpuPowerState::Unknown,
    }
}

fn log_readings(npu: &Npu) {
    fn reading(value: Option<impl std::fmt::Display>, unit: &str) -> String {
        value.map_or_else(|| "n/a".to_owned(), |value| format!("{value} {unit}"))
    }

    if !log::log_enabled!(log::Level::Debug) {
        return;
    }

    log::debug!(
        "NPU {} ({}, {:04x}:{:04x}): utilization {}, memory {}, clock {} of {}, {:?}",
        npu.id,
        npu.driver,
        npu.vendor_id,
        npu.device_id,
        reading(npu.utilization_percent.map(|u| format!("{u:.1}")), "%"),
        reading(npu.used_memory_bytes, "B"),
        reading(npu.clock_speed_mhz, "MHz"),
        reading(npu.max_clock_speed_mhz, "MHz"),
        npu.power_state(),
    );
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use magpie_platform::npus::NpuCache as _;

    use super::*;

    /// A temporary directory, removed on drop
    pub(super) struct TestDir(PathBuf);

    impl TestDir {
        pub(super) fn new(name: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);

            let unique = SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "magpie-npu-test-{name}-{}-{unique}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();

            Self(root)
        }

        pub(super) fn path(&self) -> &Path {
            &self.0
        }

        /// Writes `contents` to `relative`, creating parent directories
        pub(super) fn write(&self, relative: impl AsRef<Path>, contents: &str) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A fake sysfs tree with an accel class directory
    struct Sysfs(TestDir);

    impl Sysfs {
        fn new(name: &str) -> Self {
            let dir = TestDir::new(name);
            std::fs::create_dir_all(dir.path().join("sys/class/accel")).unwrap();
            Self(dir)
        }

        fn accel_class(&self) -> PathBuf {
            self.0.path().join("sys/class/accel")
        }

        fn cache(&self) -> NpuCache {
            NpuCache::with_accel_class(self.accel_class())
        }

        /// Creates `sys/devices/<path>` on `bus`, bound to `driver`
        fn device(&self, path: &str, bus: &str, driver: &str) -> PathBuf {
            let sys = self.0.path().join("sys");
            let device = sys.join("devices").join(path);
            let bus = sys.join("bus").join(bus);
            let driver = bus.join("drivers").join(driver);

            std::fs::create_dir_all(&device).unwrap();
            std::fs::create_dir_all(&driver).unwrap();
            symlink(&bus, device.join("subsystem")).unwrap();
            symlink(&driver, device.join("driver")).unwrap();

            device
        }

        /// An `intel_vpu` PCI device with only the NPU attribute of kernel 6.11
        fn intel_npu(&self, slot: &str, device_id: &str) -> PathBuf {
            let device = self.device(&format!("pci0000:00/{slot}"), "pci", "intel_vpu");
            std::fs::write(device.join("vendor"), "0x8086\n").unwrap();
            std::fs::write(device.join("device"), format!("{device_id}\n")).unwrap();
            std::fs::write(device.join("npu_busy_time_us"), "0\n").unwrap();
            std::fs::create_dir_all(device.join("power")).unwrap();
            std::fs::write(device.join("power/runtime_status"), "suspended\n").unwrap();

            device
        }

        /// Creates `<device>/accel/<name>` and links it into the accel class
        fn accel(&self, name: &str, device: &Path) {
            let node = device.join("accel").join(name);
            std::fs::create_dir_all(&node).unwrap();
            symlink("../..", node.join("device")).unwrap();

            let link = self.accel_class().join(name);
            let _ = std::fs::remove_file(&link);
            symlink(&node, link).unwrap();
        }

        fn remove_accel(&self, name: &str) {
            std::fs::remove_file(self.accel_class().join(name)).unwrap();
        }
    }

    fn ids(cache: &NpuCache) -> Vec<&str> {
        cache
            .cached_entries()
            .iter()
            .map(|npu| npu.id.as_str())
            .collect()
    }

    #[test]
    fn reports_a_pci_npu_by_its_slot() {
        let sysfs = Sysfs::new("pci");
        let device = sysfs.intel_npu("0000:00:0b.0", "0x7d1d");
        sysfs.accel("accel0", &device);

        let mut cache = sysfs.cache();
        cache.refresh();

        let npu = &cache.cached_entries()[0];
        assert_eq!(npu.id, "0000:00:0b.0");
        assert_eq!(npu.pci_slot.as_deref(), Some("0000:00:0b.0"));
        assert_eq!(npu.driver, "intel_vpu");
        assert_eq!((npu.vendor_id, npu.device_id), (0x8086, 0x7d1d));
        assert_eq!(npu.power_state(), NpuPowerState::Suspended);
    }

    #[test]
    fn leaves_pci_fields_empty_for_other_buses() {
        let sysfs = Sysfs::new("platform");
        let device = sysfs.device("platform/fdab0000.npu", "platform", "intel_vpu");
        std::fs::write(device.join("npu_busy_time_us"), "0\n").unwrap();
        std::fs::write(device.join("vendor"), "0x8086\n").unwrap();
        std::fs::write(device.join("device"), "0x7d1d\n").unwrap();
        sysfs.accel("accel0", &device);

        let mut cache = sysfs.cache();
        cache.refresh();

        let npu = &cache.cached_entries()[0];
        assert_eq!(npu.id, "fdab0000.npu");
        assert_eq!(npu.pci_slot, None);
        assert_eq!((npu.vendor_id, npu.device_id), (0, 0));
        assert_eq!(npu.power_state, None);
    }

    #[test]
    fn skips_unsupported_drivers() {
        let sysfs = Sysfs::new("unsupported");
        let device = sysfs.device("pci0000:00/0000:c5:00.1", "pci", "amdxdna");
        sysfs.accel("accel0", &device);

        let mut cache = sysfs.cache();
        cache.refresh();
        cache.refresh();

        assert!(cache.cached_entries().is_empty());
        assert!(cache.unsupported.contains(&device.canonicalize().unwrap()));
    }

    #[test]
    fn skips_intel_npus_on_old_kernels() {
        let sysfs = Sysfs::new("old-kernel");
        let device = sysfs.intel_npu("0000:00:0b.0", "0x7d1d");
        std::fs::remove_file(device.join("npu_busy_time_us")).unwrap();
        sysfs.accel("accel0", &device);

        let mut cache = sysfs.cache();
        cache.refresh();

        assert!(cache.cached_entries().is_empty());
        assert_eq!(cache.unsupported.len(), 1);
    }

    #[test]
    fn drops_removed_devices() {
        let sysfs = Sysfs::new("removed");
        let npu = sysfs.intel_npu("0000:00:0b.0", "0x7d1d");
        let other = sysfs.device("pci0000:00/0000:c5:00.1", "pci", "amdxdna");
        sysfs.accel("accel0", &npu);
        sysfs.accel("accel1", &other);

        let mut cache = sysfs.cache();
        cache.refresh();
        assert_eq!((cache.devices.len(), cache.unsupported.len()), (1, 1));

        sysfs.remove_accel("accel0");
        sysfs.remove_accel("accel1");
        cache.refresh();

        assert!(cache.cached_entries().is_empty());
        assert_eq!((cache.devices.len(), cache.unsupported.len()), (0, 0));
    }

    #[test]
    fn treats_a_reused_accel_node_as_a_new_device() {
        let sysfs = Sysfs::new("reused");
        let first = sysfs.intel_npu("0000:00:0b.0", "0x7d1d");
        let unsupported = sysfs.device("pci0000:00/0000:c5:00.1", "pci", "amdxdna");
        let second = sysfs.intel_npu("0000:01:00.0", "0xad1d");
        sysfs.accel("accel0", &first);
        sysfs.accel("accel1", &unsupported);

        let mut cache = sysfs.cache();
        cache.refresh();
        assert_eq!(ids(&cache), ["0000:00:0b.0"]);

        sysfs.accel("accel0", &second);
        sysfs.accel("accel1", &first);
        cache.refresh();

        assert_eq!(ids(&cache), ["0000:00:0b.0", "0000:01:00.0"]);
        assert_eq!(cache.cached_entries()[1].device_id, 0xad1d);
        assert!(cache.unsupported.is_empty());
    }

    #[test]
    fn sorts_by_id() {
        let sysfs = Sysfs::new("sorted");
        let mut expected = Vec::new();
        for (index, bus) in (0..8u8).rev().enumerate() {
            let slot = format!("0000:{bus:02x}:00.0");
            sysfs.accel(&format!("accel{index}"), &sysfs.intel_npu(&slot, "0x7d1d"));
            expected.push(slot);
        }
        expected.sort();

        let mut cache = sysfs.cache();
        cache.refresh();

        assert_eq!(ids(&cache), expected);
    }

    #[test]
    fn clears_state_once_the_accel_class_is_gone() {
        let sysfs = Sysfs::new("class-gone");
        let unsupported = sysfs.device("pci0000:00/0000:c5:00.1", "pci", "amdxdna");
        sysfs.accel("accel0", &unsupported);
        sysfs.accel("accel1", &sysfs.intel_npu("0000:00:0b.0", "0x7d1d"));

        let mut cache = sysfs.cache();
        cache.refresh();
        assert_eq!((cache.devices.len(), cache.unsupported.len()), (1, 1));

        std::fs::remove_dir_all(sysfs.accel_class()).unwrap();
        cache.refresh();
        assert!(cache.accel_class_missing_logged);
        assert!(cache.cached_entries().is_empty());
        assert_eq!((cache.devices.len(), cache.unsupported.len()), (0, 0));

        std::fs::create_dir_all(sysfs.accel_class()).unwrap();
        cache.refresh();
        assert!(!cache.accel_class_missing_logged);
    }

    #[test]
    fn maps_runtime_status_to_power_state() {
        let cases = [
            (&b"active\n"[..], NpuPowerState::Active),
            (b"suspending\n", NpuPowerState::Suspending),
            (b"suspended\n", NpuPowerState::Suspended),
            (b"resuming\n", NpuPowerState::Resuming),
            (b"error\n", NpuPowerState::Error),
            (b"unsupported\n", NpuPowerState::Unsupported),
            (b"something else\n", NpuPowerState::Unknown),
        ];

        for (runtime_status, expected) in cases {
            assert_eq!(power_state(runtime_status), expected);
        }
    }
}
