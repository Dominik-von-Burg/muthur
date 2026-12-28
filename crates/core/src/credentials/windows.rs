//! Windows Credential Manager: generic credentials of this user on this computer, encrypted by Windows.
//!
//! When other programs change entries of their own at the same moment, Windows can answer for this one as it was before, up to
//! a quarter of a second long and also after it already answered right. Now and then the change is undone for good. So a
//! change counts when the right answer holds (`keep`), and is made again when the wrong one does.
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
use windows_sys::Win32::Security::Credentials::{CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC};

pub const NAME: &str = "Windows Credential Manager";

/// The name of the folder `path`: one folder whatever the case of its letters.
pub fn folder_name(path: String) -> String {
    path.to_lowercase()
}

struct Times {
    /// The right answer must hold this long.
    holds: Duration,
    /// After this long with a wrong answer the change is made again.
    again: Duration,
    /// Then the user is told.
    limit: Duration,
}

const TIMES: Times = Times { holds: Duration::from_millis(250), again: Duration::from_millis(300), limit: Duration::from_secs(4) };
const PAUSE: Duration = Duration::from_millis(5);

type Answer = Result<Option<Vec<u8>>, String>;

/// Make a change and see that it stays: `read` answers `want`. Err: it could not be made at all, or what the store said last.
fn keep(t: &Times, want: Option<&[u8]>, mut change: impl FnMut() -> Result<(), String>, mut read: impl FnMut() -> Answer) -> Result<(), String> {
    change().map_err(|e| format!("{e}. Nothing was changed"))?;
    let start = Instant::now();
    // whether the answer is right, and since when
    let (mut right, mut since) = (false, start);
    loop {
        let answer = read();
        let now = Instant::now();
        let is = answer.as_ref().is_ok_and(|a| a.as_deref() == want);
        if is != right {
            (right, since) = (is, now);
        }
        if right && now - since >= t.holds {
            return Ok(());
        }
        if now - start >= t.limit {
            return Err(match answer {
                Err(e) => format!("it took the change, but does not say what it keeps now: {e}. Try again"),
                Ok(_) if right => "it took the change, but its answers kept changing. Try again".into(),
                Ok(None) => "it took the secret, but says that it has none. Enter it again".into(),
                Ok(Some(_)) if want.is_none() => "it still has the secret. Remove it again".into(),
                Ok(Some(_)) => "it took the new secret, but still has another one. Enter it again".into(),
            });
        }
        if !right && now - since >= t.again {
            // one that is refused now shows in the answers
            change().ok();
            since = Instant::now();
        }
        std::thread::sleep(PAUSE);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn target(home: &str, setting: &str) -> Vec<u16> {
    wide(&format!("muthur:{home}:{setting}"))
}

/// Ok(false): there is no such entry.
fn done(ok: i32) -> Result<bool, String> {
    // SAFETY: reads this thread's last error, right after the call that set it.
    match (ok != 0, unsafe { GetLastError() }) {
        (true, _) => Ok(true),
        (false, ERROR_NOT_FOUND) => Ok(false),
        (false, code) => Err(std::io::Error::from_raw_os_error(code as i32).to_string()),
    }
}

pub fn write(home: &str, setting: &str, secret: &[u8]) -> Result<(), String> {
    keep(&TIMES, Some(secret), || put(home, setting, secret), || read(home, setting))
}

fn put(home: &str, setting: &str, secret: &[u8]) -> Result<(), String> {
    let (mut target, mut user) = (target(home, setting), wide("muthur"));
    let c = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: secret.len() as u32,
        CredentialBlob: secret.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: user.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: every pointer in `c` is to a buffer that lives until the call returns, which only reads them.
    done(unsafe { CredWriteW(&c, 0) })?.then_some(()).ok_or_else(|| "it did not take the entry".into())
}

pub fn read(home: &str, setting: &str) -> Result<Option<Vec<u8>>, String> {
    let mut found: *mut CREDENTIALW = null_mut();
    // SAFETY: the name ends with 0; `found` is written only on success.
    if !done(unsafe { CredReadW(target(home, setting).as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) })? {
        return Ok(None);
    }
    // SAFETY: on success `found` is one valid entry whose blob has the length it says (null when empty). It is freed once.
    unsafe {
        let c = &*found;
        let secret = if c.CredentialBlob.is_null() { vec![] } else { std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec() };
        CredFree(found.cast());
        Ok(Some(secret))
    }
}

pub fn delete(home: &str, setting: &str) -> Result<(), String> {
    keep(&TIMES, None, || remove(home, setting), || read(home, setting))
}

fn remove(home: &str, setting: &str) -> Result<(), String> {
    // SAFETY: the name ends with 0.
    done(unsafe { CredDeleteW(target(home, setting).as_ptr(), CRED_TYPE_GENERIC, 0) }).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const FAST: Times = Times { holds: Duration::from_millis(40), again: Duration::from_millis(60), limit: Duration::from_millis(600) };

    /// `keep` against a store that says, `ms` after the change number `n`, what `says(n, ms)` is. Returns how many changes it took.
    fn with(want: Option<&str>, says: impl Fn(u32, u128) -> Answer) -> (u32, Result<(), String>) {
        let (n, at) = (Cell::new(0), RefCell::new(Instant::now()));
        let change = || {
            n.set(n.get() + 1);
            *at.borrow_mut() = Instant::now();
            Ok(())
        };
        let r = keep(&FAST, want.map(str::as_bytes), change, || says(n.get(), at.borrow().elapsed().as_millis()));
        (n.get(), r)
    }

    fn some(s: &str) -> Answer {
        Ok(Some(s.into()))
    }

    #[test]
    fn a_change_counts_when_its_answer_holds() {
        assert_eq!(with(Some("new"), |_, _| some("new")), (1, Ok(())));
        assert_eq!(with(Some("new"), |_, ms| some(if ms < 20 { "old" } else { "new" })), (1, Ok(())), "late");
        assert_eq!(with(Some("new"), |_, ms| some(if (10..30).contains(&ms) { "old" } else { "new" })), (1, Ok(())), "right, wrong, right");
        // right at first and then undone for good: made again
        assert_eq!(with(None, |n, ms| if n == 1 && ms > 10 { some("old") } else { Ok(None) }), (2, Ok(())));
        assert_eq!(with(Some("new"), |n, _| if n < 3 { Ok(None) } else { some("new") }), (3, Ok(())));
    }

    #[test]
    fn a_change_that_does_not_hold_is_an_error_that_says_what_is_true() {
        for (want, says, text) in [
            (Some("hush-new"), some("hush-old"), "still has another one"),
            (Some("hush-new"), Ok(None), "says that it has none"),
            (None, some("hush-old"), "still has the secret"),
            (None, Err("no answer".into()), "does not say what it keeps now: no answer"),
        ] {
            let (n, r) = with(want, |_, _| says.clone());
            let e = r.unwrap_err();
            assert!(n > 1 && e.contains(text) && !e.contains("hush") && !e.contains("Nothing"), "{e}");
        }
        let e = keep(&FAST, None, || Err("no access".into()), || panic!("not asked")).unwrap_err();
        assert_eq!(e, "no access. Nothing was changed");
    }
}
