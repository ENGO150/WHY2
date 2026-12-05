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

//! Converts webhook JSON and multipart uploads into lobby text and attachments.

use http_body_util::
{
    BodyExt,
    LengthLimitError,
    Limited,
};

use hyper::
{
    Request,
    StatusCode,
    body::Incoming,
    header,
};

use multer::
{
    Constraints,
    Error,
    Multipart,
    SizeLimit,
};

use serde_json::Value;

use crate::
{
    config,
    consts as chat_consts,
    misc,
};

use super::{ consts, Rejection };

//STRUCTS
pub(super) struct Attachment
{
    pub filename: String,
    pub data: Vec<u8>,
}

pub(super) struct Payload
{
    pub messages: Vec<String>,
    pub attachments: Vec<Attachment>,
}

//FUNCTIONS
pub(super) async fn read(request: Request<Incoming>) -> Result<Payload, Rejection>
{
    //CHECK THE CONTENT TYPE
    let content_type = request.headers().get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok());
    let boundary = match content_type
    {
        Some(content_type) if content_type.split(';').next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("multipart/form-data")) =>
        {
            Some(multer::parse_boundary(content_type)
                .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid webhook multipart boundary"))?)
        },
        _ => None,
    };

    //READ THE REQUEST BODY
    let (json, attachments) = if let Some(boundary) = boundary
    {
        multipart(request.into_body(), boundary).await?
    } else
    {
        let body = Limited::new(request.into_body(), consts::MAX_JSON_BYTES).collect().await.map_err(|error|
        {
            if error.is::<LengthLimitError>()
            {
                (StatusCode::PAYLOAD_TOO_LARGE, "Webhook request body is too large")
            } else
            {
                (StatusCode::BAD_REQUEST, "Could not read the webhook request body")
            }
        })?;
        (parse_json(&body.to_bytes())?, Vec::new())
    };

    //BUILD THE LOBBY MESSAGES
    let messages = messages(&json)?;
    if messages.is_empty() && attachments.is_empty()
    {
        return Err((StatusCode::BAD_REQUEST, "Webhook requires text, content, embed text, or an uploaded file"));
    }

    Ok(Payload { messages, attachments })
}

fn parse_json(bytes: &[u8]) -> Result<Value, Rejection>
{
    serde_json::from_slice(bytes)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Webhook request body must be valid JSON"))
}

async fn multipart(body: Incoming, boundary: String) -> Result<(Value, Vec<Attachment>), Rejection>
{
    //SET THE UPLOAD LIMITS
    let limits = config::upload_limits();
    let file_limit = limits.file.min(limits.attachment).min(chat_consts::MAX_INLINE_ATTACHMENT_SIZE as u64);
    let form_limit = (chat_consts::MAX_INLINE_ATTACHMENT_SIZE + consts::MAX_JSON_BYTES) as u64;
    let constraints = Constraints::new().size_limit(SizeLimit::new()
        .whole_stream(form_limit).per_field(file_limit)
        .for_field(consts::PAYLOAD_JSON_FIELD, consts::MAX_JSON_BYTES as u64));

    //READ THE FORM
    let mut form = Multipart::with_constraints(body.into_data_stream(), boundary, constraints);
    let mut payload = None;
    let mut attachments = Vec::new();
    let mut total_size = 0;

    while let Some(field) = form.next_field().await.map_err(multipart_error)?
    {
        //READ THE JSON PART
        if field.name() == Some(consts::PAYLOAD_JSON_FIELD)
        {
            if payload.is_some()
            {
                return Err((StatusCode::BAD_REQUEST, "Webhook has multiple payload_json parts"));
            }

            payload = Some(parse_json(&field.bytes().await.map_err(multipart_error)?)?);
            continue;
        }

        //CHECK THE FILE PART
        let is_file = field.name().is_some_and(|name|
        {
            name == "file" || name.strip_prefix("files[").and_then(|id| id.strip_suffix(']'))
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        });

        let Some(filename) = field.file_name().filter(|_| is_file)
        else
        {
            return Err((StatusCode::BAD_REQUEST, "Expected payload_json or a Discord webhook file part"));
        };

        if attachments.len() >= consts::MAX_FILES
        {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "Webhook has too many uploaded files"));
        }

        //CLEAN THE FILENAME
        let filename: String = filename.rsplit(['/', '\\']).next().unwrap_or_default()
            .chars().filter(|character| !character.is_control())
            .take(chat_consts::MAX_ATTACHMENT_FILENAME_CHARS).collect();

        //READ THE FILE
        let data = field.bytes().await.map_err(multipart_error)?;
        if data.is_empty()
        {
            return Err((StatusCode::BAD_REQUEST, "Webhook attachment is empty"));
        }

        total_size += data.len();
        if total_size > chat_consts::MAX_INLINE_ATTACHMENT_SIZE
        {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "Webhook upload exceeds the size limit"));
        }

        //ADD THE ATTACHMENT
        let filename = if matches!(filename.trim(), "" | "." | "..")
        {
            "unnamed_file".to_owned()
        } else
        {
            filename
        };

        attachments.push(Attachment { filename, data: data.to_vec() });
    }

    Ok((payload.unwrap_or(Value::Null), attachments))
}

fn multipart_error(error: Error) -> Rejection
{
    match error
    {
        Error::FieldSizeExceeded { .. } | Error::StreamSizeExceeded { .. } =>
            (StatusCode::PAYLOAD_TOO_LARGE, "Webhook upload exceeds the size limit"),
        _ => (StatusCode::BAD_REQUEST, "Invalid webhook multipart body"),
    }
}

fn string(value: &Value) -> Option<&str>
{
    value.as_str().map(str::trim).filter(|text| !text.is_empty())
}

//SUMMARIZE GITLAB PUSHES
fn gitlab_push(payload: &Value) -> Option<String>
{
    if payload["object_kind"].as_str() != Some("push")
    {
        return None;
    }

    //IDENTIFY THE BRANCH
    let reference = gitlab_line(&payload["ref"], consts::MAX_GITLAB_REF_BYTES)?;
    let branch = reference.strip_prefix("refs/heads/").unwrap_or(&reference);
    let project = gitlab_line(&payload["project"]["path_with_namespace"], consts::MAX_GITLAB_PROJECT_BYTES)
        .or_else(|| gitlab_line(&payload["project"]["name"], consts::MAX_GITLAB_PROJECT_BYTES));

    //CHECK THE REVISIONS
    let before = gitlab_sha(&payload["before"]);
    let after = gitlab_sha(&payload["after"]);
    let is_zero = |sha: &str| sha.bytes().all(|byte| byte == b'0');
    let action = if after.is_some_and(is_zero)
    {
        "deleted branch"
    } else if before.is_some_and(is_zero)
    {
        "created branch"
    } else
    {
        "push to"
    };

    //BUILD THE HEADER
    let mut lines = vec![match project
    {
        Some(project) => format!("GitLab {action} {project} ({branch})"),
        None => format!("GitLab {action} {branch}"),
    }];

    //ADD THE PUSH DETAILS
    let commits = payload["commits"].as_array().map(Vec::as_slice).unwrap_or_default();
    let count = payload["total_commits_count"].as_u64().unwrap_or(commits.len() as u64);
    let pusher = gitlab_line(&payload["user_username"], consts::MAX_GITLAB_ACTOR_BYTES)
        .or_else(|| gitlab_line(&payload["user_name"], consts::MAX_GITLAB_ACTOR_BYTES));
    let commits_label = if count == 1 { "commit" } else { "commits" };

    lines.push(match pusher
    {
        Some(pusher) => format!("By {pusher} · {count} {commits_label}"),
        None => format!("{count} {commits_label}"),
    });

    //LIST THE COMMITS
    let mut shown = 0;
    for commit in commits.iter().filter(|commit| commit.is_object()).take(consts::MAX_GITLAB_COMMITS)
    {
        let title = gitlab_line(&commit["title"], consts::MAX_GITLAB_TITLE_BYTES)
            .or_else(|| gitlab_line(&commit["message"], consts::MAX_GITLAB_TITLE_BYTES))
            .unwrap_or_else(|| "Untitled commit".to_owned());
        let hash = gitlab_sha(&commit["id"]).map_or("", |sha| &sha[..8]);
        let mut line = if hash.is_empty()
        {
            format!("- {title}")
        } else
        {
            format!("- {hash} {title}")
        };

        if let Some(author) = gitlab_line(&commit["author"]["name"], consts::MAX_GITLAB_ACTOR_BYTES)
        {
            line.push_str(&format!(" — {author}"));
        }

        let files = ["added", "modified", "removed"].map(|key| commit[key].as_array().map_or(0, Vec::len));
        let [added, modified, removed] = files;

        if added + modified + removed > 0
        {
            line.push_str(&format!(" (+{added} ~{modified} -{removed} files)"));
        }

        lines.push(line);
        shown += 1;
    }

    let omitted = count.max(commits.len() as u64).saturating_sub(shown);
    if omitted > 0
    {
        let suffix = if omitted == 1 { "" } else { "s" };
        lines.push(format!("+ {omitted} more commit{suffix}"));
    }

    //ADD THE COMPARE LINK
    if let Some(project_url) = string(&payload["project"]["web_url"]).filter(|url|
        misc::is_web_url(url) && !url.chars().any(|c| c.is_whitespace() || c.is_control()))
    {
        let url = match (before, after)
        {
            (Some(before), Some(after)) if !is_zero(before) && !is_zero(after) =>
                format!("{}/-/compare/{before}...{after}", project_url.trim_end_matches('/')),
            _ => project_url.to_owned(),
        };

        if url.len() <= consts::MAX_GITLAB_LINK_BYTES
        {
            lines.push(url);
        }
    }

    Some(lines.join("\n"))
}

fn gitlab_line(value: &Value, limit: usize) -> Option<String>
{
    //CLEAN THE FIRST LINE
    let line = string(value)?.lines().next()?;
    let clean: String = line.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();

    if clean.is_empty()
    {
        return None;
    }

    if clean.len() <= limit
    {
        return Some(clean.to_owned());
    }

    //TRIM THE LINE
    let end = clean.floor_char_boundary(limit - '…'.len_utf8());
    Some(format!("{}…", clean[..end].trim_end()))
}

fn gitlab_sha(value: &Value) -> Option<&str>
{
    string(value).filter(|sha| matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn messages(payload: &Value) -> Result<Vec<String>, Rejection>
{
    //READ THE TEXT FIELDS
    let legacy = string(&payload["text"]);
    let mut lines: Vec<&str> = legacy.or_else(|| string(&payload["content"])).into_iter().collect();

    //READ THE EMBEDS
    if let Some(embeds) = payload["embeds"].as_array()
    {
        for embed in embeds
        {
            lines.extend(string(&embed["author"]["name"]));
            lines.extend(string(&embed["title"]));
            lines.extend(string(&embed["description"]));

            if let Some(fields) = embed["fields"].as_array()
            {
                for field in fields
                {
                    lines.extend(string(&field["name"]));
                    lines.extend(string(&field["value"]));
                }
            }

            lines.extend(string(&embed["footer"]["text"]));
            lines.extend(string(&embed["url"]).filter(|url| misc::is_web_url(url)));
        }
    }

    //BUILD THE GITLAB SUMMARY
    if lines.is_empty()
    {
        return Ok(gitlab_push(payload).into_iter().collect());
    }

    //VALIDATE THE TEXT
    let text = lines.join("\n");
    if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err((StatusCode::BAD_REQUEST, "Webhook text contains unsupported control characters"));
    }

    let limit = config::read_config::<usize>("max_message_length");
    if legacy.is_some_and(|original| original.len() > limit)
    {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "Webhook text exceeds the server message length limit"));
    }

    //SPLIT WEBHOOK TEXT
    let mut messages = Vec::new();
    let mut remaining = text.as_str();

    while !remaining.is_empty()
    {
        let end = remaining.floor_char_boundary(remaining.len().min(limit));
        if end == 0 || messages.len() == consts::MAX_TEXT_MESSAGES
        {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "Webhook content exceeds the server message length limit"));
        }

        let prefix = &remaining[..end];
        let split = if end < remaining.len() && !remaining[end..].starts_with(char::is_whitespace)
        {
            prefix.rfind(char::is_whitespace).filter(|split| *split > 0).unwrap_or(end)
        } else
        {
            end
        };

        messages.push(remaining[..split].trim_end().to_owned());
        remaining = remaining[split..].trim_start();
    }

    Ok(messages)
}
