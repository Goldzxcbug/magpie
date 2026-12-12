/* src/processes/manager.rs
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

use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};

use libc::c_int;

use crate::util::ELEVATION_COMMAND;

pub struct ProcessManager {
    elevated_signals: Sender<(Vec<u32>, c_int)>,
}

impl magpie_platform::processes::ProcessManager for ProcessManager {
    fn new() -> Self
    where
        Self: Sized,
    {
        let (elevated_signals, receiver) = mpsc::channel();

        if let Err(error) = std::thread::Builder::new()
            .name("elevated-signals".to_owned())
            .spawn(move || Self::run_elevated_signals(receiver))
        {
            log::error!("Failed to spawn elevated signal thread: {error}");
        }

        Self { elevated_signals }
    }

    fn terminate_processes(&self, pids: Vec<u32>) {
        self.send_signal(pids, libc::SIGTERM);
    }

    fn kill_processes(&self, pids: Vec<u32>) {
        self.send_signal(pids, libc::SIGKILL);
    }

    fn interrupt_processes(&self, pids: Vec<u32>) {
        self.send_signal(pids, libc::SIGINT);
    }

    fn signal_user_one_processes(&self, pids: Vec<u32>) {
        self.send_signal(pids, libc::SIGUSR1);
    }

    fn signal_user_two_processes(&self, pids: Vec<u32>) {
        self.send_signal(pids, libc::SIGUSR2);
    }

    fn hangup_processes(&self, pids: Vec<u32>) {
        self.send_signal(pids, libc::SIGHUP);
    }

    fn continue_processes(&self, pids: Vec<u32>) {
        self.send_signal(pids, libc::SIGCONT);
    }

    fn suspend_processes(&self, pids: Vec<u32>) {
        self.send_signal(pids, libc::SIGSTOP);
    }
}

impl ProcessManager {
    fn send_signal(&self, pids: Vec<u32>, signal: c_int) {
        let denied = Self::send_signals(&pids, signal);
        if !denied.is_empty() {
            log::warn!("Permission denied sending signal {signal} to {denied:?}, trying elevated");
            self.send_elevated_signals(denied, signal);
        }
    }

    fn send_signals(pids: &[u32], signal: c_int) -> Vec<u32> {
        let mut denied = Vec::new();

        for &pid in pids {
            // PID 0 and values above i32::MAX would turn into process group or
            // "every process" targets once passed to kill(2).
            let Some(raw_pid) = i32::try_from(pid).ok().filter(|p| *p > 0) else {
                log::warn!("Refusing to send signal {signal} to invalid PID {pid}");
                continue;
            };

            if unsafe { libc::kill(raw_pid, signal) } == 0 {
                continue;
            }

            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EPERM) => denied.push(pid),
                Some(libc::ESRCH) => {
                    log::debug!("Process {pid} exited before signal {signal} was sent");
                }
                _ => log::warn!("Failed to send signal {signal} to {pid}: {error}"),
            }
        }

        denied
    }

    fn send_elevated_signals(&self, pids: Vec<u32>, signal: c_int) {
        if let Err(error) = self.elevated_signals.send((pids, signal)) {
            log::error!("Failed to queue elevated signal: {error}");
        }
    }

    fn run_elevated_signals(receiver: Receiver<(Vec<u32>, c_int)>) {
        for (pids, signal) in receiver {
            let pids = Self::send_signals(&pids, signal);
            if pids.is_empty() {
                continue;
            }

            let status = Command::new(ELEVATION_COMMAND[0])
                .arg(ELEVATION_COMMAND[1])
                .arg("kill")
                .arg(format!("-{}", signal))
                .args(pids.iter().map(|pid| pid.to_string()))
                .status();

            match status {
                Ok(status) if !status.success() => {
                    if status.code() == Some(126) {
                        log::debug!("Elevation password prompt dismissed");
                    } else {
                        log::warn!("Elevated kill exited with {status}");
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    log::error!("Failed to send elevated signal command: {error}");
                }
            }
        }
    }
}
