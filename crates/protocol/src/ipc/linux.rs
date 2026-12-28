//! A Unix domain socket. Its folder lets in this user alone (`/run/user/<uid>`, which the system makes at login; without it a
//! folder of our own under /tmp). Both ends also ask the kernel who the other one is, and talk to the same user only.
//!
//! The place does not depend on environment variables: hooks run in an environment of the agent CLI's making.
use super::{workspace_key, CallError};
use rustix::net::{recv, sockopt::socket_peercred, RecvFlags};
use std::fs::{DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn me() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// A folder (not a link to one) that belongs to this user and that nobody else can enter.
fn private(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == me() && m.mode() & 0o077 == 0)
}

/// The folder for the sockets, and whether it is there and safe.
fn folder() -> (PathBuf, bool) {
    let run = PathBuf::from(format!("/run/user/{}", me()));
    if private(&run) {
        return (run, true);
    }
    let own = PathBuf::from(format!("/tmp/muthur-{}", me()));
    let safe = private(&own);
    (own, safe)
}

fn socket(folder: &Path, home: &Path) -> PathBuf {
    folder.join(format!("muthur-{}.sock", workspace_key(home)))
}

/// The process at the other end, if it is of the same user. The kernel noted it when the connection was made.
fn same_user(s: &UnixStream) -> io::Result<Option<u32>> {
    let c = socket_peercred(s)?;
    // 0 for a process that this one cannot see
    Ok((c.uid.as_raw() == me()).then(|| c.pid.as_raw_nonzero().get() as u32))
}

pub struct Connection {
    stream: UnixStream,
    /// When the work of `within` must be done.
    until: Option<Instant>,
    peer: Option<u32>,
}

impl Connection {
    pub(super) fn open(home: &Path) -> Result<Connection, CallError> {
        let refused = |e: io::Error| CallError::Refused(format!("Cannot connect to MUTHUR: {e}. Nothing was sent."));
        let other = || CallError::Refused("Another user's program answers in MUTHUR's place. Nothing was sent.".into());
        let (dir, safe) = folder();
        if !safe {
            return Err(if dir.symlink_metadata().is_ok() { other() } else { CallError::NotRunning });
        }
        let stream = match UnixStream::connect(socket(&dir, home)) {
            Ok(s) => s,
            // refused: a socket whose service is gone
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => return Err(CallError::NotRunning),
            Err(e) => return Err(refused(e)),
        };
        let peer = same_user(&stream).map_err(refused)?.ok_or_else(other)?;
        Ok(Connection { stream, until: None, peer: Some(peer) })
    }

    /// Who is at the other end, for the service.
    pub fn caller(&self) -> io::Result<Caller> {
        Ok(Caller { socket: self.stream.try_clone()?.into(), pid: self.peer })
    }

    /// Do `work` on the connection, and break it off after `time`.
    pub(super) fn within<T>(&mut self, time: Option<Duration>, work: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        self.until = time.map(|t| Instant::now() + t);
        let out = work(self);
        self.until = None;
        out.map_err(|e| match time {
            Some(t) if e.kind() == io::ErrorKind::TimedOut => io::Error::new(e.kind(), format!("nothing came within {} s", t.as_secs())),
            _ => e,
        })
    }

    /// What is left of the time, for one read or write. None: no limit.
    fn left(&self) -> io::Result<Option<Duration>> {
        let Some(until) = self.until else { return Ok(None) };
        until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).map(Some).ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}

/// A read or write that ran out of its time says "would block".
fn late(e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::WouldBlock {
        io::ErrorKind::TimedOut.into()
    } else {
        e
    }
}

/// The process that connected, as the kernel knows it.
pub struct Caller {
    socket: OwnedFd,
    pid: Option<u32>,
}

impl Caller {
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// It still waits for its answer.
    pub fn there(&self) -> bool {
        // looks without taking anything: nothing at all is the end of the connection
        match recv(&self.socket, &mut [0u8; 1][..], RecvFlags::PEEK | RecvFlags::DONTWAIT) {
            Ok((_, n)) => n > 0,
            Err(e) => e == rustix::io::Errno::AGAIN || e == rustix::io::Errno::INTR,
        }
    }
}

impl Read for Connection {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.left()?)?;
        self.stream.read(b).map_err(late)
    }
}

impl Write for Connection {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.left()?)?;
        self.stream.write(b).map_err(late)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The one endpoint of a workspace. The lock next to the socket says whose it is: a socket stays behind when its process is
/// killed, the lock does not.
pub struct Listener {
    listener: UnixListener,
    path: PathBuf,
    _lock: File,
}

impl Listener {
    /// Err: also when somebody else holds the name already.
    pub fn bind(home: &Path) -> io::Result<Listener> {
        let (dir, safe) = folder();
        if !safe {
            match DirBuilder::new().mode(0o700).create(&dir) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ if private(&dir) => {}
                _ => return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} is not a private folder of this user", dir.display()))),
            }
        }
        let path = socket(&dir, home);
        let lock = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path.with_extension("lock"))?;
        lock.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => io::ErrorKind::AddrInUse.into(),
            TryLockError::Error(e) => e,
        })?;
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        Ok(Listener { listener, path, _lock: lock })
    }

    pub fn accept(&self) -> io::Result<Connection> {
        loop {
            let (stream, _) = self.listener.accept()?;
            // somebody else gets no answer, not even that this is MUTHUR
            if let Ok(Some(pid)) = same_user(&stream) {
                return Ok(Connection { stream, until: None, peer: Some(pid) });
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // before the lock goes: the next one's socket has the same name
        std::fs::remove_file(&self.path).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::home;
    use super::*;

    /// What the kernel and the file system say. A second user cannot be tried here.
    #[test]
    fn only_this_user_may_connect() {
        let h = home("access");
        let l = Listener::bind(&h).unwrap();
        assert!(private(l.path.parent().unwrap()));
        assert_eq!(std::fs::metadata(&l.path).unwrap().mode() & 0o777, 0o600);
        let c = Connection::open(&h).unwrap();
        assert_eq!(c.peer, Some(std::process::id()));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_socket_left_behind_is_no_service_and_is_replaced() {
        let h = home("left");
        let l = Listener::bind(&h).unwrap();
        let path = l.path.clone();
        drop(l);
        assert!(!path.exists());
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        assert!(matches!(Connection::open(&h), Err(CallError::NotRunning)));
        Listener::bind(&h).unwrap();
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_folder_that_others_can_enter_is_not_private() {
        let h = home("mode");
        std::fs::set_permissions(&h, Permissions::from_mode(0o750)).unwrap();
        assert!(!private(&h));
        std::fs::set_permissions(&h, Permissions::from_mode(0o700)).unwrap();
        assert!(private(&h) && !private(&h.join("none")));
        std::os::unix::fs::symlink(&h, h.join("link")).unwrap();
        assert!(!private(&h.join("link")));
        std::fs::remove_dir_all(&h).ok();
    }
}
