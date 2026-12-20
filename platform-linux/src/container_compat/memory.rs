/* src/container_compat/memory.rs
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

use super::thermal;

/// Fallback DDR/RAM temperature in milliKelvin from `/sys/class/thermal` when
/// `/sys/class/hwmon` has no `jc42`/`spd5118` DIMM sensors.
pub fn temperature_milli_k() -> Option<u32> {
    thermal::memory_temperature_milli_k()
}
