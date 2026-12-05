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

//! Optional HTTP endpoints for posting integration messages to the lobby.

//MODULES
mod consts;
mod payload;

use std::
{
    collections::{ BTreeMap, BTreeSet },
    convert::Infallible,
    fs::{ self, OpenOptions },
    net::{ Ipv6Addr, SocketAddr },
    path::PathBuf,
    sync::{ Arc, Mutex },
    time::{ Duration, Instant },
    fmt::
    {
        Display,
        Write as _,
    },
    io::
    {
        self,
        Error,
        ErrorKind,
        Write,
    },
};

use tokio::
{
    net::TcpListener,
    sync::Semaphore,
    task,
    time,
};

use hyper::
{
    Method,
    Request,
    Response,
    StatusCode,
    Uri,
    body::{ Bytes, Incoming },
    header,
    server::conn::http1,
    service,
};

use rand::
{
    TryRng,
    rngs::SysRng,
};

use http_body_util::Full;
use hyper_util::rt::TokioIo;
use log::Level;
use serde::{ Deserialize, Serialize };
use subtle::ConstantTimeEq;
use toml_edit::{ de, ser };

use crate::
{
    config,
    consts as chat_consts,
    crypto,
    misc,
    network::
    {
        codes::{ MessageMedia, WebhookAction },
        file::server as file,
    },
};

//STRUCTS
#[derive(Deserialize, Serialize)]
struct Hook
{
    id: u64,
    token_hash: String,
    #[serde(skip)]
    last_post: Option<Instant>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredHooks
{
    List(Vec<Hook>),
    Single(Hook),
}

struct Registry
{
    base_url: String,
    path: PathBuf,
    hooks: BTreeMap<String, Vec<Hook>>,
}

//GLOBAL VARIABLES
static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

//TYPES
type Rejection = (StatusCode, &'static str);

//FUNCTIONS
fn valid_name(name: &str) -> bool
{
    !name.is_empty() && name.len() <= 32 &&
        name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn token_hash(token: &str) -> String
{
    misc::hex(&crypto::sha256(token.as_bytes()))
}

/// Starts the webhook listener.
pub async fn start() -> io::Result<()>
{
    //READ THE BIND ADDRESS
    let bind: String = config::read_config("webhook_bind");
    if bind.is_empty()
    {
        return Ok(());
    }

    let address: SocketAddr = bind.parse().map_err(|_|
    {
        Error::new
        (
            ErrorKind::InvalidInput,
            "webhook_bind must be an IP address and port",
        )
    })?;

    //LOAD THE REGISTRY
    let path = PathBuf::from(misc::get_why2_dir()).join("server_webhooks.toml");
    let stored: BTreeMap<String, StoredHooks> = match fs::read_to_string(&path)
    {
        Ok(data) => de::from_str(&data)
            .map_err(|error| Error::new(ErrorKind::InvalidData, error))?,
        Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error),
    };

    //VALIDATE THE HOOKS
    let mut ids = BTreeSet::new();
    let mut hooks = BTreeMap::new();
    for (name, entry) in stored
    {
        let entries = match entry
        {
            StoredHooks::List(entries) => entries,
            StoredHooks::Single(hook) => vec![hook],
        };

        if !valid_name(&name) || entries.is_empty() || entries.iter().any(|hook|
        {
            hook.id == 0 ||
                hook.id > i64::MAX as u64 ||
                !ids.insert(hook.id) ||
                hook.token_hash.len() != 64 ||
                !hook.token_hash.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        })
        {
            return Err(Error::new(ErrorKind::InvalidData, "invalid webhook registry"));
        }

        hooks.insert(name, entries);
    }

    //BIND THE LISTENER
    let listener = TcpListener::bind(address).await?;
    let local_address = listener.local_addr()?;

    //SET THE PUBLIC URL
    let configured_url: String = config::read_config("webhook_public_url");
    let base_url = if configured_url.is_empty()
    {
        let local_address = if local_address.ip().is_unspecified()
        {
            if local_address.is_ipv4()
            {
                SocketAddr::from(([127, 0, 0, 1], local_address.port()))
            } else
            {
                SocketAddr::from((Ipv6Addr::LOCALHOST, local_address.port()))
            }
        } else
        {
            local_address
        };

        format!("http://{local_address}")
    } else
    {
        let url: Uri = configured_url.parse().map_err(|_| invalid_public_url())?;
        if !matches!(url.scheme_str(), Some("http" | "https")) ||
            url.authority().is_none_or(|authority| authority.host().is_empty() || authority.as_str().contains('@')) ||
            url.path() != "/" || url.query().is_some() || configured_url.contains('#')
        {
            return Err(invalid_public_url());
        }

        configured_url.trim_end_matches('/').to_owned()
    };

    //START THE LISTENER
    *REGISTRY.lock().unwrap() = Some(Registry { base_url, path, hooks });
    log::info!("Lobby webhooks listening on {local_address}");
    tokio::spawn(listen(listener));

    Ok(())
}

fn invalid_public_url() -> Error
{
    Error::new(ErrorKind::InvalidInput, "webhook_public_url must be an HTTP(S) origin")
}

fn save(registry: &Registry) -> io::Result<()>
{
    //WRITE THE TEMPORARY FILE
    let data = ser::to_string_pretty(&registry.hooks).map_err(Error::other)?;
    let temporary = registry.path.with_extension(format!("{:016x}.tmp", rand::random::<u64>()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
    let result = (||
    {
        file.write_all(data.as_bytes())?;
        file.sync_all()
    })();
    drop(file);

    //REPLACE THE REGISTRY
    let result = result.and_then(|()| fs::rename(&temporary, &registry.path));
    if result.is_err()
    {
        let _ = fs::remove_file(temporary);
    }

    result
}

fn management_error(error: impl Display) -> String
{
    log::error!("Webhook management failed: {error}");
    "Could not complete the webhook change.".to_owned()
}

/// Handles an owner request.
pub(super) fn manage(action: WebhookAction) -> Option<String>
{
    let mut registry = REGISTRY.lock().unwrap();
    let registry = registry.as_mut()?;

    Some(match action
    {
        WebhookAction::Add { name } =>
        {
            //CHECK THE NAME
            let name = name.unwrap_or_else(|| format!("hook-{:016x}", rand::random::<u64>()));
            if !valid_name(&name)
            {
                return Some
                (
                    "Use 1–32 ASCII letters, digits, underscores, or hyphens for the webhook name."
                        .to_owned(),
                );
            }

            //ASSIGN THE ID
            let id = registry.hooks.values().flatten().map(|hook| hook.id).max().unwrap_or(0) + 1;
            if id > i64::MAX as u64
            {
                return Some("No more webhook IDs are available.".to_owned());
            }

            //GENERATE THE TOKEN
            let mut secret = [0; 32];
            if let Err(error) = SysRng.try_fill_bytes(&mut secret)
            {
                return Some(management_error(error));
            }

            let token = misc::hex(&secret);
            let hash = token_hash(&token);
            let url = format!("{}/webhooks/{name}/{token}", registry.base_url);

            //SAVE THE HOOK
            let hooks = registry.hooks.entry(name.clone()).or_default();
            hooks.push(Hook
            {
                id,
                token_hash: hash,
                last_post: None,
            });

            if let Err(error) = save(registry)
            {
                let hooks = registry.hooks.get_mut(&name).unwrap();
                hooks.pop();
                if hooks.is_empty() { registry.hooks.remove(&name); }

                return Some(management_error(error));
            }

            format!("Webhook #{id} ({name}) created. Copy this private URL now.\n{url}")
        },

        WebhookAction::RemoveById { id } => remove(registry, id),

        WebhookAction::List if registry.hooks.is_empty() => "No lobby webhooks.".to_owned(),
        WebhookAction::List =>
        {
            //LIST HOOKS BY ID
            let mut hooks: Vec<_> = registry.hooks.iter()
                .flat_map(|(name, hooks)| hooks.iter().map(move |hook| (hook.id, name)))
                .collect();
            hooks.sort_unstable_by_key(|(id, _)| *id);

            let mut message = "Lobby webhooks:".to_owned();
            for (id, name) in hooks
            {
                let _ = write!(message, "\n#{id}  {name}");
            }

            message
        },
    })
}

fn remove(registry: &mut Registry, id: u64) -> String
{
    //FIND THE HOOK BY ID
    let Some((name, index)) = registry.hooks.iter().find_map(|(name, hooks)|
    {
        hooks.iter().position(|hook| hook.id == id).map(|index| (name.clone(), index))
    })
    else
    {
        return "Webhook not found.".to_owned();
    };

    //REMOVE ONLY THE MATCHING HOOK
    let hooks = registry.hooks.get_mut(&name).unwrap();
    let hook = hooks.remove(index);
    if hooks.is_empty() { registry.hooks.remove(&name); }

    //SAVE THE REGISTRY
    if let Err(error) = save(registry)
    {
        registry.hooks.entry(name).or_default().insert(index, hook);
        return management_error(error);
    }

    format!("Webhook #{id} ({name}) removed.")
}

async fn listen(listener: TcpListener)
{
    let slots = Arc::new(Semaphore::new(consts::MAX_CONNECTIONS));
    loop
    {
        //RESERVE A CONNECTION SLOT
        let permit = slots.clone().acquire_owned().await.expect("webhook slots stay open");

        //ACCEPT THE CONNECTION
        let (stream, peer_addr) = match listener.accept().await
        {
            Ok(connection) => connection,

            Err(error) =>
            {
                log::warn!("Webhook accept failed: {error}");
                time::sleep(Duration::from_millis(chat_consts::ACCEPT_RETRY_DELAY)).await;
                continue;
            },
        };

        //SERVE THE REQUEST
        tokio::spawn(async move
        {
            let _permit = permit;
            let connection = http1::Builder::new().keep_alive(false).serve_connection
            (
                TokioIo::new(stream),
                service::service_fn(move |request| async move
                {
                    //HANDLE THE REQUEST
                    let (status, body) = match receive(request).await
                    {
                        Ok(()) => (StatusCode::NO_CONTENT, ""),

                        Err((status, reason)) =>
                        {
                            let level = match status
                            {
                                StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED =>
                                    Level::Debug,
                                _ => Level::Warn,
                            };

                            log::log!(level, "Webhook rejected from {peer_addr} ({status}): {reason}");
                            (status, reason)
                        },
                    };

                    //BUILD THE RESPONSE
                    let mut response = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
                    *response.status_mut() = status;
                    if !body.is_empty()
                    {
                        response.headers_mut().insert(header::CONTENT_TYPE,
                            header::HeaderValue::from_static("text/plain; charset=utf-8"));
                    }

                    if status == StatusCode::METHOD_NOT_ALLOWED
                    {
                        response.headers_mut().insert(header::ALLOW, header::HeaderValue::from_static("POST"));
                    }

                    Ok::<_, Infallible>(response)
                }),
            );

            //LIMIT CONNECTION TIME
            match time::timeout(consts::CONNECTION_TIMEOUT, connection).await
            {
                Ok(Ok(())) => {},
                Ok(Err(_)) => log::debug!("Webhook HTTP connection failed from {peer_addr}"),
                Err(_) => log::debug!("Webhook HTTP connection timed out from {peer_addr}"),
            }
        });
    }
}

fn credentials(request: &Request<Incoming>) -> Result<(String, u64, String), StatusCode>
{
    //PARSE THE ROUTE
    let path = request.uri().path().strip_prefix("/webhooks/").ok_or(StatusCode::NOT_FOUND)?;
    let (name, path_token) = match path.split_once('/')
    {
        Some((name, token)) => (name, Some(token)),
        None => (path, None),
    };

    //FIND THE HOOK
    let registry = REGISTRY.lock().unwrap();
    let hooks = registry
        .as_ref()
        .and_then(|registry| registry.hooks.get(name))
        .ok_or(StatusCode::NOT_FOUND)?;
    if request.method() != Method::POST
    {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }

    //READ THE TOKEN
    let token = path_token
        .or_else(||
        {
            let value = request.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
            let (scheme, token) = value.split_once(' ')?;
            scheme.eq_ignore_ascii_case("Bearer").then_some(token)
        })
        .filter(|token| !token.is_empty())
        .ok_or(StatusCode::FORBIDDEN)?;

    //VERIFY THE TOKEN
    let hash = token_hash(token);
    let hook = hooks.iter().find(|hook| bool::from(hash.as_bytes().ct_eq(hook.token_hash.as_bytes())))
        .ok_or(StatusCode::FORBIDDEN)?;

    Ok((name.to_owned(), hook.id, hash))
}

async fn receive(request: Request<Incoming>) -> Result<(), Rejection>
{
    //AUTHENTICATE THE REQUEST
    let (name, id, hash) = credentials(&request).map_err(|status|
        (status, status.canonical_reason().unwrap_or("Webhook request rejected")))?;

    //READ THE PAYLOAD
    let payload = payload::read(request).await?;

    //PUBLISH TO THE LOBBY
    task::spawn_blocking(move || publish(&name, id, &hash, payload)).await.unwrap_or_else(|error|
    {
        log::error!("Webhook publishing task failed: {error}");
        Err((StatusCode::INTERNAL_SERVER_ERROR, "Could not publish the webhook"))
    })
}

fn publish(name: &str, id: u64, hash: &str, payload: payload::Payload) -> Result<(), Rejection>
{
    //FIND THE HOOK
    let delay = Duration::from_millis(config::read_config("min_message_delay"));
    let mut registry = REGISTRY.lock().unwrap();
    let Some(hook) = registry.as_mut().and_then(|registry| registry.hooks.get_mut(name))
        .and_then(|hooks| hooks.iter_mut().find(|hook| hook.id == id))
    else
    {
        return Err((StatusCode::NOT_FOUND, "Not Found"));
    };

    //RECHECK THE TOKEN
    if !bool::from(hash.as_bytes().ct_eq(hook.token_hash.as_bytes()))
    {
        return Err((StatusCode::FORBIDDEN, "Forbidden"));
    }

    //APPLY THE RATE LIMIT
    if hook.last_post.is_some_and(|last| last.elapsed() < delay)
    {
        return Err((StatusCode::TOO_MANY_REQUESTS, "Webhook rate limit exceeded"));
    }

    //STAGE THE ATTACHMENTS
    let kept = file::keep_public_media(&None) && config::read_config::<usize>("max_persistent_messages") > 0;
    let storage_error = |error|
    {
        log::error!("Could not store attachment for webhook {name}: {error}");
        (StatusCode::INTERNAL_SERVER_ERROR, "Could not store the webhook attachment")
    };

    let attachments = payload.attachments.into_iter().map(|attachment|
    {
        let hash = crypto::sha256(&attachment.data);
        let pending = kept.then(|| file::stage_attachment(&hash, &attachment.data))
            .transpose().map_err(storage_error)?;

        Ok((attachment, hash, pending))
    }).collect::<Result<Vec<_>, Rejection>>()?;

    hook.last_post = Some(Instant::now());
    let username = format!("[Webhook] {name}");

    //BUILD LOBBY MESSAGES
    let mut packets: Vec<_> = payload.messages.into_iter()
        .map(|text| super::message_packet(&username, u32::MAX as usize, None, text, None)).collect();

    //ADD ATTACHMENT MESSAGES
    for (attachment, hash, pending) in attachments
    {
        if let Some(pending) = pending
        {
            pending.commit().map_err(storage_error)?;
        }

        packets.push(file::public_media_packet(&username, attachment.filename, MessageMedia::File(hash),
            Some(attachment.data), None, kept));
    }

    //BROADCAST THE MESSAGES
    super::send_packets_to_all(packets, None);
    log::info!("Webhook {name} posted to the lobby");

    Ok(())
}
