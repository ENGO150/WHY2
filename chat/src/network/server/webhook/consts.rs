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

//! Webhook request and payload limits.

use std::time::Duration;

//LISTENER
pub(super) const MAX_CONNECTIONS: usize        = 32;                        //CONCURRENT HTTP CONNECTIONS
pub(super) const REQUEST_TIMEOUT: Duration     = Duration::from_secs(15);   //HTTP HEADER AND BODY DEADLINE

//HTTP FORMAT
pub(super) const PATH_PREFIX: &str             = "/webhooks/";              //WEBHOOK ROUTE PREFIX
pub(super) const TOKEN_BYTES: usize            = 32;                        //RANDOM TOKEN SIZE
pub(super) const PAYLOAD_JSON_FIELD: &str      = "payload_json";            //MULTIPART JSON FIELD

//PAYLOAD
pub(super) const MAX_JSON_BYTES: usize         = 64 * 1024;                 //JSON BODY LIMIT
pub(super) const MAX_FILES: usize              = 10;                        //FILES PER REQUEST
pub(super) const MAX_TEXT_MESSAGES: usize      = 16;                        //MESSAGES PER REQUEST

//GITLAB
pub(super) const MAX_GITLAB_COMMITS: usize     = 10;                        //COMMITS SHOWN PER PUSH
pub(super) const MAX_GITLAB_LINK_BYTES: usize  = 2048;                      //LONGEST GITLAB LINK
pub(super) const MAX_GITLAB_PROJECT_BYTES: usize = 96;                        //PROJECT NAME LIMIT
pub(super) const MAX_GITLAB_REF_BYTES: usize   = 96;                        //GIT REF LIMIT
pub(super) const MAX_GITLAB_ACTOR_BYTES: usize = 48;                        //AUTHOR OR PUSHER LIMIT
pub(super) const MAX_GITLAB_TITLE_BYTES: usize = 120;                       //COMMIT TITLE LIMIT
