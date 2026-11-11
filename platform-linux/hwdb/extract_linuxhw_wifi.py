#!/usr/bin/env python3

"""Build a hwdb file for Intel Wi-Fi devices, using names that the iwlwifi driver reports.

The PCI device ID of an Intel CNVi adapter names only the chipset part. The driver works out the
product from the hardware and logs it as "Detected <name>". This script requires the lspci and dmesg
reports collected by linux-hardware.org (https://github.com/linuxhw/LsPCI and
https://github.com/linuxhw/Dmesg) to map each PCI device and subsystem ID to a name.
"""

import argparse
import collections
import os
import re
import subprocess
import sys

HEADER_RE = re.compile(
    r"^(?P<slot>(?:[0-9a-f]{4}:)?[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]) .*"
    r"\[(?P<vendor>[0-9a-f]{4}):(?P<device>[0-9a-f]{4})\]"
)
SUBSYSTEM_RE = re.compile(
    r"^\s+Subsystem: .*\[(?P<vendor>[0-9a-f]{4}):(?P<device>[0-9a-f]{4})\]", re.M
)
KERNEL_RE = re.compile(r"Linux version (\d+)\.(\d+)")
DETECTED_RE = re.compile(
    r"iwlwifi (?P<slot>[0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]): Detected (?P<name>[^\r\n]+)"
)
REVISION_RE = re.compile(r",\s*REV=0x[0-9A-Fa-f]+\s*$")

INTEL_VENDOR_ID = "8086"
KILLER_VENDOR_ID = "1a56"


def iwlwifi_devices(lspci_report):
    devices = {}
    for block in lspci_report.split("\n\n"):
        if "Kernel driver in use: iwlwifi" not in block:
            continue

        header = HEADER_RE.match(block.strip())
        subsystem = SUBSYSTEM_RE.search(block)
        if header is None or subsystem is None or header["vendor"] != INTEL_VENDOR_ID:
            continue

        slot = header["slot"]
        if slot.count(":") == 1:
            slot = "0000:" + slot

        devices[slot] = (
            header["vendor"],
            header["device"],
            subsystem["vendor"],
            subsystem["device"],
        )

    return devices


def product_name(detected):
    name = REVISION_RE.sub("", detected).strip()
    if not (name.startswith(("Intel(R)", "Killer"))):
        return None

    return name


def detected_names(dmesg_report):
    names = {}
    for match in DETECTED_RE.finditer(dmesg_report):
        name = product_name(match["name"])
        if name is not None:
            names[match["slot"]] = name

    return names


def display_name(name):
    for old, new in ((" (R)", "®"), ("(R)", "®"), (" (TM)", "™"), ("(TM)", "™")):
        name = name.replace(old, new)

    return name


def hwdb_key(vendor, device, subvendor, subdevice):
    vendor, device, subvendor, subdevice = (
        i.upper() for i in (vendor, device, subvendor, subdevice)
    )
    return f"pci:v0000{vendor}d0000{device}sv0000{subvendor}sd0000{subdevice}"


def git_head(path):
    try:
        return subprocess.run(
            ["git", "-C", path, "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def lspci_reports(lspci_dir):
    for root, dirs, files in os.walk(lspci_dir):
        dirs[:] = [d for d in dirs if d != ".git"]
        for file in files:
            if file not in ("README.md", "LICENSE"):
                yield os.path.join(root, file)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--lspci", required=True, help="checkout of github.com/linuxhw/LsPCI"
    )
    parser.add_argument(
        "--dmesg", required=True, help="checkout of github.com/linuxhw/Dmesg"
    )
    parser.add_argument("-o", "--output", required=True, help="output .hwdb file")
    parser.add_argument(
        "--min-probes",
        type=int,
        default=2,
        help="minimum number of probes per entry (default: 2)",
    )
    args = parser.parse_args()

    stats = collections.Counter()
    # PCI IDs -> kernel version -> name -> number of probes
    observations = collections.defaultdict(
        lambda: collections.defaultdict(collections.Counter)
    )
    # Killer subsystem device ID -> name -> number of probes
    killer_names = collections.defaultdict(collections.Counter)

    for lspci_path in lspci_reports(args.lspci):
        stats["lspci reports"] += 1
        with open(lspci_path, encoding="utf-8", errors="replace") as f:
            lspci_report = f.read()
        if "iwlwifi" not in lspci_report:
            continue

        devices = iwlwifi_devices(lspci_report)
        if not devices:
            continue
        stats["reports with iwlwifi devices"] += 1

        dmesg_path = os.path.join(args.dmesg, os.path.relpath(lspci_path, args.lspci))
        try:
            with open(dmesg_path, encoding="utf-8", errors="replace") as f:
                dmesg_report = f.read()
        except OSError:
            continue
        stats["reports with matching dmesg"] += 1

        kernel = KERNEL_RE.search(dmesg_report)
        if kernel is None:
            continue
        kernel_version = (int(kernel[1]), int(kernel[2]))

        names = detected_names(dmesg_report)
        for slot, ids in devices.items():
            name = names.get(slot)
            if name is None:
                continue

            stats["devices joined"] += 1
            if ids[2] == KILLER_VENDOR_ID:
                # Kernels 5.8 to 6.15 name some Killer cards after the Intel part they are based on.
                if not name.startswith("Killer"):
                    stats["Killer cards with an Intel name"] += 1
                    continue
                killer_names[ids[3]][name] += 1

            observations[ids][kernel_version][name] += 1

    entries = {}
    for ids, by_kernel in observations.items():
        key = hwdb_key(*ids)
        if sum(sum(names.values()) for names in by_kernel.values()) < args.min_probes:
            stats["keys below --min-probes"] += 1
            continue

        if ids[2] == KILLER_VENDOR_ID:
            # Like the driver, name Killer cards by subsystem device alone. The majority across
            # chipsets outvotes kernels that swapped names, such as 5.4 for 1651 and 1652.
            entries[key] = display_name(killer_names[ids[3]].most_common(1)[0][0])
            continue

        newest = max(by_kernel)
        names = by_kernel[newest]
        if len(names) > 1:
            stats["conflicting keys"] += 1
            reports = ", ".join(
                f"{name!r} x{count}" for name, count in names.most_common()
            )
            print(
                f"conflict: {key} on {newest[0]}.{newest[1]}: {reports}",
                file=sys.stderr,
            )
            continue

        entries[key] = display_name(next(iter(names)))

    with open(args.output, "w", encoding="utf-8") as f:
        f.write(
            "# Intel Wi-Fi product names as reported by the iwlwifi driver\n"
            "#\n"
            "# Generated by extract_linuxhw_wifi.py from linux-hardware.org probe data:\n"
            f"#   https://github.com/linuxhw/LsPCI (commit {git_head(args.lspci)})\n"
            f"#   https://github.com/linuxhw/Dmesg (commit {git_head(args.dmesg)})\n"
            "# The data is licensed under CC BY 4.0: https://creativecommons.org/licenses/by/4.0/\n"
        )
        for key in sorted(entries):
            f.write(f"\n{key}*\n ID_MODEL_FROM_DATABASE={entries[key]}\n")

    stats["keys written"] = len(entries)
    for name, count in stats.items():
        print(f"{name}: {count}", file=sys.stderr)


if __name__ == "__main__":
    main()
