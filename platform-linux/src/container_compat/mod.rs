/* src/container_compat/mod.rs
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

//! Decoupled hardware-detection fallbacks for Linux containers and mobile/ARM SoCs
//! (e.g. Android/Droidspaces environments without udev, NetworkManager, hwmon, or DRM 3D nodes).
//!
//! Every submodule here is strictly additive/fallback-only: on standard desktop Linux
//! where upstream detection succeeds, these fallbacks remain inactive.

pub mod battery;
pub mod cpu;
pub mod disks;
pub mod gpu;
pub mod memory;
pub mod network;
pub mod npu;
pub mod thermal;

#[cfg(test)]
mod tests;
