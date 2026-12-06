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

//! # Account Store
//!
//! Registered accounts in `server_users.toml`, one table per username:
//!
//! ```toml
//! [alice]
//! id = 0
//! password = "$argon2id$..."
//! role = "owner"
//! username_color = "red"
//! message_color = "none"
//!
//! [alice.profile]
//! bio = ""
//! pronouns = ""
//! website = ""
//! status = ""
//! online_status = true
//! avatar = ""
//! ```
//!
//! The profile lives in its own subtable so that nothing reading or writing a profile can reach
//! the password hash. Missing profile fields read as empty strings, and a missing online
//! status reads as `true`.

use std::
{
    io,
    path::Path,
};

use toml_edit::
{
    DocumentMut,
    Item,
    Table,
    Value,
};

use crate::
{
    colors,
    consts,
    misc,
    role::Role,
    network::codes::
    {
        MessageColors,
        UserProfile,
    },
};

/// Tracks an account rename until both histories are saved.
const RENAME_FROM_KEY: &str = "rename_from";  //PENDING HISTORY MIGRATION
/// The key an account's id is stored under.
const ID_KEY: &str = "id";                    //THE ACCOUNT'S STABLE NUMBER
/// The color keys, username color first.
const COLOR_KEYS: [&str; 2] = ["username_color", "message_color"]; //THE COLORS AS server_users.toml SPELLS THEM
/// The subtable a profile sits in.
const PROFILE_TABLE: &str = "profile";        //THE SUBTABLE A PROFILE SITS IN, APART FROM THE CREDENTIALS
/// The typed profile fields, in [`UserProfile::KEYS`] order.
const PROFILE_KEYS: [&str; 4] = UserProfile::KEYS; //THE PROFILE AS server_users.toml SPELLS IT
/// The profile key holding the avatar's hash.
const AVATAR_KEY: &str = "avatar";            //THE PICTURE'S HASH, WHICH IS NOT A TYPED FIELD
/// The profile key holding the online status.
const ONLINE_STATUS_KEY: &str = UserProfile::ONLINE_STATUS_KEY; //WHETHER OTHERS SEE THE ACCOUNT ONLINE

/// Reads one top-level string field of an account.
fn user_field(username: &str, key: &str) -> Option<String> //READ ONE FIELD OF username
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |users| users.get(username)?
        .as_table_like()?.get(key)?.as_str().map(str::to_string))
}

/// Reads one top-level integer field of an account.
fn user_integer(username: &str, key: &str) -> Option<i64> //READ ONE INTEGER FIELD OF username
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |users| users.get(username)?
        .as_table_like()?.get(key)?.as_integer())
}

/// Reads one profile field of an account.
fn profile_field(username: &str, key: &str) -> Option<String> //READ ONE PROFILE FIELD OF username
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |users| users.get(username)?
        .as_table_like()?.get(PROFILE_TABLE)?.as_table_like()?.get(key)?.as_str().map(str::to_string))
}

/// Reads one boolean profile field of an account.
fn profile_boolean(username: &str, key: &str) -> Option<bool> //READ ONE TOGGLE OF username
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |users| users.get(username)?
        .as_table_like()?.get(PROFILE_TABLE)?.as_table_like()?.get(key)?.as_bool())
}

/// Writes a top-level field of an existing account.
fn write_user_field(username: &str, key: &str, value: Value) //WRITE ONE FIELD OF username TO server_users.toml
{
    super::with_cached_mut(&super::config_path(consts::SERVER_USERS_CONFIG), |doc|
    {
        if let Some(user) = doc.get_mut(username).and_then(Item::as_table_like_mut)
        {
            user.insert(key, Item::Value(value));
        }
    });
}

/// Writes a profile field of an existing account.
fn write_profile_field(username: &str, key: &str, value: Value) //WRITE ONE PROFILE FIELD TO server_users.toml
{
    super::with_cached_mut(&super::config_path(consts::SERVER_USERS_CONFIG), |doc|
    {
        let Some(user) = doc.get_mut(username).and_then(Item::as_table_like_mut) else { return; };

        user.get_mut(PROFILE_TABLE).and_then(Item::as_table_like_mut)
            .expect("Profile entry is not a table").insert(key, Item::Value(value));
    });
}

/// Returns the id a new account should get: one past the highest id in use.
fn next_id(doc: &DocumentMut) -> usize //THE NEXT FREE ACCOUNT ID
{
    doc.as_table().iter()
        .filter_map(|(_, user)| user.as_table_like()?.get(ID_KEY)?.as_integer())
        .max()
        .map_or(0, |id| id as usize + 1)
}

/// Returns the number of registered accounts.
pub fn len() -> usize //COUNT USERS
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |users| users.len())
}

/// Returns every registered username.
pub fn all() -> Vec<String> //RETURN EVERY REGISTERED USERNAME
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |users| users.iter()
        .map(|(username, _)| username.to_string()).collect())
}

/// Returns the stable id of an account.
pub fn id(username: &str) -> Option<usize> //RETURN THE ID OF username
{
    usize::try_from(user_integer(username, ID_KEY)?).ok()
}

/// Returns the username an account id belongs to.
pub fn username(id: usize) -> Option<String> //RETURN THE USERNAME HOLDING id
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |users| users.iter()
        .find(|(_, entry)| entry.as_table_like()
            .and_then(|user| user.get(ID_KEY))
            .and_then(Item::as_integer)
            .and_then(|value| usize::try_from(value).ok()) == Some(id))
        .map(|(username, _)| username.to_string()))
}

/// Returns the password hash of an account.
pub fn password(username: &str) -> Option<String> //RETURN PASSWORD HASH OF username
{
    user_field(username, "password")
}

/// Returns the role of an account; `None` for an unknown user or an unrecognised role.
pub fn role(username: &str) -> Option<Role> //RETURN ROLE OF username
{
    user_field(username, "role")?.parse().ok()
}

/// Returns the chat colors of an account; a missing or unknown color reads as none.
pub fn colors(username: &str) -> MessageColors //RETURN COLORS OF username
{
    let mut codes = COLOR_KEYS.iter().map(|key| user_field(username, key).as_deref().and_then(colors::code));

    MessageColors
    {
        username_color: codes.next().flatten(),
        message_color: codes.next().flatten(),
    }
}

/// Returns the full profile of an account, avatar and role included.
pub fn profile(username: &str) -> UserProfile //RETURN PROFILE OF username
{
    let mut fields = PROFILE_KEYS.iter().map(|key| profile_field(username, key).unwrap_or_default());

    UserProfile
    {
        bio: fields.next().unwrap_or_default(),
        pronouns: fields.next().unwrap_or_default(),
        website: fields.next().unwrap_or_default(),
        status: fields.next().unwrap_or_default(),
        online_status: online_status(username),
        avatar: avatar(username),
        role: role(username).unwrap_or_default(),
    }
}

/// Returns whether an account is shown as online to others; a missing key reads as `true`.
pub fn online_status(username: &str) -> bool //WHETHER THE ACCOUNT IS LISTED AS ONLINE
{
    profile_boolean(username, ONLINE_STATUS_KEY).unwrap_or(true)
}

/// Returns the avatar hash of an account, if one is set.
pub fn avatar(username: &str) -> Option<[u8; 32]> //RETURN username's PICTURE
{
    misc::unhex(&profile_field(username, AVATAR_KEY)?)
}

/// Sets or clears the avatar of an account.
pub fn set_avatar(username: &str, hash: Option<&[u8; 32]>) //STORE username's PICTURE
{
    write_profile_field(username, AVATAR_KEY, hash.map(|hash| misc::hex(hash)).unwrap_or_default().into());
}

/// Returns whether any account uses `hash` as its avatar.
pub fn names_avatar(hash: &[u8; 32]) -> bool //DOES ANY ACCOUNT NAME THIS PICTURE?
{
    all().iter().any(|username| avatar(username).as_ref() == Some(hash))
}

/// Returns every avatar hash any account uses.
pub fn avatars() -> Vec<[u8; 32]> //EVERY PICTURE THE ACCOUNTS NAME
{
    all().iter().filter_map(|username| avatar(username)).collect()
}

//STORE username's TYPED FIELDS - THE PICTURE IS SET BY AN UPLOAD, NOT BY A SAVE
/// Stores the typed profile fields and the online status; the avatar and role are left untouched.
pub fn set_profile(username: &str, profile: &UserProfile)
{
    for (key, value) in PROFILE_KEYS.iter().zip(profile.fields())
    {
        write_profile_field(username, key, value.into());
    }

    write_profile_field(username, ONLINE_STATUS_KEY, profile.online_status.into());
}

//STORE ONE OF username's COLORS, BY NAME
/// Stores one of an account's colors, by name.
///
/// # Parameters
/// - `username`: The account.
/// - `username_color`: `true` for the username color, `false` for the message color.
/// - `code`: The wire color code; an unknown code is stored as `"none"`.
pub fn set_color(username: &str, username_color: bool, code: u8)
{
    let key = COLOR_KEYS[usize::from(!username_color)];

    write_user_field(username, key, colors::name(Some(code)).into());
}

/// Stores a new role for an account.
pub fn set_role(username: &str, role: Role) //STORE A NEW ROLE FOR username
{
    write_user_field(username, "role", role.name().into());
}

/// Stores a new password hash for an account.
pub fn set_password(username: &str, hash: &str) //SET USER PASSWORD
{
    write_user_field(username, "password", hash.into());
}

/// Registers a new account with empty colors and profile if the username is available.
///
/// The first account on a server becomes its [`Role::Owner`].
///
/// # Returns
/// The new account's role, or `None` if the username is already registered.
pub fn add(username: &str, hash: &str) -> Option<Role>
{
    super::with_cached_mut(&super::config_path(consts::SERVER_USERS_CONFIG), |doc|
    {
        if doc.get(username).is_some() { return None; }

        let id = next_id(doc);
        let users = doc.as_table_mut();
        let role = if users.is_empty() { Role::Owner } else { Role::User };

        let mut user = Table::new();
        user.insert(ID_KEY, Item::Value((id as i64).into()));
        user.insert("password", Item::Value(hash.into()));
        user.insert("role", Item::Value(role.name().into()));

        for key in COLOR_KEYS
        {
            user.insert(key, Item::Value(colors::NONE.into()));
        }

        let mut profile = Table::new();
        for key in PROFILE_KEYS
        {
            profile.insert(key, Item::Value("".into()));
        }

        profile.insert(ONLINE_STATUS_KEY, Item::Value(true.into()));
        profile.insert(AVATAR_KEY, Item::Value("".into()));
        user.insert(PROFILE_TABLE, Item::Table(profile));
        users.insert(username, Item::Table(user));

        Some(role)
    })
}

/// Moves an account to an unused username, preserving its full record.
pub(super) fn rename(old_username: &str, username: &str, id: usize) -> bool
{
    let path = super::config_path(consts::SERVER_USERS_CONFIG);
    let mut cache = super::CONFIG_CACHE.lock().unwrap();
    let cached = super::load(&mut cache, &path);

    //CHECK THE TARGET NAME AND ORIGINAL ACCOUNT ID
    if cached.doc.get(username).is_some() ||
        cached.doc.get(old_username).and_then(Item::as_table_like)
            .and_then(|user| user.get(ID_KEY)).and_then(Item::as_integer)
            .and_then(|value| usize::try_from(value).ok()) != Some(id)
    {
        return false;
    }

    //MOVE THE RECORD AND MARK HISTORY FOR MIGRATION
    let mut document = cached.doc.clone();
    let users = document.as_table_mut();
    let mut user = users.remove(old_username).expect("Account record missing");
    user.as_table_like_mut().expect("Invalid account record")
        .insert(RENAME_FROM_KEY, Item::Value(old_username.into()));
    users.insert(username, user);

    if let Err(error) = save_users(&path, cached, document)
    {
        log::warn!("Failed to save account rename: {}", error.kind());
        return false;
    }

    true
}

//PERSIST THE ACCOUNT TABLE BEFORE UPDATING THE CACHE
fn save_users(path: &str, cached: &mut super::Cached, document: DocumentMut) -> io::Result<()>
{
    super::write_atomic(Path::new(path), document.to_string().as_bytes())?;

    cached.doc = document;
    cached.stamp = super::stamp(path);

    Ok(())
}

/// Returns unfinished renames as pairs of old and new names.
pub(super) fn pending_renames() -> Vec<(String, String)>
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |doc|
    {
        doc.iter().filter_map(|(username, user)|
        {
            let previous = user.as_table_like()?.get(RENAME_FROM_KEY)?.as_str()?;

            Some((previous.to_owned(), username.to_owned()))
        }).collect()
    })
}

/// Clears the recovery marker after history migration.
pub(super) fn finish_rename(username: &str)
{
    let path = super::config_path(consts::SERVER_USERS_CONFIG);
    let mut cache = super::CONFIG_CACHE.lock().unwrap();
    let cached = super::load(&mut cache, &path);

    let mut document = cached.doc.clone();
    document.get_mut(username).and_then(Item::as_table_like_mut)
        .expect("Renamed account record missing").remove(RENAME_FROM_KEY);

    save_users(&path, cached, document).expect("Completing account rename failed");
}

/// Deletes an account.
pub fn remove(username: &str) //DELETE username's ENTRY
{
    super::with_cached_mut(&super::config_path(consts::SERVER_USERS_CONFIG), |doc| { doc.as_table_mut().remove(username); });
}

/// Returns whether an account with this username exists.
pub fn contains(key: &str) -> bool //CHECK IF server_users.toml contains
{
    super::with_cached(&super::config_path(consts::SERVER_USERS_CONFIG), |users| users.get(key).is_some())
}
