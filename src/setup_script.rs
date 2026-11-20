/* src/setup_script.rs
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

use std::time::Instant;

use prost::Message;

use magpie_platform::ipc::{Response, ResponseBody};
use magpie_platform::setup_script::{
    RunResult, RunStatus, ScriptRequestKind, ScriptResponse, ScriptResponseKind,
};

use crate::{data_cache, nng};

pub fn handle_request(kind: Option<ScriptRequestKind>) -> nng::Buffer {
    let start = Instant::now();

    let cache = data_cache();

    let response = match kind {
        Some(ScriptRequestKind::GetName(_)) => match cache.setup_script_name() {
            Ok(name) => ScriptResponseKind::Name(name),
            Err(e) => ScriptResponseKind::Error(e),
        },
        Some(ScriptRequestKind::Run(_)) => started(cache.setup_script_start(false)),
        Some(ScriptRequestKind::RunRevert(_)) => started(cache.setup_script_start(true)),
        Some(ScriptRequestKind::GetStatus(_)) => match cache.setup_script_status() {
            RunStatus::Idle => ScriptResponseKind::None(Default::default()),
            RunStatus::Running => ScriptResponseKind::Running(Default::default()),
            RunStatus::Finished(RunResult::Ok) => {
                ScriptResponseKind::RunSuccess(Default::default())
            }
            RunStatus::Finished(RunResult::WithWarnings(warnings)) => {
                ScriptResponseKind::RunWarning(warnings)
            }
            RunStatus::Finished(RunResult::Err(e)) => ScriptResponseKind::Error(e),
        },
        Some(ScriptRequestKind::Open(_)) => match cache.setup_script_open() {
            Ok(()) => ScriptResponseKind::RunSuccess(Default::default()),
            Err(e) => ScriptResponseKind::Error(e),
        },
        None => ScriptResponseKind::Error("Empty Request".to_string()),
    };

    let response = Response {
        body: Some(ResponseBody::Script(ScriptResponse {
            response: Some(response),
        })),
    };

    let mut buffer = nng::Buffer::new(response.encoded_len());
    response.encode_raw(&mut buffer);

    log::debug!(
        "PERF: Setup script request handled in {:?}",
        start.elapsed()
    );

    buffer
}

fn started(result: Result<(), String>) -> ScriptResponseKind {
    match result {
        Ok(()) => ScriptResponseKind::Running(Default::default()),
        Err(e) => ScriptResponseKind::Error(e),
    }
}
