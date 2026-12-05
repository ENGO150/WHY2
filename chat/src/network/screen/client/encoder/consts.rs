/*
This is part of WHY2
Copyright (C) 2022-2026 Václav Šmejkal

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with this program.  If not, see <https://www.gnu.org/licenses/>.
*/

//! Screen encoder limits and timing.

#[cfg(target_os = "windows")]
use std::time::Duration;

//RATE CONTROL
/// Maximum time the encoder may borrow.
pub(super) const BUDGET_DEBT: f64      = 2.0;                               //RATE CONTROL DEBT IN SECONDS

//VULKAN
#[cfg(target_os = "linux")]
pub(super) const BITSTREAM_SLACK: u64  = 1 << 16;                           //BITSTREAM BUFFER HEADROOM
#[cfg(target_os = "linux")]
pub(super) const FENCE_TIMEOUT: u64    = 1_000_000_000;                     //ENCODE DEADLINE IN NANOSECONDS

//MEDIA FOUNDATION
#[cfg(target_os = "windows")]
pub(super) const EVENT_TIMEOUT: Duration = Duration::from_secs(1);          //TRANSFORM EVENT DEADLINE
#[cfg(target_os = "windows")]
pub(super) const EVENT_POLL: Duration  = Duration::from_millis(1);          //EVENT QUEUE POLL INTERVAL
