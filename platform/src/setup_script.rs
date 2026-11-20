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

use std::thread::JoinHandle;

use parking_lot::Mutex;

pub type ScriptRequest = types::setup_script::ScriptRequest;
pub type ScriptResponse = types::setup_script::ScriptResponse;
pub type ScriptName = types::setup_script::ScriptName;

pub type ScriptRequestKind = types::setup_script::script_request::Request;
pub type ScriptResponseKind = types::setup_script::script_response::Response;

#[derive(Debug, PartialEq, Eq)]
pub enum RunResult {
    Ok,
    WithWarnings(String),
    Err(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum RunStatus {
    Idle,
    Running,
    Finished(RunResult),
}

pub trait SetupScript {
    fn new() -> Self
    where
        Self: Sized;

    fn prepare(&self) -> Result<ScriptName, String>;
    /// Blocks until the script finishes.
    fn run(&self, revert: bool) -> RunResult;
    fn open(&self) -> Result<(), String>;
}

pub struct SetupScriptHandler<SS>
where
    SS: SetupScript,
{
    pub(crate) script: SS,
    run: Mutex<Option<JoinHandle<RunResult>>>,
}

impl<SS> Default for SetupScriptHandler<SS>
where
    SS: SetupScript + Send + Sync,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<SS> SetupScriptHandler<SS>
where
    SS: SetupScript + Send + Sync,
{
    pub fn new() -> Self {
        Self {
            script: SS::new(),
            run: Mutex::new(None),
        }
    }

    pub fn start(&'static self, revert: bool) -> Result<(), String> {
        let mut run = self.run.lock();
        if run.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return Err("The setup script is already running".to_owned());
        }

        // Run the script on a worker thread so Magpie isn't blocked while the user enters
        // their password
        let handle = std::thread::Builder::new()
            .name("setup-script".to_owned())
            .spawn(move || self.script.run(revert))
            .map_err(|e| format!("Failed to start the setup script: {e}"))?;
        *run = Some(handle);

        Ok(())
    }

    pub fn status(&self) -> RunStatus {
        let mut run = self.run.lock();
        match run.take() {
            None => RunStatus::Idle,
            Some(handle) if !handle.is_finished() => {
                *run = Some(handle);
                RunStatus::Running
            }
            Some(handle) => {
                RunStatus::Finished(handle.join().unwrap_or_else(|_| {
                    RunResult::Err("The setup script runner crashed".to_owned())
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Condvar;
    use std::time::{Duration, Instant};

    use super::*;

    struct FakeScript {
        released: std::sync::Mutex<bool>,
        release: Condvar,
    }

    impl FakeScript {
        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.release.notify_all();
        }
    }

    impl SetupScript for FakeScript {
        fn new() -> Self {
            Self {
                released: std::sync::Mutex::new(false),
                release: Condvar::new(),
            }
        }

        fn prepare(&self) -> Result<ScriptName, String> {
            Err("unused".to_owned())
        }

        fn run(&self, revert: bool) -> RunResult {
            let released = self.released.lock().unwrap();
            let _released = self.release.wait_while(released, |r| !*r).unwrap();
            if revert {
                RunResult::WithWarnings("reverted".to_owned())
            } else {
                RunResult::Ok
            }
        }

        fn open(&self) -> Result<(), String> {
            Err("unused".to_owned())
        }
    }

    struct PanickingScript;

    impl SetupScript for PanickingScript {
        fn new() -> Self {
            Self
        }

        fn prepare(&self) -> Result<ScriptName, String> {
            Err("unused".to_owned())
        }

        fn run(&self, _: bool) -> RunResult {
            panic!("fake script failure");
        }

        fn open(&self) -> Result<(), String> {
            Err("unused".to_owned())
        }
    }

    fn leaked<SS: SetupScript + Send + Sync>() -> &'static SetupScriptHandler<SS> {
        Box::leak(Box::new(SetupScriptHandler::new()))
    }

    fn wait_until_finished<SS: SetupScript + Send + Sync>(
        handler: &SetupScriptHandler<SS>,
    ) -> RunStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match handler.status() {
                RunStatus::Running if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                status => return status,
            }
        }
    }

    #[test]
    fn status_follows_run_lifecycle() {
        let handler = leaked::<FakeScript>();
        assert_eq!(handler.status(), RunStatus::Idle);

        assert_eq!(handler.start(false), Ok(()));
        assert_eq!(handler.status(), RunStatus::Running);
        assert_eq!(
            handler.start(false),
            Err("The setup script is already running".to_owned())
        );
        assert_eq!(handler.status(), RunStatus::Running);

        handler.script.release();
        assert_eq!(
            wait_until_finished(handler),
            RunStatus::Finished(RunResult::Ok)
        );
        assert_eq!(handler.status(), RunStatus::Idle);
    }

    #[test]
    fn start_passes_revert_to_run() {
        let handler = leaked::<FakeScript>();
        handler.script.release();

        assert_eq!(handler.start(true), Ok(()));
        assert_eq!(
            wait_until_finished(handler),
            RunStatus::Finished(RunResult::WithWarnings("reverted".to_owned()))
        );
    }

    #[test]
    fn panicking_run_reports_error() {
        let handler = leaked::<PanickingScript>();

        assert_eq!(handler.start(false), Ok(()));
        assert_eq!(
            wait_until_finished(handler),
            RunStatus::Finished(RunResult::Err("The setup script runner crashed".to_owned()))
        );
    }
}
