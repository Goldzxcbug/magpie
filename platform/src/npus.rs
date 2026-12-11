/* src/npus.rs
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

use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use rayon::ThreadPool;

pub type Npu = types::npus::Npu;
pub type NpuPowerState = types::npus::PowerState;

pub type NpuList = types::npus::npus_response::NpuList;
pub type NpusResponseKind = types::npus::npus_response::Response;
pub type NpusRequest = types::npus::NpusRequest;
pub type NpusResponse = types::npus::NpusResponse;
pub type NpusResponseError = types::npus::NpusResponseError;

pub trait NpuCache {
    fn new() -> Self
    where
        Self: Sized;
    fn refresh(&mut self);
    fn cached_entries(&self) -> &[Npu];
}

pub struct NpusHandler<NC>
where
    NC: NpuCache,
{
    pub(crate) npus: Mutex<NC>,
    pub(crate) local_cache: Mutex<Vec<Npu>>,
    refreshing: AtomicBool,
}

impl<NC> Default for NpusHandler<NC>
where
    NC: NpuCache + Send,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<NC> NpusHandler<NC>
where
    NC: NpuCache + Send,
{
    pub fn new() -> Self {
        Self {
            npus: Mutex::new(NC::new()),
            local_cache: Mutex::new(Vec::new()),
            refreshing: AtomicBool::new(false),
        }
    }

    pub fn refresh(&self) {
        let mut npus = self.npus.lock();
        npus.refresh();
        *self.local_cache.lock() = npus.cached_entries().to_vec();
    }

    pub fn refresh_async(&'static self, thread_pool: &ThreadPool) {
        if self.refreshing.fetch_or(true, Ordering::AcqRel) {
            return;
        }

        thread_pool.spawn(move || {
            let start = std::time::Instant::now();

            self.refresh();
            self.refreshing.store(false, Ordering::Release);

            log::debug!("PERF: Refreshed NPU information in {:?}", start.elapsed());
        });
    }
}
