/* src/container_compat/tests.rs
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
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use magpie_platform::battery::Battery;
use magpie_platform::disks::{Disk, DiskKind};
use magpie_platform::gpus::{ApiVersion, Gpu, OpenGLVariant};
use magpie_platform::memory::MemoryDevice;
use magpie_platform::network::{ConnectionKind, ConnectionState};
use magpie_platform::npus::{Npu, NpuPowerState};

use super::battery::normalize_battery_in;
use super::cpu::{base_freq_khz_in, fallback_cache_info_in, resolve_name_in};
use super::disks::SysfsDiskFallback;
use super::gpu::{format_adreno_model, KgslGpuBackend};
use super::memory::fallback_memory_devices_in;
use super::network::{parse_qcom_connect_info, IfaceAddresses, SysfsNetworkFallback};
use super::npu::append_fallback_npus_in;
use super::thermal::{cpu_temperature_c_in, gpu_temperature_c_in, memory_temperature_milli_k_in};
use crate::util::MK_TO_0_C;

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "magpie-container-compat-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, content).unwrap();
    }

    fn write_bytes(&self, rel: &str, bytes: &[u8]) {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, bytes).unwrap();
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn thermal_reads_cpu_gpu_and_ddr_and_ignores_invalid_zones() {
    let tree = TempTree::new("thermal");
    tree.write("thermal_zone1/type", "cpu-0-0-0\n");
    tree.write("thermal_zone1/temp", "32800\n");
    tree.write("thermal_zone9/type", "cpu-0-4-0\n");
    tree.write("thermal_zone9/temp", "35600\n");
    tree.write("thermal_zone23/type", "gpuss-0\n");
    tree.write("thermal_zone23/temp", "31200\n");
    tree.write("thermal_zone28/type", "gpuss-5\n");
    tree.write("thermal_zone28/temp", "33400\n");
    tree.write("thermal_zone46/type", "ddr\n");
    tree.write("thermal_zone46/temp", "32000\n");
    // Bogus / non-temp zones that must be ignored
    tree.write("thermal_zone47/type", "vbat\n");
    tree.write("thermal_zone47/temp", "4211\n");
    tree.write("thermal_zone55/type", "cpu-invalid\n");
    tree.write("thermal_zone55/temp", "-40960\n");

    assert_eq!(cpu_temperature_c_in(tree.path()), Some(35.6));
    assert_eq!(gpu_temperature_c_in(tree.path()), Some(33.4));
    assert_eq!(
        memory_temperature_milli_k_in(tree.path()),
        Some((32_000 + MK_TO_0_C) as u32)
    );
}

#[test]
fn cpu_resolves_snapdragon_8_elite_and_oryon_and_preserves_desktop_names() {
    let tree = TempTree::new("cpu");
    tree.write("soc0/family", "Snapdragon\n");
    tree.write("soc0/chip_id", "SM8750P\n");
    tree.write("soc0/machine", "SUNP\n");
    tree.write(
        "cpuinfo",
        "processor\t: 0\nCPU implementer\t: 0x51\nCPU part\t: 0x001\n",
    );
    tree.write("dt_model", "Qualcomm Technologies, Inc. Sun MTP\0");

    // Upstream already returned a real desktop CPU brand -> do not override
    assert_eq!(
        resolve_name_in(
            "AMD Ryzen 9 7950X 16-Core Processor",
            &tree.path().join("soc0"),
            &tree.path().join("cpuinfo"),
            &tree.path().join("dt_model"),
        ),
        None
    );

    // Upstream returned empty or unresolved hex ARM part -> resolve via soc0 + cpuinfo
    let resolved = resolve_name_in(
        "Qualcomm 0x001",
        &tree.path().join("soc0"),
        &tree.path().join("cpuinfo"),
        &tree.path().join("dt_model"),
    );
    assert_eq!(
        resolved.as_deref(),
        Some("Qualcomm Snapdragon 8 Elite (SM8750P, Oryon)")
    );
}

#[test]
fn cpu_base_freq_reads_highest_policy_max_freq() {
    let tree = TempTree::new("cpufreq");
    tree.write("policy0/cpuinfo_max_freq", "3532800\n");
    tree.write("policy6/cpuinfo_max_freq", "4089600\n");

    assert_eq!(base_freq_khz_in(tree.path()), Some(4_089_600));
}

#[test]
fn kgsl_gpu_discovers_adreno_830_and_refreshes_metrics() {
    let tree = TempTree::new("kgsl");
    let backing = tree.path().join("devices/3d00000.qcom,kgsl-3d0");
    std::fs::create_dir_all(&backing).unwrap();

    tree.write("kgsl/kgsl-3d0/gpu_model", "Adreno830v2\n");
    tree.write("kgsl/kgsl-3d0/clock_mhz", "222\n");
    tree.write("kgsl/kgsl-3d0/max_clock_mhz", "1100\n");
    tree.write("kgsl/kgsl-3d0/gpu_busy_percentage", "17 %\n");
    tree.write("kgsl/kgsl-3d0/gpubusy", "0 0\n");
    tree.write("kgsl/kgsl-3d0/temp", "32800\n");
    symlink(&backing, tree.path().join("kgsl/kgsl-3d0/device")).unwrap();

    let mut gpus = HashMap::new();
    let vk_ver = ApiVersion {
        major: 1,
        minor: 4,
        patch: Some(368),
    };
    let gl_ver = ApiVersion {
        major: 4,
        minor: 6,
        patch: None,
    };

    let mut backend = KgslGpuBackend::discover_in(
        &tree.path().join("kgsl"),
        &mut gpus,
        &[((0x5143 << 16) | 0x0001, vk_ver)],
        || Some((OpenGLVariant::OpenGl, gl_ver)),
    );

    assert_eq!(gpus.len(), 1);
    let gpu = gpus.get("3d00000.qcom,kgsl-3d0").unwrap();
    assert_eq!(gpu.device_name.as_deref(), Some("Qualcomm Adreno 830"));
    assert_eq!(gpu.vendor_id, 0x5143);
    assert_eq!(gpu.device_id, 0x0001);
    assert_eq!(gpu.clock_speed_mhz, Some(222));
    assert_eq!(gpu.max_clock_speed_mhz, Some(1100));
    assert_eq!(gpu.utilization_percent, Some(17.0));
    assert_eq!(gpu.temperature_c, Some(32.8));
    assert_eq!(gpu.vulkan_version, Some(vk_ver));
    assert_eq!(gpu.opengl_version, Some(gl_ver));
    assert_eq!(gpu.opengl_variant, Some(OpenGLVariant::OpenGl as i32));

    // Update dynamic values and verify fractional utilization rounds to integer percent
    tree.write("kgsl/kgsl-3d0/clock_mhz", "900\n");
    tree.write("kgsl/kgsl-3d0/gpubusy", "12751 100000\n");
    backend.refresh_with_thermal(&mut gpus, &tree.path().join("thermal"));

    let gpu = gpus.get("3d00000.qcom,kgsl-3d0").unwrap();
    assert_eq!(gpu.clock_speed_mhz, Some(900));
    assert_eq!(gpu.utilization_percent, Some(13.0));
    assert_eq!(format_adreno_model("Adreno830v2"), "Qualcomm Adreno 830");
}

#[test]
fn kgsl_skips_when_qualcomm_gpu_already_discovered() {
    let tree = TempTree::new("kgsl-skip");
    tree.write("kgsl/kgsl-3d0/gpu_model", "Adreno830v2\n");

    let mut gpus = HashMap::new();
    gpus.insert(
        "existing".to_owned(),
        Gpu {
            id: "existing".to_owned(),
            vendor_id: 0x5143,
            device_name: Some("Adreno 830".to_owned()),
            ..Default::default()
        },
    );

    let _backend = KgslGpuBackend::discover_in(&tree.path().join("kgsl"), &mut gpus, &[], || None);
    assert_eq!(gpus.len(), 1);
}

#[test]
fn disk_fallback_detects_ufs_and_container_loop_root_and_filters_boot_luns() {
    let tree = TempTree::new("disks");
    // Main UFS disk sda (474 GiB)
    tree.write("block/sda/size", "993574912\n");
    tree.write("block/sda/queue/rotational", "0\n");
    tree.write("block/sda/queue/logical_block_size", "4096\n");
    tree.write("block/sda/removable", "0\n");
    tree.write("block/sda/device/vendor", "SAMSUNG \n");
    tree.write("block/sda/device/model", "KLUFG4NHHB-F0G1 \n");
    tree.write("block/sda/device/wwid", "eui.53414d53554e4700\n");
    tree.write("block/sda/sda1/size", "1000000\n");
    tree.write(
        "block/sda/stat",
        "100 0 2000 50 200 0 4000 80 0 90 130 0 0 0 0 0 0\n",
    );

    // Tiny 8 MiB unmounted boot LUN sdb -> should be filtered out
    tree.write("block/sdb/size", "16384\n");
    tree.write("block/sdb/queue/rotational", "0\n");

    // Tiny 12 MiB partitioned firmware LUN sdd -> should also be filtered out
    tree.write("block/sdd/size", "24576\n");
    tree.write("block/sdd/queue/rotational", "0\n");
    tree.write("block/sdd/sdd1/size", "4096\n");
    tree.write("block/sdd/sdd2/size", "4096\n");

    // Loop57 backing container root `/` (40 GiB) -> should be included as system disk
    tree.write("block/loop57/size", "83886080\n");
    tree.write("block/loop57/queue/rotational", "0\n");
    tree.write(
        "block/loop57/loop/backing_file",
        "/data/local/Droidspaces/Containers/Ubuntu26/rootfs.img\n",
    );
    tree.write(
        "block/loop57/stat",
        "10 0 100 5 20 0 200 10 0 15 15 0 0 0 0 0 0\n",
    );

    // Unrelated loop0 -> must remain ignored
    tree.write("block/loop0/size", "111648\n");

    tree.write(
        "mounts",
        "/dev/block/loop57 / ext4 rw,noatime 0 0\nproc /proc proc rw 0 0\n",
    );

    let mut fallback = SysfsDiskFallback::default();
    let mut disks: Vec<Disk> = Vec::new();
    fallback.refresh_in(
        &mut disks,
        &tree.path().join("block"),
        &tree.path().join("mounts"),
        false,
    );

    let ids: Vec<&str> = disks.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, vec!["loop57", "sda"]);

    let root_disk = disks.iter().find(|d| d.id == "loop57").unwrap();
    assert!(root_disk.is_system);
    assert_eq!(
        root_disk.model.as_deref(),
        Some("Container Root (rootfs.img)")
    );
    assert_eq!(root_disk.capacity_bytes, 83_886_080 * 512);
    assert_eq!(root_disk.kind, Some(DiskKind::Ssd as i32));
    assert!(root_disk
        .partitions
        .values()
        .any(|p| p.mountpoints == vec!["/"]));

    let sda = disks.iter().find(|d| d.id == "sda").unwrap();
    assert!(!sda.is_system);
    assert_eq!(sda.model.as_deref(), Some("SAMSUNG KLUFG4NHHB-F0G1"));
    assert_eq!(sda.sector_size, 4096);
    assert_eq!(sda.world_wide_name.as_deref(), Some("eui.53414d53554e4700"));
    assert_eq!(sda.rx_bytes_total, 2000 * 512);
    assert_eq!(sda.tx_bytes_total, 4000 * 512);
}

#[test]
fn network_fallback_parses_wlan0_connect_info_and_skips_virtual_noise() {
    let tree = TempTree::new("network");
    tree.write("net/wlan0/operstate", "up\n");
    tree.write("net/wlan0/carrier", "1\n");
    tree.write("net/wlan0/address", "de:37:d7:a1:84:b2\n");
    tree.write("net/wlan0/statistics/rx_bytes", "4204252162\n");
    tree.write("net/wlan0/statistics/tx_bytes", "126497277\n");
    std::fs::create_dir_all(tree.path().join("net/wlan0/wireless")).unwrap();
    tree.write(
        "net/wlan0/device/uevent",
        "DRIVER=cnss_pci\nPCI_ID=17CB:110E\n",
    );
    tree.write(
        "net/wlan0/connect_info",
        "Hardware Version: PEACH_V2\nssid: OnePlus Ace3\nfreq: 5805\nsignal: -29dBm\ntx_bit_rate: 12009\nrx_bit_rate: 12967\n",
    );

    // Down auxiliary p2p0 with zero traffic -> should be skipped
    tree.write("net/p2p0/operstate", "down\n");
    tree.write("net/p2p0/address", "0e:bd:75:73:29:0d\n");
    tree.write("net/p2p0/device/uevent", "DRIVER=cnss_pci\n");

    // Idle virtual dummy0 -> should be skipped
    tree.write("net/dummy0/operstate", "unknown\n");
    tree.write("net/dummy0/address", "2e:e2:2f:a8:60:b0\n");

    let mut addresses = HashMap::new();
    addresses.insert(
        "wlan0".to_owned(),
        IfaceAddresses {
            ipv4: Some("192.168.1.10".to_owned()),
            ipv6: Some("2409:8938::1".to_owned()),
            has_global_ip: true,
        },
    );

    let mut fallback = SysfsNetworkFallback::default();
    let mut connections = HashMap::new();
    fallback.refresh_in(
        &mut connections,
        &tree.path().join("net"),
        &tree.path().join("wireless"),
        &addresses,
    );

    assert_eq!(connections.len(), 1);
    let wlan = connections.get("wlan0").unwrap();
    assert_eq!(wlan.kind, ConnectionKind::Wireless as i32);
    assert_eq!(wlan.state, ConnectionState::Connected as i32);
    assert_eq!(wlan.hw_address, "DE:37:D7:A1:84:B2");
    assert_eq!(
        wlan.device_name.as_deref(),
        Some("Qualcomm FastConnect 7900 Wi-Fi 7")
    );
    assert_eq!(wlan.ipv4_address.as_deref(), Some("192.168.1.10"));
    assert_eq!(wlan.ipv6_address.as_deref(), Some("2409:8938::1"));
    assert_eq!(wlan.max_speed_bytes_ps, Some((1_296_700 * 1_000) / 8));

    let wc = wlan.wireless_connection.as_ref().unwrap();
    assert_eq!(wc.ssid.as_deref(), Some("OnePlus Ace3"));
    assert_eq!(wc.frequency_mhz, Some(5805));
    assert_eq!(wc.signal_strength_percent, Some(100));
    assert_eq!(wc.bitrate_kbps, Some(1_296_700));

    let (parsed, hw) = parse_qcom_connect_info("signal: -70dBm\n");
    assert_eq!(parsed.signal_strength_percent, Some(50));
    assert_eq!(hw, None);
}

#[test]
fn battery_normalizer_fixes_oplus_mah_and_ma_unit_quirks() {
    let tree = TempTree::new("battery");
    tree.write("battery/type", "Battery\n");
    tree.write("battery/technology", "Li-ion\n");
    tree.write("battery/voltage_now", "4221000\n");
    tree.write("battery/charge_full", "12140000\n");
    tree.write("battery/charge_full_design", "12140000\n");
    tree.write("battery/current_now", "909\n");
    tree.write("battery/power_now", "0\n");
    tree.write("battery/temp", "257\n");

    let mut bat = Battery {
        name: "battery".to_owned(),
        percentage: 0.89,
        state: Some(1),   // Charging
        energy: Some(20), // Broken 0.02 Wh from UPower
        energy_full: Some(51291),
        energy_full_design: Some(51291),
        power: Some(0.0014), // Broken 1.4 mW from UPower
        voltage: Some(4.221),
        ..Default::default()
    };

    normalize_battery_in(&mut bat, tree.path());

    assert_eq!(bat.power_supply, Some(true));
    assert_eq!(bat.technology, Some(1)); // Li-ion
    assert_eq!(bat.energy, Some((51291.0_f32 * 0.89).round() as u32));
    assert!((bat.power.unwrap() - (0.909 * 4.221)).abs() < 0.01);
    assert_eq!(bat.temp, Some(25.7));
}

#[test]
fn npu_fallback_detects_qualcomm_cdsp_remoteproc() {
    let tree = TempTree::new("npu");
    tree.write("remoteproc/remoteproc0/name", "3000000.remoteproc-adsp\n");
    tree.write("remoteproc/remoteproc0/state", "running\n");
    tree.write("remoteproc/remoteproc1/name", "32300000.remoteproc-cdsp\n");
    tree.write("remoteproc/remoteproc1/state", "running\n");
    tree.write("misc/fastrpc-cdsp/dev", "10:123\n");
    tree.write("soc0/chip_id", "SM8750P\n");

    let mut npus: Vec<Npu> = Vec::new();
    append_fallback_npus_in(
        &mut npus,
        &tree.path().join("remoteproc"),
        &tree.path().join("misc"),
        &tree.path().join("soc0/chip_id"),
    );

    assert_eq!(npus.len(), 1);
    let npu = &npus[0];
    assert_eq!(npu.id, "32300000.remoteproc-cdsp");
    assert_eq!(npu.driver, "qcom-fastrpc");
    assert_eq!(
        npu.device_name.as_deref(),
        Some("Qualcomm Hexagon NPU (SM8750P)")
    );
    assert_eq!(npu.power_state(), NpuPowerState::Active);
}

#[test]
fn memory_fallback_reads_qcom_bus_dcvs_and_dt_lpddr5x() {
    let tree = TempTree::new("mem-devices");
    tree.write("bus_dcvs/DDR/hw_max_freq", "4761000\n");
    tree.write_bytes("dt/memory/ddr_device_type", &8u32.to_be_bytes());
    tree.write("meminfo", "MemTotal:       9437184 kB\nMemFree: 1000 kB\n");

    let mut devices: Vec<MemoryDevice> = Vec::new();
    let max_devices = fallback_memory_devices_in(
        &mut devices,
        &tree.path().join("bus_dcvs/DDR"),
        &tree.path().join("devfreq"),
        &tree.path().join("dt"),
        &tree.path().join("meminfo"),
    );

    assert_eq!(max_devices, 1);
    assert_eq!(devices.len(), 1);
    let dev = &devices[0];
    assert_eq!(dev.speed, 9522);
    assert_eq!(dev.ram_type, "LPDDR5X");
    assert_eq!(dev.form_factor, "Row of Chips");
    assert_eq!(dev.locator, "SoC On-Board");
    assert_eq!(dev.size, 9_437_184 * 1024);

    // Without any DDR hardware metadata (e.g. generic DMI-less container), do not fabricate devices
    let empty_tree = TempTree::new("mem-empty");
    empty_tree.write("meminfo", "MemTotal:       9437184 kB\n");
    let mut empty_devices = Vec::new();
    let empty_max = fallback_memory_devices_in(
        &mut empty_devices,
        &empty_tree.path().join("bus_dcvs/DDR"),
        &empty_tree.path().join("devfreq"),
        &empty_tree.path().join("dt"),
        &empty_tree.path().join("meminfo"),
    );
    assert_eq!(empty_max, 0);
    assert!(empty_devices.is_empty());
}

#[test]
fn cpu_cache_fallback_parses_device_tree_and_falls_back_to_sm8750_topology() {
    // Tier 1: Device Tree with shared L2 phandle (2 cores sharing one 1 MiB L2 + 64K/64K L1 each)
    let dt_tree = TempTree::new("cache-dt");
    dt_tree.write_bytes("dt/cpus/cpu@0/i-cache-size", &(64u32 * 1024).to_be_bytes());
    dt_tree.write_bytes("dt/cpus/cpu@0/d-cache-size", &(64u32 * 1024).to_be_bytes());
    dt_tree.write_bytes("dt/cpus/cpu@0/next-level-cache", &0x42u32.to_be_bytes());
    dt_tree.write_bytes("dt/cpus/cpu@1/i-cache-size", &(64u32 * 1024).to_be_bytes());
    dt_tree.write_bytes("dt/cpus/cpu@1/d-cache-size", &(64u32 * 1024).to_be_bytes());
    dt_tree.write_bytes("dt/cpus/cpu@1/next-level-cache", &0x42u32.to_be_bytes());
    dt_tree.write_bytes("dt/cpus/l2-cache0/phandle", &0x42u32.to_be_bytes());
    dt_tree.write_bytes("dt/cpus/l2-cache0/cache-level", &2u32.to_be_bytes());
    dt_tree.write_bytes(
        "dt/cpus/l2-cache0/cache-size",
        &(1024u32 * 1024).to_be_bytes(),
    );

    let dt_caches = fallback_cache_info_in(
        &dt_tree.path().join("dt/cpus"),
        &dt_tree.path().join("soc0"),
        &dt_tree.path().join("sys_cpu"),
    );
    assert_eq!(dt_caches[1], Some(256 * 1024));
    assert_eq!(dt_caches[2], Some(1024 * 1024));
    assert_eq!(dt_caches[3], None);

    // Tier 2: SM8750P where DT has no cache-size -> resolve from soc0 + L2 shared_cpu_list
    let soc_tree = TempTree::new("cache-sm8750");
    soc_tree.write("soc0/chip_id", "SM8750P\n");
    for cpu in 0..6 {
        soc_tree.write(&format!("sys_cpu/cpu{cpu}/cache/index2/level"), "2\n");
        soc_tree.write(
            &format!("sys_cpu/cpu{cpu}/cache/index2/shared_cpu_list"),
            "0-5\n",
        );
    }
    for cpu in 6..8 {
        soc_tree.write(&format!("sys_cpu/cpu{cpu}/cache/index2/level"), "2\n");
        soc_tree.write(
            &format!("sys_cpu/cpu{cpu}/cache/index2/shared_cpu_list"),
            "6-7\n",
        );
    }

    let soc_caches = fallback_cache_info_in(
        &soc_tree.path().join("dt/cpus"),
        &soc_tree.path().join("soc0"),
        &soc_tree.path().join("sys_cpu"),
    );
    assert_eq!(soc_caches[1], Some(1344 * 1024)); // 1.31 MiB
    assert_eq!(soc_caches[2], Some(24 * 1024 * 1024)); // 24 MiB
    assert_eq!(soc_caches[3], None); // No CPU L3
}
