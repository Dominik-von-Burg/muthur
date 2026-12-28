//! The secrets of the providers. They are kept in the credential store of the operating system and nowhere else: not in
//! projects.yaml, not in MUTHUR's saved state. Without a usable store nothing is saved; there is no second place.
//!
//! The user enters one in the app (`desktop::Instruction::SetSecret`). The provider it belongs to reads it (`secret`). Nothing
//! else does, and no command of `mu` can: what is told about a secret is only whether there is one.
use crate::provider::{self, Provider};
use crate::{paths, refuse};
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

#[cfg(windows)]
#[path = "credentials/windows.rs"]
mod store;
#[cfg(not(windows))]
#[path = "credentials/linux.rs"]
mod store;

/// More than any token has, and what every store takes.
const MAX: usize = 2500;
/// How often the user entered or removed a secret: by MUTHUR folder (`home_id`) and provider.
static CHANGES: Mutex<BTreeMap<(String, String), u64>> = Mutex::new(BTreeMap::new());
const HIDDEN: &str = "(a secret: not shown)";

/// A secret on its way to or from the store. Printing it or turning it into JSON gives a remark instead.
#[derive(Clone, Deserialize)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: String) -> Secret {
        Secret(s)
    }
    /// The secret itself, for the call to the provider's service. Never for a message, a log or an argument of a program.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(HIDDEN)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(HIDDEN)
    }
}

/// Which MUTHUR folder a secret belongs to: two installs never share one.
fn home_id(home: &Path) -> String {
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let name = store::folder_name(paths::display(&home));
    format!("{:x}", Sha256::digest(name.as_bytes()))[..16].to_string()
}

/// The name of `field`'s entry. Err: `p` has no such secret.
fn entry(p: &(impl Provider + ?Sized), field: &str) -> Result<String, String> {
    match provider::field(p, field) {
        Some(f) if f.secret() => Ok(format!("{}.{field}", p.id())),
        Some(_) => Err(refuse(format!("{field} of {} is not a secret", p.name()))),
        None => Err(refuse(format!("{} has no setting '{field}'", p.name()))),
    }
}

fn failed(e: String) -> String {
    format!("{} cannot be used: {e}", store::NAME)
}

/// The secret in `field` of `p`; None: the user entered none.
pub fn secret(home: &Path, p: &(impl Provider + ?Sized), field: &str) -> Result<Option<Secret>, String> {
    let found = store::read(&home_id(home), &entry(p, field)?).map_err(failed)?;
    found.map(|b| String::from_utf8(b).map(Secret).map_err(|_| failed(format!("the entry for {field} of {} is damaged: enter it again", p.name())))).transpose()
}

/// Another number than before: a secret of provider `id` was entered or removed.
pub(crate) fn changes(home: &Path, id: &str) -> u64 {
    CHANGES.lock().unwrap_or_else(|e| e.into_inner()).get(&(home_id(home), id.into())).copied().unwrap_or_default()
}

pub(crate) fn changed(home: &Path, id: &str) {
    *CHANGES.lock().unwrap_or_else(|e| e.into_inner()).entry((home_id(home), id.into())).or_default() += 1;
    crate::channel::wake();
}

/// Keep `value` as the secret in `field` of provider `id`, or remove it (None).
pub fn put(home: &Path, id: &str, field: &str, value: Option<&Secret>) -> Result<(), String> {
    let p = provider::find(id)?;
    let (folder, entry) = (home_id(home), entry(p, field)?);
    let Some(value) = value else { return store::delete(&folder, &entry).map(|()| changed(home, id)).map_err(failed) };
    let f = provider::field(p, field).ok_or("no such setting")?;
    let parsed = f.parse(value.expose()).map_err(|e| refuse(format!("{} {e}. Nothing was saved", f.label)))?;
    let text = parsed.as_str().unwrap_or_default();
    if text.len() > MAX {
        return Err(refuse(format!("{} is too long. Nothing was saved", f.label)));
    }
    store::write(&folder, &entry, text.as_bytes()).map(|()| changed(home, id)).map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Field, Icon, Kind};

    struct Made;
    impl Provider for Made {
        fn id(&self) -> &'static str {
            "made"
        }
        fn name(&self) -> &'static str {
            "Made up"
        }
        fn icon(&self) -> Icon {
            Icon { png: &[], tint: false }
        }
        fn settings(&self) -> &'static [Field] {
            const F: &[Field] = &[Field::new("token", "Token", "", Kind::Secret), Field::new("text", "Text", "", Kind::Text)];
            F
        }
    }

    /// The Windows store can lose changes that are made at the same time (`credentials/windows.rs`).
    #[test]
    #[cfg(windows)]
    fn entries_changed_at_the_same_time_are_all_kept() {
        let home = &format!("test{}", std::process::id());
        std::thread::scope(|s| {
            for n in 0..3 {
                s.spawn(move || {
                    let entry = &format!("made.at_once_{n}");
                    // who hears of a change reads it on another thread
                    let seen = || std::thread::scope(|s| s.spawn(|| store::read(home, entry)).join().unwrap());
                    for _ in 0..3 {
                        for text in ["one", "two"] {
                            store::write(home, entry, text.as_bytes()).unwrap();
                            assert_eq!(seen().unwrap().as_deref(), Some(text.as_bytes()));
                        }
                        store::delete(home, entry).unwrap();
                        assert_eq!(seen(), Ok(None));
                    }
                });
            }
        });
    }

    /// A session that MUTHUR started has the user's live folder in MU_HOME, and a test may forget to name its own.
    /// `crates/.cargo/config.toml` replaces it for whatever Cargo starts: state files and the names of secrets both follow it.
    #[test]
    fn no_test_can_reach_the_live_home() {
        let ours = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("target").join("test-home");
        let home = crate::status::find_home();
        assert_eq!(paths::display(&home), paths::display(&ours), "run the tests with Cargo from crates/");
        assert!(crate::status::state_dir(&home).starts_with(&home), "MU_STATE_DIR names another state folder");
        assert_eq!(home_id(&home), home_id(&ours));
    }

    /// The real store of this computer, under names that only this test uses.
    #[test]
    fn a_secret_is_kept_by_the_operating_system_for_one_folder() {
        let made = |n: &str| {
            let d = std::env::temp_dir().join(format!("mu-secret-{n}-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let (a, b) = (made("a"), made("b"));
        let id = home_id(&a);
        if let (false, Err(e)) = (cfg!(windows), store::write(&id, "made.token", b"x")) {
            // a computer without a keyring: said, and nothing kept elsewhere
            assert!(failed(e.clone()).contains("Secret Service") && !e.is_empty(), "{e}");
            return;
        }
        assert!(secret(&a, &Made, "text").is_err() && secret(&a, &Made, "nope").is_err());
        for s in ["hush-1", "h\u{fc}sh-2", &"x".repeat(MAX)] {
            store::write(&id, "made.token", s.as_bytes()).unwrap();
            assert_eq!(secret(&a, &Made, "token").unwrap().unwrap().expose(), s);
        }
        assert!(secret(&b, &Made, "token").unwrap().is_none(), "another folder");
        store::delete(&id, "made.token").unwrap();
        assert!(secret(&a, &Made, "token").unwrap().is_none());
        store::delete(&id, "made.token").unwrap();
        assert!(std::fs::read_dir(&a).unwrap().next().is_none(), "nothing in the folder itself");
        for d in [a, b] {
            std::fs::remove_dir_all(d).ok();
        }
    }

    #[test]
    fn a_secret_shows_itself_nowhere() {
        let s = Secret::new("hush".into());
        assert_eq!((format!("{s:?}"), serde_json::to_string(&s).unwrap()), (HIDDEN.to_string(), format!("\"{HIDDEN}\"")));
        let all = crate::desktop::Instruction::SetSecret { provider: "p".into(), setting: "s".into(), value: Some(s) };
        assert!(!serde_json::to_string(&all).unwrap().contains("hush"));
    }
}
