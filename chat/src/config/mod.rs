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

//! # Configuration Store
//!
//! TOML configuration for the client and the server, under the WHY2 configuration directory
//! ([`misc::get_why2_dir`]):
//!
//! - `client.toml` / `server.toml` — the user-facing settings ([`read_config`]).
//! - `server_users.toml` — accounts (`users`).
//! - `server_bans.toml` — bans (`bans`).
//! - `server_webhooks.toml` — lobby webhooks (`webhooks`).
//! - `server_keys.toml` — the client's pinned server identities (`keys`).
//! - `server_messages.bin` — the lobby history (`messages`).
//! - `server_private_messages.bin` — the private history (`private_messages`).
//!
//! # Caching
//! Every file is parsed once and kept in a process-wide cache keyed by path. A read checks the
//! file's modification time and length and reparses only when they changed, so an edit made by
//! hand is still picked up, while our own writes update the stamp and cost no reparse.
//!
//! Missing main configuration settings use the built-in defaults.

//MODULES
#[cfg(feature = "server")]
pub mod users;

#[cfg(feature = "server")]
pub mod bans;

#[cfg(feature = "server")]
pub mod settings;

#[cfg(feature = "server")]
pub(crate) mod webhooks;

#[cfg(feature = "server")]
pub mod messages;

#[cfg(feature = "server")]
pub mod private_messages;

#[cfg(feature = "client_base")]
pub mod keys;

use std::
{
    fmt::Debug,
    path::Path,
    str::FromStr,
    time::SystemTime,
    collections::HashMap,
    io::{ self, Cursor },
    fs::{ self, File },
    sync::{ LazyLock, Mutex }
};

#[cfg(feature = "server")]
use std::io::Write;

#[cfg(all(feature = "server", unix))]
use std::os::unix::fs::OpenOptionsExt;

use toml_edit::
{
    DocumentMut,
    Item,
    Table,
    Value,
};

use crate::{ consts, misc };

//PRIVATE
//STRUCTS
/// A parsed configuration file and the stamp of the file it was parsed from.
struct Cached //A PARSED CONFIG AND THE FILE IT CAME FROM
{
    /// The parsed document.
    doc: DocumentMut,
    /// Modification time and length at the time of parsing.
    stamp: Option<(SystemTime, u64)>,
}

//GLOBAL VARIABLES
static DEFAULT_CONFIG: LazyLock<DocumentMut> = LazyLock::new(||
    get_config().parse().expect("Failed to parse default config"));

/// Every parsed configuration file, keyed by path.
static CONFIG_CACHE: LazyLock<Mutex<HashMap<String, Cached>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

//FUNCTIONS
/// Returns the full path of a file in the configuration directory.
fn config_path(filename: &str) -> String //GET CONFIGURATION PATH
{
    misc::get_why2_dir() + filename
}

/// Returns the built-in default configuration: `client.toml` or `server.toml`, by feature.
fn get_config() -> &'static str //GET CONFIG FROM BINARY
{
    //TODO: FIGURE OUT A BETTER WAY TO USE CONSTANTS
    #[cfg(feature = "client_base")]
    {
        include_str!("./client.toml")
    }

    #[cfg(feature = "server")]
    {
        include_str!("./server.toml")
    }
}

/// Returns a file's modification time and length, used to detect changes.
fn stamp(path: &str) -> Option<(SystemTime, u64)> //FILE FINGERPRINT
{
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

/// Returns the cached document for `path`, reparsing it if the file changed.
///
/// An unreadable stamp keeps whatever is already cached.
///
/// # Panics
/// If the file has to be read and cannot be, or does not parse.
fn load<'a>(cache: &'a mut HashMap<String, Cached>, path: &str) -> &'a mut Cached //CACHE path, REPARSING A FILE THAT CHANGED
{
    let current = stamp(path); //TAKEN BEFORE THE READ, SO A RACE COSTS A REPARSE AND NOT A MISS

    //AN UNREADABLE FILE KEEPS WHAT WE HOLD
    let stale = match cache.get(path)
    {
        Some(cached) => current.is_some() && cached.stamp != current,
        None => true,
    };

    if stale
    {
        let content = fs::read_to_string(path).expect("Failed to read config");
        cache.insert(path.to_string(), Cached { doc: content.parse().expect("Failed to parse config"), stamp: current });
    }

    cache.get_mut(path).expect("Config cache missing")
}

/// Runs `f` over the cached document for `path`.
fn with_cached<F: FnOnce(&DocumentMut) -> R, R>(path: &str, f: F) -> R //READ THE CACHED DOCUMENT IN PLACE
{
    let mut cache = CONFIG_CACHE.lock().unwrap();
    f(&load(&mut cache, path).doc)
}

/// Runs `f` over the cached document for `path`, writes the document back to disk, and returns the callback's result.
///
/// # Panics
/// If the file cannot be written.
fn with_cached_mut<F: FnOnce(&mut DocumentMut) -> R, R>(path: &str, f: F) -> R
{
    let mut cache = CONFIG_CACHE.lock().unwrap();
    let cached = load(&mut cache, path);

    let result = f(&mut cached.doc);

    fs::write(path, cached.doc.to_string()).expect("Saving config failed"); //WRITE
    cached.stamp = stamp(path); //OUR OWN WRITE IS NOT A CHANGE
    result
}

//REPLACE A PERSISTENT FILE
#[cfg(feature = "server")]
fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()>
{
    let temporary = path.with_extension(format!("{:016x}.tmp", rand::random::<u64>()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    options.mode(0o600);

    let mut file = options.open(&temporary)?;

    let result = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);

    let result = result.and_then(|()| fs::rename(&temporary, path));
    if result.is_err()
    {
        let _ = fs::remove_file(temporary);
    }

    result
}

/// Reads one key from a configuration file, using built-in defaults for main settings.
///
/// # Type Parameters
/// - `T`: The type the value is parsed into.
///
/// # Parameters
/// - `filename`: The file, relative to the configuration directory.
/// - `key`: The top-level key.
///
/// # Panics
/// If the value has an unsupported datatype, does not parse as `T`, or has no saved or
/// default value.
fn config_read<T: FromStr>(filename: &str, key: &str) -> T //READ CONFIG
where
    T::Err: Debug,
{
    let path = config_path(filename);

    let value = with_cached(&path, |data|
    {
        let default = || match filename
        {
            consts::CLIENT_CONFIG | consts::SERVER_CONFIG => DEFAULT_CONFIG.get(key),
            _ => None,
        };

        let item = data.get(key).or_else(default).unwrap_or_else(|| panic!("Missing config key: {key}"));

        match item.as_value().expect("Invalid config")
        {
            Value::String(s) => s.value().to_string(),
            Value::Integer(i) => i.value().to_string(),
            Value::Boolean(b) => b.value().to_string(),

            _ => panic!("Unsupported config datatype")
        }
    });

    value.parse::<T>().expect("Parsing config value failed")
}

/// Assigns one key, keeping the comments that decorate the old value.
fn set_value(table: &mut Table, key: &str, value: Value) //ASSIGN ONE KEY, KEEPING THE COMMENTS AROUND IT
{
    if let Some(item) = table.get_mut(key)
    {
        //KEEP THE DEFAULT CONFIG'S TRAILING COMMENT
        let decor = item.as_value().map(|old| old.decor().clone());
        let mut value = value;

        if let Some(decor) = decor { *value.decor_mut() = decor; }

        *item.as_value_mut().expect("Updating config failed") = value;
    } else
    {
        table.insert(key, Item::Value(value));
    }
}

/// Writes a typed value to a configuration file.
#[cfg(feature = "client_base")]
fn config_write_value(filename: &str, key: &str, value: Value) //WRITE TYPED VALUE TO CONFIG
{
    //WRITE
    with_cached_mut(&config_path(filename), |doc| set_value(doc.as_table_mut(), key, value));
}

/// Writes a string value to a configuration file.
#[cfg(feature = "client_base")]
fn config_write(filename: &str, key: &str, value: &str) //WRITE TO CONFIG
{
    config_write_value(filename, key, value.into());
}

//PUBLIC
/// Creates the configuration directory and every file the client or the server needs, if missing.
///
/// The main configuration file is written from the built-in default; the runtime files
/// (accounts, bans, pinned keys) start empty.
///
/// # Panics
/// If a file cannot be created or written.
pub fn init_config() //INITIALIZE CONFIG FILES
{
    misc::check_directory(); //CREATE USER CONFIG DIRECTORY IF MISSING

    {
        let filename =
        {
            #[cfg(feature = "client_base")]
            {
                consts::CLIENT_CONFIG
            }

            #[cfg(feature = "server")]
            {
                consts::SERVER_CONFIG
            }
        };

        let config_path = config_path(filename);
        if !Path::new(&config_path).is_file()
        {
            let mut config_file = File::create(&config_path).expect("Failed to create WHY2 config"); //CREATE CONFIG

            let mut config = Cursor::new(get_config());
            io::copy(&mut config, &mut config_file).expect("Failed writing to config file");
        }

        #[cfg(feature = "server")]
        settings::install_webhook_defaults(&config_path);
    }

    let runtime_paths =
    {
        #[cfg(feature = "client_base")]
        {
            vec![config_path(consts::SERVER_KEYS_CONFIG)]
        }

        #[cfg(feature = "server")]
        {
            vec![config_path(consts::SERVER_USERS_CONFIG), config_path(consts::SERVER_BANS_CONFIG)]
        }
    };

    //CREATE RUNTIME CONFIGS
    for runtime_path in &runtime_paths
    {
        if !Path::new(runtime_path).is_file()
        {
            fs::write(runtime_path, "#*#**#*###**#***###*#").expect("Writing to config failed");
        }
    }
}

/// Reads a key from the main configuration file (`client.toml` or `server.toml`, by feature).
///
/// Reads are cached (see the module documentation), so calling this at every point of use is
/// cheap and always sees the latest saved value.
///
/// # Type Parameters
/// - `T`: The type the value is parsed into.
///
/// # Panics
/// If the value does not parse as `T`, or the key is missing from the built-in default.
pub fn read_config<T: FromStr>(key: &str) -> T //RETURN key FROM TOML CONFIG
where
    T::Err: Debug,
{
    #[cfg(feature = "client_base")]
    {
        config_read(consts::CLIENT_CONFIG, key)
    }

    #[cfg(feature = "server")]
    {
        config_read(consts::SERVER_CONFIG, key)
    }
}

/// Returns the upload ceilings read at server startup.
#[cfg(feature = "server")]
pub fn upload_limits() -> crate::network::codes::UploadLimits
{
    use crate::network::codes::UploadLimits;
    use std::sync::OnceLock;

    static LIMITS: OnceLock<UploadLimits> = OnceLock::new();

    *LIMITS.get_or_init(||
    {
        let bytes = |key| read_config::<u64>(key).checked_mul(consts::MEGABYTE as u64)
            .unwrap_or_else(|| panic!("{key} is too large"));

        UploadLimits
        {
            file: bytes("max_upload_size"),
            attachment: bytes("max_attachment_size"),
            avatar: bytes("max_avatar_size"),
            voice: bytes("max_voice_message_size"),
        }
    })
}

/// Writes a string value to `client.toml`.
#[cfg(feature = "client_base")]
pub fn client_write(key: &str, value: &str) //WRITE TO client.toml
{
    config_write(consts::CLIENT_CONFIG, key, value);
}

/// Writes a boolean value to `client.toml`.
#[cfg(feature = "client_base")]
pub fn client_write_bool(key: &str, value: bool) //WRITE BOOLEAN TO client.toml
{
    config_write_value(consts::CLIENT_CONFIG, key, value.into());
}

/// Writes an integer value to `client.toml`.
#[cfg(feature = "client_base")]
pub fn client_write_int(key: &str, value: i64) //WRITE INTEGER TO client.toml
{
    config_write_value(consts::CLIENT_CONFIG, key, value.into());
}

/// Returns the hash of the server icon, if one is set.
#[cfg(feature = "server")]
pub fn server_icon() -> Option<[u8; 32]> //RETURN THE SERVER'S PICTURE
{
    misc::unhex(fs::read_to_string(config_path(consts::SERVER_ICON_FILE)).ok()?.trim())
}

/// Sets or clears the server icon.
///
/// # Parameters
/// - `hash`: The stored picture to use, or `None` to drop the icon.
#[cfg(feature = "server")]
pub fn set_server_icon(hash: Option<&[u8; 32]>) //STORE THE SERVER'S PICTURE
{
    let path = config_path(consts::SERVER_ICON_FILE);

    match hash
    {
        Some(hash) => fs::write(path, misc::hex(hash)).expect("Saving server icon failed"),
        None => { let _ = fs::remove_file(path); },
    }
}
