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

use std::time::Duration;

pub const H264_BITRATE: u32               = 8_000_000;                                       //H.264 ENCODER TARGET BITRATE (8 Mbps)
pub const START_BITRATE: u32              = 2_500_000;                                       //WHERE A SHARE'S BITRATE STARTS
pub const MIN_BITRATE: u32                = 500_000;                                         //LOWEST BITRATE THE LINK MAY PUSH US TO
pub const RATE_WINDOW: Duration           = Duration::from_millis(200);                      //HOW OFTEN THE BITRATE IS RECONSIDERED
pub const RATE_HOLD: Duration             = Duration::from_secs(1);                          //NO GROWTH THIS LONG AFTER A CUT
pub const RATE_SATURATED: f64             = 0.9;                                             //SHARE OF A WINDOW SPENT WRITING THAT MEANS A FULL LINK (NO tcp_info)
pub const RATE_USED: f64                  = 0.6;                                             //SHARE OF THE TARGET DELIVERED BEFORE IT MAY GROW
pub const RATE_BACKOFF: f64               = 0.9;                                             //SHARE OF DELIVERED CAPACITY KEPT AFTER A CUT
pub const RATE_CUT: f64                   = 0.85;                                            //SHARE OF THE TARGET KEPT AFTER A MILD CUT
pub const RATE_CUT_SEVERE: f64            = 0.6;                                             //SHARE OF THE TARGET KEPT AFTER A SEVERE CUT
pub const RATE_GROWTH: f64                = 1.15;                                            //TARGET GROWTH PER WINDOW WHILE BELOW THE CEILING
pub const RATE_CREEP: f64                 = 1.02;                                            //TARGET GROWTH PER WINDOW NEAR THE CEILING
pub const RATE_DELAY: Duration            = Duration::from_millis(150);                      //QUEUEING THAT COUNTS AS A FULL LINK
pub const RATE_HARD_DELAY: Duration       = Duration::from_millis(400);                      //QUEUEING THAT CALLS FOR A SEVERE CUT
pub const RATE_STALL: Duration            = Duration::from_millis(250);                      //ONE BLOCKING WRITE THIS LONG MEANS CONGESTION
pub const RATE_STALL_SEVERE: Duration     = Duration::from_millis(750);                      //ONE BLOCKING WRITE THIS LONG CALLS FOR A SEVERE CUT
pub const MAX_REPORTED_DELAY: Duration    = Duration::from_secs(2);                         //THE MOST A VIEWER'S OWN REPORT MAY CLAIM
pub const FEEDBACK_INTERVAL: Duration     = Duration::from_millis(250);                      //HOW OFTEN THE SERVER REPORTS ITS VIEWERS' BACKLOG
pub const RATE_NEAR: f64                  = 0.9;                                             //SHARE OF THE CEILING BELOW WHICH GROWTH IS FAST

pub const DRAIN_TARGET: Duration          = Duration::from_millis(100);                      //QUEUED VIDEO A SHARE AIMS TO KEEP
pub const DRAIN_HARD: Duration            = Duration::from_millis(250);                      //QUEUED VIDEO THAT STOPS THE SHARE
pub const DRAIN_POLL_INTERVAL: Duration   = Duration::from_millis(50);                       //HOW OFTEN THE SHARE RECHECKS ITS QUEUE
pub const PACING_BURST: Duration          = Duration::from_millis(100);                      //HOW MUCH A SHARE MAY SEND AT ONCE
pub const STALE_FRAME_AGE: Duration       = Duration::from_millis(150);                      //A VIEWER DROPS A BACKLOG OLDER THAN THIS
pub const VIEWER_REPORT_INTERVAL: Duration = Duration::from_millis(250);                     //HOW OFTEN A VIEWER REPORTS ITS STATE
pub const VIEWER_AUDIO_BOUND: usize       = 8;                                               //AUDIO PACKETS A VIEWER QUEUE KEEPS
pub const VIDEO_CHANNEL_BOUND: usize      = 1;                                               //VIDEO FRAMES WAITING AT THE CAPTURE HANDSOFF
pub const VIEWER_VIDEO_BOUND: usize       = 3;                                               //VIDEO FRAMES A SERVER VIEWER QUEUE KEEPS (~100ms AT 30 FPS)
pub const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_secs(1);                      //SHORTEST GAP BETWEEN RECOVERY KEYFRAME REQUESTS
pub const MIN_KEYFRAME_INTERVAL: Duration = Duration::from_secs(1);                          //SHORTEST GAP BETWEEN FORCED KEYFRAMES

pub const SOCKET_QUEUE_MS: u64            = 100;                                             //QUEUE A SCREEN SOCKET MAY HOLD, IN MILLISECONDS OF TARGET
pub const SOCKET_BUFFER_MIN: usize        = 128 * 1024;                                      //SMALLEST SOCKET BUFFER A SHARE ASKS FOR
pub const SOCKET_BUFFER_MAX: usize        = 2 * 1024 * 1024;                                 //LARGEST SOCKET BUFFER A SHARE ASKS FOR
pub const SOCKET_NOTSENT_MIN: usize       = 8 * 1024;                                        //SMALLEST UNSENT QUEUE A SHARE ASKS FOR
pub const SOCKET_RTT_FALLBACK: Duration   = Duration::from_millis(150);                      //RTT ASSUMED WHERE tcp_info IS MISSING
pub const SOCKET_TARGET: u32              = H264_BITRATE;                                    //TARGET ASSUMED WHERE THE SHARE'S OWN IS UNKNOWN

pub const BUFFER_SIZE: u32                = 960;                                             //CPAL BUFFER SIZE
pub const MAX_PACKET_SIZE: usize          = 4000;                                            //MAX OPUS PACKET SIZE

pub const FRAME_SAMPLES: usize            = 1920;                                            //OPUS FRAME SAMPLES
pub const PIPEWIRE_SETUP_TIMEOUT: Duration = Duration::from_secs(2);                         //HOW LONG PIPE CAPTURE SETUP MAY TAKE BEFORE FALLBACK
pub const PIPEWIRE_NODE_LATENCY: &str     = "960/48000";                                     //PIPE CAPTURE QUANTUM

pub const TARGET_FPS: u32                 = 30;                                              //TARGET FPS
pub const FRAME_POLL_INTERVAL: Duration   = Duration::from_millis(1000 / TARGET_FPS as u64); //~30 FPS POLL

pub const WINIT_SIZE: (u32, u32)          = (1920, 1080);                                    //DEFAULT WINIT WINDOW SIZE
pub const WAYLAND_RECONNECT_FAILURES: u32 = 3;                                               //CONSECUTIVE CAPTURE FAILURES BEFORE RECONNECTING
pub const WAYLAND_LEAK_BUDGET: u64        = 128 * 1024 * 1024;                               //COMPOSITOR MEMORY A SHARE MAY STRAND
pub const SHM_ROW_SLACK: u64              = 256;                                             //ROW PADDING THE CAPTURE BUFFER ALLOWS FOR

pub const MULTIPLEX_CHANNEL_BOUND: usize  = 2;                                               //NETWORK BUFFER (VIDEO/AUDIO HANDOFF)
pub const CAPTURE_CHANNEL_BOUND: usize    = MULTIPLEX_CHANNEL_BOUND * 4;                     //CAPTURE BUFFER (~160ms)
pub const PLAYBACK_CHANNEL_BOUND: usize   = MULTIPLEX_CHANNEL_BOUND + 1;                     //PLAYBACK BUFFER (~60ms)
pub const NETWORK_CHANNEL_BOUND: usize    = MULTIPLEX_CHANNEL_BOUND * 8;                     //NETWORK RECEIVE BUFFER (~320ms)
pub const AUDIO_BACKLOG_TARGET: usize     = MULTIPLEX_CHANNEL_BOUND * 2 + 1;                 //AUDIO FRAMES THE RECEIVE QUEUE IS SHED BACK DOWN TO

pub const FORCED_FRAME_INTERVAL: Duration  = Duration::from_secs(2);      //MAX GAP BETWEEN ENCODED FRAMES
pub const KEYFRAME_INTERVAL: Duration      = Duration::from_secs(8);      //MAX GAP BETWEEN SCHEDULED KEYFRAMES
pub const PORTAL_MAX_DIMENSION: u32        = 16384;                      //PORTAL FRAME LIMIT
pub const RECORDER_POLL_INTERVAL: Duration = Duration::from_millis(100);  //HOW OFTEN THE RECORDER LOOP RECHECKS `running` WHILE IDLE
pub const AUDIO_BACKEND_VAR: &str          = "WHY2_SHARE_AUDIO";          //PINS SHARE AUDIO CAPTURE ("pipewire" / "monitor")
pub const BACKEND_OVERRIDE_VAR: &str       = "WHY2_CAPTURE_BACKEND";      //PINS A CAPTURE BACKEND ("recorder" / "legacy")
pub const PROBE_TIMEOUT_VAR: &str          = "WHY2_CAPTURE_PROBE_TIMEOUT"; //OVERRIDES THE PROBE TIMEOUT, IN SECONDS
pub const RECORDER_PROBE_TIMEOUT: Duration = Duration::from_secs(30);     //HOW LONG THE RECORDER PROBE MAY BLOCK BEFORE WE FALL BACK
pub const MONITOR_LIST_TTL: Duration       = Duration::from_secs(5);      //HOW LONG THE PALETTE'S MONITOR LIST IS REUSED
pub const RECORDER_FIRST_FRAME: Duration  = Duration::from_secs(5);   //NO FRAME IN THIS LONG MEANS A BROKEN RECORDER
pub const SPARE_FRAMES: usize             = 2;                         //CAPTURE BUFFERS KEPT FOR REUSE

pub const MUTED_FRAME_INTERVAL: Duration  = Duration::from_millis(100); //FRAME DURATION OF THE MUTED PLACEHOLDER (10 FPS)
