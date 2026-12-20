# Container & Mobile SoC Hardware Compatibility (Unofficial Fork)

This repository is an unofficial fork of upstream Magpie
(`https://gitlab.com/mission-center-devs/gng`), modified on 2026-12-20 under the
terms of the **GNU General Public License v3.0 or later (GPL-3.0-or-later)**.

## Modifications

All container and mobile/ARM SoC hardware detection fallbacks are isolated under
`platform-linux/src/container_compat/` and wired into upstream subsystems via
minimal fallback-only hooks so standard desktop Linux behavior is unchanged and
upstream merges remain clean:

- **CPU (`container_compat/cpu.rs`, `thermal.rs`)**: Resolves SoC/ARM names via
  `/sys/devices/soc0` and `/proc/cpuinfo` (including Qualcomm Snapdragon 8 Elite /
  Oryon), reads max policy frequency when `base_frequency` is absent, reads CPU
  temperatures from `/sys/class/thermal/thermal_zone*` when `hwmon` is empty, and
  adds two-tier CPU cache size fallback (Device Tree `i-cache-size`/`d-cache-size`/
  `cache-size` followed by verified SoC+topology specs when sysfs `size` is absent).
- **Memory (`container_compat/memory.rs`)**: Reads DDR/RAM temperature from
  `/sys/class/thermal/thermal_zone*` (`ddr*`/`dram*`) and falls back to kernel
  DDR clock (`bus_dcvs/DDR` / `devfreq`) + Device Tree `ddr_device_type` for
  on-board memory speed, type, form factor, and slot count when DMI is absent.
- **GPU (`container_compat/gpu.rs`)**: Adds Qualcomm KGSL (`/sys/class/kgsl/kgsl-*`)
  detection for Adreno GPUs with live utilization, clock/max clock, temperature,
  Vulkan version matching, and surfaceless/default-display EGL OpenGL probing.
- **Disks (`container_compat/disks.rs`)**: Falls back to `/sys/block` +
  `/proc/mounts` when UDisks2/udev is unavailable, including live I/O statistics,
  physical UFS/SCSI drives, and container rootfs backing `loop` devices mounted on `/`.
- **Network (`container_compat/network.rs`)**: Falls back to `/sys/class/net` +
  `getifaddrs` + Qualcomm `connect_info` / `/proc/net/wireless` when NetworkManager
  is absent, exposing IPv4/IPv6, MAC, link state, live rates, Wi-Fi SSID/frequency/signal/bitrate.
- **Battery (`container_compat/battery.rs`)**: Normalizes Android/mobile kernel
  `power_supply` quirks (`Li-ion` sysfs technology, mAh-vs-uAh `charge_now`,
  mA-vs-uA `current_now`, and `temp`).
- **NPU (`container_compat/npu.rs`)**: Falls back to Qualcomm CDSP/Hexagon NPU
  detection via `/sys/class/remoteproc` when `/sys/class/accel` is empty.
