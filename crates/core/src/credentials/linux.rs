//! Linux: the Secret Service (GNOME Keyring, KWallet, KeePassXC), over the session's D-Bus. MUTHUR never unlocks it: that is
//! a dialog of the desktop, which would appear out of nowhere when a provider reads its secret in the background.
use secret_service::blocking::{Item, SecretService};
use secret_service::{EncryptionType, Error};
use std::collections::HashMap;

pub const NAME: &str = "the Secret Service (your desktop's keyring)";

/// The name of the folder `path`: the case of its letters counts.
pub fn folder_name(path: String) -> String {
    path
}

fn said(e: Error) -> String {
    match e {
        Error::Unavailable => "none runs in this session. Install and start one, e.g. GNOME Keyring or KWallet".into(),
        Error::Locked => "it is locked. Unlock it and try again".into(),
        Error::NoResult => "it has no default keyring. Create one in its settings".into(),
        e => e.to_string(),
    }
}

fn connect() -> Result<SecretService<'static>, String> {
    SecretService::connect(EncryptionType::Dh).map_err(said)
}

fn names<'a>(home: &'a str, setting: &'a str) -> HashMap<&'a str, &'a str> {
    HashMap::from([("application", "muthur"), ("home", home), ("setting", setting)])
}

fn find<'a>(s: &'a SecretService<'_>, home: &str, setting: &str) -> Result<Option<Item<'a>>, String> {
    let mut found = s.search_items(names(home, setting)).map_err(said)?;
    if found.unlocked.is_empty() && !found.locked.is_empty() {
        return Err(said(Error::Locked));
    }
    Ok(found.unlocked.pop())
}

pub fn write(home: &str, setting: &str, secret: &[u8]) -> Result<(), String> {
    put(home, setting, secret).map_err(|e| format!("{e}. Nothing was saved"))
}

fn put(home: &str, setting: &str, secret: &[u8]) -> Result<(), String> {
    let s = connect()?;
    let keyring = s.get_default_collection().map_err(said)?;
    keyring.ensure_unlocked().map_err(said)?;
    keyring.create_item(&format!("MUTHUR: {setting}"), names(home, setting), secret, true, "text/plain").map(drop).map_err(said)
}

pub fn read(home: &str, setting: &str) -> Result<Option<Vec<u8>>, String> {
    let s = connect()?;
    let found = find(&s, home, setting)?.map(|i| i.get_secret().map_err(said)).transpose();
    found
}

pub fn delete(home: &str, setting: &str) -> Result<(), String> {
    let s = connect()?;
    let done = find(&s, home, setting)?.map_or(Ok(()), |i| i.delete().map_err(said));
    done
}
