/* src/container_compat/network.rs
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
use std::ffi::CStr;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::Instant;

use magpie_platform::network::{Connection, ConnectionKind, ConnectionState, WirelessConnection};

use crate::hw_db;

const VIRTUAL_NOISE_PREFIXES: &[&str] = &[
    "dummy", "ifb", "tunl", "gre", "gretap", "erspan", "ip_vti", "ip6_vti", "sit", "ip6tnl",
    "ip6gre", "ovnet",
];

const AUX_WIFI_PREFIXES: &[&str] = &["p2p", "wifi-aware", "aware", "nan"];

#[derive(Default, Clone)]
pub(crate) struct IfaceAddresses {
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
    pub has_global_ip: bool,
}

#[derive(Default)]
pub struct SysfsNetworkFallback {
    stats_cache: HashMap<String, (u64, u64, Instant)>,
}

impl SysfsNetworkFallback {
    /// Populates network interfaces from `/sys/class/net` + `getifaddrs` whenever
    /// NetworkManager is unavailable or did not report an active interface.
    pub fn refresh(&mut self, connections: &mut HashMap<String, Connection>) {
        let addresses = query_interface_addresses();
        self.refresh_in(
            connections,
            Path::new("/sys/class/net"),
            Path::new("/proc/net/wireless"),
            &addresses,
        );
    }

    pub(crate) fn refresh_in(
        &mut self,
        connections: &mut HashMap<String, Connection>,
        sys_net: &Path,
        proc_wireless: &Path,
        addresses: &HashMap<String, IfaceAddresses>,
    ) {
        let Ok(entries) = std::fs::read_dir(sys_net) else {
            return;
        };

        let proc_wifi_signals = parse_proc_net_wireless(proc_wireless);
        let mut seen = HashSet::new();

        for entry in entries.filter_map(Result::ok) {
            let if_name = entry.file_name().to_string_lossy().into_owned();
            if if_name == "lo" || if_name.starts_with("lo:") || connections.contains_key(&if_name) {
                continue;
            }

            let if_dir = entry.path();
            let operstate = read_trimmed(&if_dir.join("operstate"))
                .unwrap_or_else(|| "unknown".to_owned())
                .to_ascii_lowercase();
            let carrier = read_u64_file(&if_dir.join("carrier")).unwrap_or(0) == 1;

            let addr_info = addresses.get(&if_name);
            let has_global_ip = addr_info.is_some_and(|a| a.has_global_ip);
            let has_any_ip = addr_info.is_some_and(|a| a.ipv4.is_some() || a.ipv6.is_some());

            let tx_total_bytes = read_u64_file(&if_dir.join("statistics/tx_bytes")).unwrap_or(0);
            let rx_total_bytes = read_u64_file(&if_dir.join("statistics/rx_bytes")).unwrap_or(0);

            let has_hw_device = if_dir.join("device").exists();
            if !should_include_interface(
                &if_name,
                has_hw_device,
                &operstate,
                has_global_ip,
                has_any_ip,
                tx_total_bytes + rx_total_bytes,
            ) {
                continue;
            }

            let kind = detect_connection_kind(&if_dir, &if_name);
            let state = detect_connection_state(&operstate, carrier, has_global_ip);
            let hw_address = read_trimmed(&if_dir.join("address"))
                .map(|a| a.to_ascii_uppercase())
                .unwrap_or_default();

            let (tx_rate_bytes_ps, rx_rate_bytes_ps) =
                self.compute_rates(&if_name, tx_total_bytes, rx_total_bytes);

            let (wireless_connection, connect_info_hw) = if kind == ConnectionKind::Wireless {
                read_wireless_info(&if_dir, &if_name, proc_wifi_signals.get(&if_name).copied())
            } else {
                (None, None)
            };

            let max_speed_bytes_ps = read_u64_file(&if_dir.join("speed"))
                .filter(|&mbps| mbps > 0 && mbps < 10_000_000)
                .map(|mbps| (mbps * 1_000_000) / 8)
                .or_else(|| {
                    wireless_connection
                        .as_ref()
                        .and_then(|w| w.bitrate_kbps)
                        .map(|kbps| (kbps as u64 * 1_000) / 8)
                });

            let device_name = resolve_device_name(&if_dir, connect_info_hw.as_deref());

            let connection = Connection {
                id: if_name.clone(),
                device_name,
                kind: kind as i32,
                wireless_connection,
                hw_address,
                tx_rate_bytes_ps,
                tx_total_bytes,
                rx_rate_bytes_ps,
                rx_total_bytes,
                max_speed_bytes_ps,
                ipv4_address: addr_info.and_then(|a| a.ipv4.clone()),
                ipv6_address: addr_info.and_then(|a| a.ipv6.clone()),
                state: state as i32,
                temperature_milli_k: None,
            };

            connections.insert(if_name.clone(), connection);
            seen.insert(if_name);
        }

        self.stats_cache.retain(|if_name, _| seen.contains(if_name));
    }

    fn compute_rates(&mut self, if_name: &str, tx_bytes: u64, rx_bytes: u64) -> (f32, f32) {
        let now = Instant::now();
        if let Some((prev_tx, prev_rx, prev_ts)) = self.stats_cache.get_mut(if_name) {
            let elapsed = prev_ts.elapsed().as_secs_f32();
            let tx_rate = if elapsed > 0.0 {
                tx_bytes.saturating_sub(*prev_tx) as f32 / elapsed
            } else {
                0.0
            };
            let rx_rate = if elapsed > 0.0 {
                rx_bytes.saturating_sub(*prev_rx) as f32 / elapsed
            } else {
                0.0
            };
            *prev_tx = tx_bytes;
            *prev_rx = rx_bytes;
            *prev_ts = now;
            (tx_rate, rx_rate)
        } else {
            self.stats_cache
                .insert(if_name.to_owned(), (tx_bytes, rx_bytes, now));
            (0.0, 0.0)
        }
    }
}

fn should_include_interface(
    if_name: &str,
    has_hw_device: bool,
    operstate: &str,
    has_global_ip: bool,
    has_any_ip: bool,
    total_bytes: u64,
) -> bool {
    if has_hw_device {
        // Hide idle/down auxiliary Wi-Fi Direct/NAN sub-interfaces (e.g. p2p0, wifi-aware0).
        if AUX_WIFI_PREFIXES.iter().any(|p| if_name.starts_with(p))
            && operstate == "down"
            && !has_any_ip
            && total_bytes == 0
        {
            return false;
        }
        return true;
    }

    // Virtual kernel interfaces: hide default idle tunnel/dummy/ifb interfaces unless active with a global IP.
    if VIRTUAL_NOISE_PREFIXES
        .iter()
        .any(|p| if_name.starts_with(p))
    {
        return operstate == "up" && has_global_ip;
    }

    // Keep other virtual interfaces (VPN tun/wg, bridges, docker, rmnet) when up or configured.
    operstate == "up" || has_global_ip
}

fn detect_connection_kind(if_dir: &Path, if_name: &str) -> ConnectionKind {
    if if_dir.join("wireless").is_dir() || if_dir.join("phy80211").exists() {
        return ConnectionKind::Wireless;
    }
    if if_dir.join("bridge").is_dir() {
        if if_name.starts_with("docker") {
            return ConnectionKind::Docker;
        }
        return ConnectionKind::Bridge;
    }
    if let Some(tun_flags) = read_trimmed(&if_dir.join("tun_flags"))
        .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
    {
        if tun_flags & (libc::IFF_TAP as u64) != 0 {
            return ConnectionKind::Virtual;
        }
        if tun_flags & (libc::IFF_TUN as u64) != 0 {
            return ConnectionKind::Vpn;
        }
    }

    if if_name.starts_with("wl") || if_name.starts_with("mlan") {
        ConnectionKind::Wireless
    } else if if_name.starts_with("rmnet")
        || if_name.starts_with("ww")
        || if_name.starts_with("ccmni")
    {
        ConnectionKind::Wwan
    } else if if_name.starts_with("eth")
        || if_name.starts_with("en")
        || if_name.starts_with("usb")
        || if_name.starts_with("rndis")
    {
        ConnectionKind::Wired
    } else if if_name.starts_with("wg")
        || if_name.starts_with("tun")
        || if_name.starts_with("vpn")
        || if_name.starts_with("tailscale")
    {
        ConnectionKind::Vpn
    } else if if_name.starts_with("docker") {
        ConnectionKind::Docker
    } else if if_name.starts_with("br") || if_name.starts_with("virbr") {
        ConnectionKind::Bridge
    } else if if_name.starts_with("veth") || if_name.starts_with("tap") {
        ConnectionKind::Virtual
    } else if if_name.starts_with("bn") || if_name.starts_with("bt") {
        ConnectionKind::Bluetooth
    } else {
        ConnectionKind::Other
    }
}

fn detect_connection_state(operstate: &str, carrier: bool, has_global_ip: bool) -> ConnectionState {
    match operstate {
        "up" => ConnectionState::Connected,
        "dormant" => ConnectionState::Connecting,
        "down" | "lowerlayerdown" => ConnectionState::Disconnected,
        "notpresent" => ConnectionState::Unavailable,
        _ => {
            if carrier && has_global_ip {
                ConnectionState::Connected
            } else if has_global_ip {
                ConnectionState::Connected
            } else {
                ConnectionState::Disconnected
            }
        }
    }
}

fn resolve_device_name(if_dir: &Path, connect_info_hw: Option<&str>) -> Option<String> {
    let device_link = if_dir.join("device");
    if let Ok(canonical) = std::fs::canonicalize(&device_link) {
        if let Some(name) = hw_db::device_name(&canonical.to_string_lossy()) {
            return Some(name);
        }
    }

    let uevent = std::fs::read_to_string(device_link.join("uevent")).ok();
    let mut pci_id: Option<&str> = None;
    let mut driver: Option<&str> = None;

    if let Some(ref content) = uevent {
        for line in content.lines() {
            if let Some(val) = line.strip_prefix("PCI_ID=") {
                pci_id = Some(val.trim());
            } else if let Some(val) = line.strip_prefix("DRIVER=") {
                driver = Some(val.trim());
            }
        }
    }

    if let Some(id) = pci_id {
        if let Some(known) = known_mobile_pci_device(id) {
            return Some(known.to_owned());
        }
    }

    match (driver, connect_info_hw) {
        (Some(drv), Some(hw)) => Some(format!("{drv} ({hw})")),
        (Some(drv), None) => Some(drv.to_owned()),
        (None, Some(hw)) => Some(hw.to_owned()),
        (None, None) => None,
    }
}

fn known_mobile_pci_device(pci_id: &str) -> Option<&'static str> {
    match pci_id.to_ascii_uppercase().as_str() {
        "17CB:110E" => Some("Qualcomm FastConnect 7900 Wi-Fi 7"),
        "17CB:1107" => Some("Qualcomm FastConnect 7800 Wi-Fi 7"),
        "17CB:1103" => Some("Qualcomm FastConnect 6900 Wi-Fi 6E"),
        "17CB:1101" => Some("Qualcomm FastConnect 6800 Wi-Fi 6"),
        _ => None,
    }
}

fn read_wireless_info(
    if_dir: &Path,
    _if_name: &str,
    proc_signal_pct: Option<u32>,
) -> (Option<WirelessConnection>, Option<String>) {
    // Qualcomm qcacld / cnss_pci drivers expose rich live Wi-Fi telemetry in `connect_info`.
    if let Ok(content) = std::fs::read_to_string(if_dir.join("connect_info")) {
        let (wc, hw) = parse_qcom_connect_info(&content);
        if wc.ssid.is_some()
            || wc.frequency_mhz.is_some()
            || wc.bitrate_kbps.is_some()
            || wc.signal_strength_percent.is_some()
        {
            return (Some(wc), hw);
        }
        return (
            Some(WirelessConnection {
                signal_strength_percent: proc_signal_pct,
                ..Default::default()
            }),
            hw,
        );
    }

    (
        Some(WirelessConnection {
            signal_strength_percent: proc_signal_pct,
            ..Default::default()
        }),
        None,
    )
}

pub(crate) fn parse_qcom_connect_info(content: &str) -> (WirelessConnection, Option<String>) {
    let mut ssid: Option<String> = None;
    let mut frequency_mhz: Option<u32> = None;
    let mut signal_strength_percent: Option<u32> = None;
    let mut tx_rate_100kbps: Option<u32> = None;
    let mut rx_rate_100kbps: Option<u32> = None;
    let mut hw_version: Option<String> = None;

    for line in content.lines() {
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if val.is_empty() {
            continue;
        }

        match key {
            "ssid" => ssid = Some(val.to_owned()),
            "freq" => frequency_mhz = val.parse::<u32>().ok().filter(|&f| f > 0),
            "signal" => {
                let cleaned = val.trim_end_matches("dBm").trim_end_matches("dbm").trim();
                if let Ok(dbm) = cleaned.parse::<i32>() {
                    signal_strength_percent = Some(dbm_to_percent(dbm));
                }
            }
            "tx_bit_rate" => tx_rate_100kbps = val.parse::<u32>().ok(),
            "rx_bit_rate" => rx_rate_100kbps = val.parse::<u32>().ok(),
            "Hardware Version" => hw_version = Some(val.to_owned()),
            _ => {}
        }
    }

    // Qualcomm `tx_bit_rate` / `rx_bit_rate` in `connect_info` are reported in 100 kbps units
    // (e.g. `12009` == 1200.9 Mbps == 1,200,900 kbps).
    let bitrate_kbps = match (tx_rate_100kbps, rx_rate_100kbps) {
        (Some(tx), Some(rx)) => Some(tx.max(rx).saturating_mul(100)),
        (Some(v), None) | (None, Some(v)) => Some(v.saturating_mul(100)),
        (None, None) => None,
    }
    .filter(|&v| v > 0);

    (
        WirelessConnection {
            ssid,
            frequency_mhz,
            bitrate_kbps,
            signal_strength_percent,
        },
        hw_version,
    )
}

fn dbm_to_percent(dbm: i32) -> u32 {
    // Matches NetworkManager's standard dBm -> percentage curve: -100 dBm => 0%, >= -40 dBm => 100%.
    if dbm >= -40 {
        100
    } else if dbm <= -100 {
        0
    } else {
        (((dbm + 100) * 100) / 60).clamp(0, 100) as u32
    }
}

fn parse_proc_net_wireless(path: &Path) -> HashMap<String, u32> {
    let mut map = HashMap::new();
    let Ok(content) = std::fs::read_to_string(path) else {
        return map;
    };

    for line in content.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let _status = fields.next();
        let link = fields.next();
        let level = fields.next();

        let pct = level
            .and_then(|v| v.trim_end_matches('.').parse::<i32>().ok())
            .filter(|&dbm| dbm < 0)
            .map(dbm_to_percent)
            .or_else(|| {
                link.and_then(|v| v.trim_end_matches('.').parse::<u32>().ok())
                    .map(|q| ((q * 100) / 70).min(100))
            });

        if let Some(pct) = pct {
            map.insert(iface.trim().to_owned(), pct);
        }
    }

    map
}

fn query_interface_addresses() -> HashMap<String, IfaceAddresses> {
    struct IfAddrsGuard(*mut libc::ifaddrs);
    impl Drop for IfAddrsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    let mut result: HashMap<String, IfaceAddresses> = HashMap::new();
    let mut raw: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut raw) } != 0 || raw.is_null() {
        return result;
    }
    let _guard = IfAddrsGuard(raw);

    let mut cur = raw;
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;

        if ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
            continue;
        }

        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        let family = unsafe { (*ifa.ifa_addr).sa_family } as i32;

        if family == libc::AF_INET {
            let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            if ip.is_loopback() {
                continue;
            }
            let entry = result.entry(name).or_default();
            if entry.ipv4.is_none() {
                entry.ipv4 = Some(ip.to_string());
            }
            if !ip.is_link_local() {
                entry.has_global_ip = true;
            }
        } else if family == libc::AF_INET6 {
            let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
            if ip.is_loopback() {
                continue;
            }
            let is_link_local = (ip.segments()[0] & 0xffc0) == 0xfe80;
            let entry = result.entry(name).or_default();
            if !is_link_local {
                entry.has_global_ip = true;
                if entry
                    .ipv6
                    .as_deref()
                    .is_none_or(|cur| cur.starts_with("fe80:"))
                {
                    entry.ipv6 = Some(ip.to_string());
                }
            } else if entry.ipv6.is_none() {
                entry.ipv6 = Some(ip.to_string());
            }
        }
    }

    result
}

fn read_trimmed(path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn read_u64_file(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}
