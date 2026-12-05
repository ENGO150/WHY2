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

//! The server's TOML webhook registry.

use std::
{
    collections::{ BTreeMap, BTreeSet },
    fs,
    path::Path,
    io::
    {
        self,
        Error,
        ErrorKind,
    },
};

use serde::{ Deserialize, Serialize };
use toml_edit::{ de, ser };

use crate::consts;

//STRUCTS
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Hook
{
    pub(crate) id: u64,
    pub(crate) token_hash: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredHooks
{
    List(Vec<Hook>),
    Single(Hook),
}

//TYPES
pub(crate) type Hooks = BTreeMap<String, Vec<Hook>>;

//FUNCTIONS
pub(crate) fn valid_name(name: &str) -> bool
{
    !name.is_empty() && name.len() <= consts::MAX_WEBHOOK_NAME_BYTES &&
        name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

/// Loads the webhook registry.
pub(crate) fn load() -> io::Result<Hooks>
{
    //READ THE REGISTRY
    let path = super::config_path(consts::SERVER_WEBHOOKS_CONFIG);
    let stored: BTreeMap<String, StoredHooks> = match fs::read_to_string(&path)
    {
        Ok(data) => de::from_str(&data)
            .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid webhook registry TOML"))?,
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

    Ok(hooks)
}

/// Saves the webhook registry.
pub(crate) fn save(hooks: &Hooks) -> io::Result<()>
{
    let path = super::config_path(consts::SERVER_WEBHOOKS_CONFIG);
    let data = ser::to_string_pretty(hooks).map_err(|_| Error::other("could not encode webhook registry"))?;
    super::write_atomic(Path::new(&path), data.as_bytes())
}
