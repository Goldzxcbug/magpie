/* src/network/device_name.rs
 *
 * Copyright 2025 Mission Center Developers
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
use std::path::Path;

use rusqlite::{OpenFlags, OptionalExtension};

use crate::hardware_db;

pub fn device_name(device_name_cache: &mut HashMap<String, String>, udi: &str) -> Option<String> {
    if let Some(device_name) = device_name_cache.get(udi) {
        return Some(device_name.clone());
    }

    let hardware_db = hardware_db();

    let conn = match rusqlite::Connection::open_with_flags(
        hardware_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("Failed to open hardware database: {e}");
            return None;
        }
    };

    let model_name = device_model_name(&conn, modaliases(udi))?;
    device_name_cache.insert(udi.to_owned(), model_name.clone());
    Some(model_name)
}

fn modaliases(udi: &str) -> impl Iterator<Item = String> + '_ {
    Path::new(udi)
        .ancestors()
        .take(4)
        .filter_map(|path| std::fs::read_to_string(path.join("modalias")).ok())
}

fn device_model_name(
    conn: &rusqlite::Connection,
    modaliases: impl IntoIterator<Item = String>,
) -> Option<String> {
    for modalias in modaliases {
        let modalias = modalias.trim();
        let model_name = model_name(conn, modalias);
        if model_name.is_some() || modalias.starts_with("pci:") || modalias.starts_with("usb:") {
            return model_name;
        }
    }

    None
}

fn model_name(conn: &rusqlite::Connection, modalias: &str) -> Option<String> {
    let mut stmt = match conn.prepare("SELECT value FROM models WHERE key = ?1") {
        Ok(s) => s,
        Err(e) => {
            log::warn!("Failed to find model: Prepare query failed: {e}");
            return None;
        }
    };

    for len in (1..=modalias.len()).rev() {
        let Some(key) = modalias.get(..len) else {
            continue;
        };

        match stmt
            .query_row([key], |row| row.get::<usize, String>(0))
            .optional()
        {
            Ok(Some(model_name)) => return Some(model_name),
            Ok(None) => {}
            Err(e) => {
                log::warn!("Failed to find model: Query failed: {e}");
                return None;
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE models (key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO models VALUES
                 ('pci:v00008086d000002F0', 'device'),
                 ('pci:v00008086d000002F0sv00008086sd00000034', 'sub34'),
                 ('pci:v00008086d000002F0sv00008086sd00000070', 'sub70'),
                 ('pci:v00008086d000002F0sv00008086sd00000074', 'sub74'),
                 ('pci:v00008086d0000F1A8', 'ssd'),
                 ('pci:v00008086d00007A38', 'root port'),
                 ('pci:v00001AF4d00001000', 'virtio-net'),
                 ('usb:v0BDApB812', 'rtl');",
        )
        .unwrap();
        conn
    }

    fn lookup(modalias: &str) -> Option<String> {
        model_name(&test_db(), modalias)
    }

    fn lookup_device(modaliases: &[&str]) -> Option<String> {
        device_model_name(&test_db(), modaliases.iter().map(|m| m.to_string()))
    }

    #[test]
    fn matches_exact_subsystem() {
        assert_eq!(
            lookup("pci:v00008086d000002F0sv00008086sd00000074bc02sc80i00").as_deref(),
            Some("sub74")
        );
    }

    #[test]
    fn matches_key_of_full_length() {
        assert_eq!(
            lookup("pci:v00008086d000002F0sv00008086sd00000074").as_deref(),
            Some("sub74")
        );
    }

    #[test]
    fn falls_back_to_device_for_unknown_subsystem() {
        assert_eq!(
            lookup("pci:v00008086d000002F0sv00001234sd00005678bc02sc80i00").as_deref(),
            Some("device")
        );
    }

    #[test]
    fn rejects_unknown_device() {
        assert_eq!(
            lookup("pci:v00008086d0000FFFEsv00008086sd00000000bc02sc80i00"),
            None
        );
    }

    #[test]
    fn matches_usb_device() {
        assert_eq!(
            lookup("usb:v0BDApB812d0210dc00dsc00dp00icFFiscFFipFFin00").as_deref(),
            Some("rtl")
        );
    }

    #[test]
    fn rejects_unrelated_bus() {
        assert_eq!(lookup("virtio:d00000001v00001AF4"), None);
    }

    #[test]
    fn ignores_non_bus_devices() {
        assert_eq!(
            lookup_device(&[
                "virtio:d00000001v00001AF4\n",
                "pci:v00001AF4d00001000sv00001AF4sd00000001bc02sc00i00\n",
            ])
            .as_deref(),
            Some("virtio-net")
        );
    }

    #[test]
    fn stops_at_unknown_bus_device() {
        assert_eq!(
            lookup_device(&[
                "pci:v00008086d0000FFF0sv00008086sd00000000bc02sc80i00",
                "pci:v00008086d00007A38sv00000000sd00000000bc06sc04i00",
            ]),
            None
        );
    }
}
