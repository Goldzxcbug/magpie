/* build.rs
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

extern crate prost_build;

fn main() {
    prost_build::Config::new()
        .enum_attribute(".", "#[derive(strum::EnumIter)]")
        .type_attribute(
            ".",
            "#[derive(serde::Serialize, serde::Deserialize)] #[serde(rename_all = \"snake_case\")]",
        )
        .compile_fds(
            protox::compile(
                [
                    "src/about.proto",
                    "src/apps.proto",
                    "src/battery.proto",
                    "src/common.proto",
                    "src/cpu.proto",
                    "src/gpus.proto",
                    "src/ipc.proto",
                    "src/memory.proto",
                    "src/network.proto",
                    "src/npus.proto",
                    "src/processes.proto",
                    "src/services.proto",
                    "src/setup_script.proto",
                ],
                ["src/"],
            )
            .expect("Failed to compile protos"),
        )
        .unwrap();
}
