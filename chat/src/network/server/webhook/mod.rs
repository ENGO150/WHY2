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
    collections::BTreeMap,
    convert::Infallible,
    net::{ Ipv6Addr, SocketAddr },
    sync::{ Arc, Mutex as MutexSync },
    time::{ Duration, Instant },
    fmt::Display,
    io::
    {
        self,
        Error,
        ErrorKind,
    },
};

use tokio::
{
    net::TcpListener,
    sync::{ Mutex, Semaphore },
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
use hyper_util::rt::{ TokioIo, TokioTimer };
use log::Level;
use subtle::ConstantTimeEq;

use crate::
{
    config::{ self, webhooks },
    consts as chat_consts,
    crypto,
    misc,
    network::
    {
        codes::{ PacketCode, WebhookAction },
        file::server as file,
    },
};

//STRUCTS
struct Registry
{
    base_url: String,
    hooks: webhooks::Hooks,
    deliveries: BTreeMap<u64, Arc<Mutex<Delivery>>>
}

#[derive(Default)]
struct Delivery
{
    last_post: Option<Instant>,
    revoked: bool,
}

//GLOBAL VARIABLES
static REGISTRY: Mutex<Option<Registry>> = Mutex::const_new(None);
static CHANGES: MutexSync<()> = MutexSync::new(());

//TYPES
type Rejection = (StatusCode, &'static str);

//FUNCTIONS
fn token_hash(token: &str) -> String
{
    misc::hex(&crypto::sha256(token.as_bytes()))
}

/// Starts the webhook listener.
pub async fn start() -> io::Result<()>
{
    //READ THE BIND ADDRESS
    let bind: String = config::read_config(chat_consts::WEBHOOK_BIND_KEY);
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
    let hooks = webhooks::load()?;

    //BIND THE LISTENER
    let listener = TcpListener::bind(address).await?;
    let local_address = listener.local_addr()?;

    //SET THE PUBLIC URL
    let configured_url: String = config::read_config(chat_consts::WEBHOOK_PUBLIC_URL_KEY);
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
    let deliveries = hooks.values().flatten().map(|hook| (hook.id, Arc::default())).collect();
    *REGISTRY.lock().await = Some(Registry { base_url, hooks, deliveries });
    log::info!("Lobby webhooks listening on {local_address}");
    tokio::spawn(listen(listener));

    Ok(())
}

fn invalid_public_url() -> Error
{
    Error::new(ErrorKind::InvalidInput, "webhook_public_url must be an HTTP(S) origin")
}

fn management_error(error: impl Display) -> String
{
    log::error!("Webhook management failed: {error}");
    "Could not complete the webhook change.".to_owned()
}

/// Handles an owner request.
pub(super) async fn manage(action: WebhookAction) -> Option<String>
{
    task::spawn_blocking(move ||
    {
        let _changes = CHANGES.lock().unwrap();
        match action
        {
            WebhookAction::Add { name } => add(name),
            WebhookAction::List => list(),
            WebhookAction::RemoveById { id } => remove(id),
        }
    }).await.unwrap_or_else(|error| Some(management_error(error)))
}

fn add(name: Option<String>) -> Option<String>
{
    let (base_url, mut hooks) =
    {
        let registry = REGISTRY.blocking_lock();
        let registry = registry.as_ref()?;
        (registry.base_url.clone(), registry.hooks.clone())
    };

    //CHECK THE NAME
    let name = name.unwrap_or_else(|| format!("hook-{:016x}", rand::random::<u64>()));
    if !webhooks::valid_name(&name)
    {
        return Some("Use 1–32 ASCII letters, digits, underscores, or hyphens for the webhook name.".to_owned());
    }

    //ASSIGN THE ID
    let id = hooks.values().flatten().map(|hook| hook.id).max().unwrap_or(0) + 1;
    if id > i64::MAX as u64
    {
        return Some("No more webhook IDs are available.".to_owned());
    }

    //GENERATE THE TOKEN
    let mut secret = [0; consts::TOKEN_BYTES];
    if let Err(error) = SysRng.try_fill_bytes(&mut secret)
    {
        return Some(management_error(error));
    }

    let token = misc::hex(&secret);
    let hash = token_hash(&token);
    let prefix = consts::PATH_PREFIX;
    let url = format!("{base_url}{prefix}{name}/{token}");

    //SAVE THE HOOK
    hooks.entry(name.clone()).or_default().push(webhooks::Hook { id, token_hash: hash });
    if let Err(error) = webhooks::save(&hooks)
    {
        return Some(management_error(error));
    }

    //PUBLISH THE REGISTRY
    let mut registry = REGISTRY.blocking_lock();
    let registry = registry.as_mut()?;
    registry.hooks = hooks;
    registry.deliveries.insert(id, Arc::default());

    Some(format!("Webhook #{id} ({name}) created. Copy this private URL now.\n{url}"))
}

fn list() -> Option<String>
{
    let registry = REGISTRY.blocking_lock();
    let registry = registry.as_ref()?;

    //LIST HOOKS BY ID
    let mut hooks: Vec<_> = registry.hooks.iter()
        .flat_map(|(name, hooks)| hooks.iter().map(move |hook| (hook.id, name.clone())))
        .collect();
    hooks.sort_unstable_by_key(|(id, _)| *id);

    if hooks.is_empty() { return Some("No lobby webhooks.".to_owned()); }

    let mut message = "Lobby webhooks:".to_owned();
    for (id, name) in hooks
    {
        message.push_str(&format!("\n#{id}  {name}"));
    }

    Some(message)
}

fn remove(id: u64) -> Option<String>
{
    //WAIT FOR THE ACTIVE DELIVERY
    let delivery =
    {
        let registry = REGISTRY.blocking_lock();
        registry.as_ref()?.deliveries.get(&id).cloned()
    };
    let Some(delivery) = delivery else { return Some("Webhook not found.".to_owned()) };
    let mut state = delivery.blocking_lock();
    if state.revoked { return Some("Webhook not found.".to_owned()); }

    //FIND THE HOOK BY ID
    let mut hooks = REGISTRY.blocking_lock().as_ref()?.hooks.clone();
    let (name, index) = hooks.iter().find_map(|(name, entries)|
    {
        entries.iter().position(|hook| hook.id == id).map(|index| (name.clone(), index))
    }).expect("active webhook missing from registry");

    //SAVE THE REMOVAL
    let entries = hooks.get_mut(&name).unwrap();
    entries.remove(index);
    if entries.is_empty() { hooks.remove(&name); }

    if let Err(error) = webhooks::save(&hooks)
    {
        return Some(management_error(error));
    }

    //REVOKE THE HOOK
    let mut registry = REGISTRY.blocking_lock();
    let registry = registry.as_mut()?;
    state.revoked = true;
    registry.hooks = hooks;
    registry.deliveries.remove(&id);

    Some(format!("Webhook #{id} ({name}) removed."))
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
            let connection = http1::Builder::new().keep_alive(false)
                .timer(TokioTimer::new()).header_read_timeout(consts::REQUEST_TIMEOUT).serve_connection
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

            if connection.await.is_err()
            {
                log::debug!("Webhook HTTP connection failed from {peer_addr}");
            }
        });
    }
}

async fn credentials(request: &Request<Incoming>) -> Result<(String, Arc<Mutex<Delivery>>), StatusCode>
{
    //PARSE THE ROUTE
    let path = request.uri().path().strip_prefix(consts::PATH_PREFIX).ok_or(StatusCode::NOT_FOUND)?;
    let (name, path_token) = match path.split_once('/')
    {
        Some((name, token)) => (name, Some(token)),
        None => (path, None),
    };

    //FIND THE HOOK
    let registry = REGISTRY.lock().await;
    let registry = registry.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    let hooks = registry.hooks.get(name).ok_or(StatusCode::NOT_FOUND)?;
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

    Ok((name.to_owned(), registry.deliveries[&hook.id].clone()))
}

async fn receive(request: Request<Incoming>) -> Result<(), Rejection>
{
    //AUTHENTICATE THE REQUEST
    let (name, delivery) = credentials(&request).await.map_err(|status|
        (status, status.canonical_reason().unwrap_or("Webhook request rejected")))?;

    //READ THE PAYLOAD
    let payload = time::timeout(consts::REQUEST_TIMEOUT, payload::read(request)).await
        .map_err(|_| (StatusCode::REQUEST_TIMEOUT, "Webhook request body timed out"))??;

    //PUBLISH TO THE LOBBY
    let mut state = delivery.try_lock_owned()
        .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "A webhook delivery is already in progress"))?;
    task::spawn_blocking(move || publish(&name, &mut state, payload)).await.unwrap_or_else(|error|
    {
        log::error!("Webhook publishing task failed: {error}");
        Err((StatusCode::INTERNAL_SERVER_ERROR, "Could not publish the webhook"))
    })
}

fn publish(name: &str, state: &mut Delivery, payload: payload::Payload) -> Result<(), Rejection>
{
    //CHECK THE CURRENT HOOK
    if state.revoked
    {
        return Err((StatusCode::NOT_FOUND, "Not Found"));
    }

    let delay = Duration::from_millis(config::read_config("min_message_delay"));
    if state.last_post.is_some_and(|last| last.elapsed() < delay)
    {
        return Err((StatusCode::TOO_MANY_REQUESTS, "Webhook rate limit exceeded"));
    }

    //STAGE THE ATTACHMENTS
    let limit = if file::keep_public_media(&None)
    {
        config::read_config::<usize>("max_persistent_messages")
    } else { 0 };
    let storage_error = |error|
    {
        log::error!("Could not store webhook delivery: {error}");
        (StatusCode::INTERNAL_SERVER_ERROR, "Could not store the webhook delivery")
    };

    let mut pending = Vec::new();
    let mut attachments = Vec::new();
    for attachment in payload.attachments
    {
        let hash = crypto::sha256(&attachment.data);
        if limit > 0
        {
            pending.push((hash, file::stage_attachment(&hash, &attachment.data).map_err(storage_error)?));
        }

        attachments.push((attachment, hash));
    }

    //SAVE THE DELIVERY
    let username = format!("[Webhook] {name}");
    let timestamp = config::messages::timestamp();
    let mut entries: Vec<_> = payload.messages.iter().map(|text| (text.as_str(), None)).collect();
    entries.extend(attachments.iter().map(|(attachment, hash)| (attachment.filename.as_str(), Some(*hash))));

    let mut ids = config::messages::store_webhook(&username, timestamp, &entries, limit, |committed|
    {
        for (hash, file) in pending
        {
            if file.commit()? { committed.push(hash); }
        }

        Ok(())
    }).map_err(storage_error)?;

    //BUILD THE LOBBY PACKETS
    let colors = config::users::colors(&username);
    let mut packets: Vec<_> = payload.messages.into_iter().zip(&mut ids).map(|(text, message_id)| PacketCode::Message
    {
        text,
        username: username.clone(),
        id: u32::MAX as usize,
        message_id,
        colors: colors.clone(),
        channel: Some(None),
        timestamp,
        reply: None,
    }).collect();
    packets.extend(attachments.into_iter().zip(ids).map(|((attachment, hash), message_id)| PacketCode::AttachmentDisplay
    {
        username: username.clone(),
        filename: attachment.filename,
        message_id,
        hash,
        data: Some(attachment.data),
        username_color: colors.username_color,
        channel: Some(None),
        timestamp,
    }));

    //BROADCAST THE MESSAGES
    state.last_post = Some(Instant::now());
    super::send_packets_to_all(packets, None);
    log::info!("Webhook posted to the lobby");

    Ok(())
}
