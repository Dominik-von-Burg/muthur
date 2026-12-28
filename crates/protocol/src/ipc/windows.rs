//! A named pipe. Its name carries the user and the workspace; its access list lets in this user alone, and Windows turns
//! away callers from another computer. The caller checks in turn that the other end runs as the same user, and does not
//! let it act in the caller's name.
use super::{workspace_key, CallError};
use interprocess::os::windows::named_pipe::{pipe_mode::Bytes, DuplexPipeStream, PipeListener, PipeListenerOptions};
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};
use widestring::U16CString;
use windows_sys::Win32::Foundation::{LocalFree, ERROR_PIPE_BUSY};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, PeekNamedPipe};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::System::IO::CancelIoEx;

/// The other end may learn who calls, and nothing else (SECURITY_IDENTIFICATION).
const IDENTIFY_ONLY: u32 = 0x0001_0000;
/// How long a caller waits for its turn while others connect.
const TURN: Duration = Duration::from_secs(5);
const BUFFER: u32 = 64 * 1024;

fn pipe_name(home: &Path, user: &str) -> String {
    format!(r"\\.\pipe\muthur-{user}-{}", workspace_key(home))
}

/// The user a process runs as, in the text form S-1-5-...; None: this process.
fn user_of(pid: Option<u32>) -> io::Result<String> {
    // SAFETY: every handle that is opened here is owned and closed once. The buffer is aligned for a TOKEN_USER, and the
    // SID it points to lies in the same buffer, which outlives its use. The text is freed after it was copied.
    unsafe {
        let process = match pid {
            Some(pid) => {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if h.is_null() {
                    return Err(io::Error::last_os_error());
                }
                Some(OwnedHandle::from_raw_handle(h))
            }
            None => None,
        };
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process.as_ref().map_or_else(|| GetCurrentProcess(), |p| p.as_raw_handle()), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut buffer = [0u64; 32];
        let mut len = 0;
        if GetTokenInformation(token.as_raw_handle(), TokenUser, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &mut len) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut text = std::ptr::null_mut();
        if ConvertSidToStringSidW((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let sid = widestring::U16CStr::from_ptr_str(text).to_string_lossy();
        LocalFree(text.cast());
        Ok(sid)
    }
}

enum End {
    Caller(File),
    Service(DuplexPipeStream<Bytes>),
}

pub struct Connection(End);

impl Connection {
    pub(super) fn open(home: &Path) -> Result<Connection, CallError> {
        let refused = |e: io::Error| CallError::Refused(format!("Cannot connect to MUTHUR: {e}. Nothing was sent."));
        let me = user_of(None).map_err(refused)?;
        let name = pipe_name(home, &me);
        let until = Instant::now() + TURN;
        let pipe = loop {
            match OpenOptions::new().read(true).write(true).security_qos_flags(IDENTIFY_ONLY).open(&name) {
                Ok(f) => break f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(CallError::NotRunning),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => return Err(refused(e)),
            }
        };
        let mut pid = 0;
        // SAFETY: a call on the open pipe with a local as its out pointer.
        let asked = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) };
        if asked == 0 || user_of(Some(pid)).map_err(refused)? != me {
            return Err(CallError::Refused("Another user's program answers in MUTHUR's place. Nothing was sent.".into()));
        }
        Ok(Connection(End::Caller(pipe)))
    }

    fn handle(&self) -> io::Result<OwnedHandle> {
        match &self.0 {
            End::Caller(f) => f.as_handle().try_clone_to_owned(),
            End::Service(s) => s.as_handle().try_clone_to_owned(),
        }
    }

    /// Who is at the other end, for the service.
    pub fn caller(&self) -> io::Result<Caller> {
        Ok(Caller(self.handle()?))
    }

    /// Do `work` on the connection, and break it off after `time`: a blocked read or write of a pipe has no timeout of its own.
    pub(super) fn within<T>(&mut self, time: Option<Duration>, work: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        let Some(time) = time else { return work(self) };
        let handle = self.handle()?;
        let (done, wait) = channel::<()>();
        let watch = std::thread::spawn(move || {
            let mut left = time;
            let mut late = false;
            // again and again, since the first time may fall between two reads
            while wait.recv_timeout(left) == Err(RecvTimeoutError::Timeout) {
                (left, late) = (Duration::from_millis(20), true);
                // SAFETY: a call on a handle that this thread owns; without a pending read or write it does nothing.
                unsafe { CancelIoEx(handle.as_raw_handle(), std::ptr::null()) };
            }
            late
        });
        let out = work(self);
        drop(done);
        let late = watch.join().unwrap_or(false);
        out.map_err(|e| if late { io::Error::new(io::ErrorKind::TimedOut, format!("nothing came within {} s", time.as_secs())) } else { e })
    }
}

/// The process that connected, as Windows knows it.
pub struct Caller(OwnedHandle);

impl Caller {
    pub fn pid(&self) -> Option<u32> {
        let mut pid = 0;
        // SAFETY: a call on the open pipe with a local as its out pointer.
        (unsafe { GetNamedPipeClientProcessId(self.0.as_raw_handle(), &mut pid) } != 0 && pid != 0).then_some(pid)
    }

    /// It still waits for its answer.
    pub fn there(&self) -> bool {
        let none = std::ptr::null_mut();
        // SAFETY: a call on the open pipe that reads nothing; every out pointer may be null.
        unsafe { PeekNamedPipe(self.0.as_raw_handle(), none, 0, none.cast(), none.cast(), none.cast()) != 0 }
    }
}

impl Read for Connection {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match &mut self.0 {
            End::Caller(f) => f.read(b),
            End::Service(s) => s.read(b),
        }
    }
}

impl Write for Connection {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match &mut self.0 {
            End::Caller(f) => f.write(b),
            End::Service(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        // not FlushFileBuffers: that waits until the other side has read everything, however long it takes
        Ok(())
    }
}

/// The one endpoint of a workspace. It is gone when it is dropped or its process ends.
pub struct Listener(PipeListener<Bytes, Bytes>);

impl Listener {
    /// Err: also when somebody else holds the name already.
    pub fn bind(home: &Path) -> io::Result<Listener> {
        let me = user_of(None)?;
        // P: nothing inherited; the only entry gives this user everything
        let access = SecurityDescriptor::deserialize(&U16CString::from_str(format!("D:P(A;;GA;;;{me})")).map_err(io::Error::other)?)?;
        let options = PipeListenerOptions::new().path(std::ffi::OsStr::new(&pipe_name(home, &me))).security_descriptor(Some(access)).input_buffer_size_hint(BUFFER).output_buffer_size_hint(BUFFER);
        Ok(Listener(options.create_duplex()?))
    }

    pub fn accept(&self) -> io::Result<Connection> {
        Ok(Connection(End::Service(self.0.accept()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::home;
    use super::*;
    use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT};
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;

    /// What Windows says about the open pipe, not what was asked for. A second user cannot be tried here.
    #[test]
    fn only_this_user_on_this_computer_may_connect() {
        let h = home("access");
        let l = Listener::bind(&h).unwrap();
        let c = Connection::open(&h).unwrap();
        let me = user_of(None).unwrap();
        let End::Caller(pipe) = &c.0 else { panic!() };
        let sddl = unsafe {
            let mut sd = std::ptr::null_mut();
            assert_eq!(
                GetSecurityInfo(pipe.as_raw_handle(), SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut sd),
                0
            );
            let mut text = std::ptr::null_mut();
            assert_ne!(ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, std::ptr::null_mut()), 0);
            let s = widestring::U16CStr::from_ptr_str(text).to_string_lossy();
            LocalFree(text.cast());
            LocalFree(sd);
            s
        };
        // Windows may serialize a well-known account SID as an alias (e.g. LA).
        // Round-trip the expected ACL through Windows too, so both use its canonical spelling.
        let expected = unsafe {
            use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
            let input = U16CString::from_str(format!("D:P(A;;FA;;;{me})")).unwrap();
            let mut sd = std::ptr::null_mut();
            assert_ne!(ConvertStringSecurityDescriptorToSecurityDescriptorW(input.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()), 0);
            let mut text = std::ptr::null_mut();
            let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, std::ptr::null_mut());
            LocalFree(sd);
            assert_ne!(ok, 0);
            let s = widestring::U16CStr::from_ptr_str(text).to_string_lossy();
            LocalFree(text.cast());
            s
        };
        assert_eq!(sddl, expected);
        // accepted, so that the next one is free: a caller from here gets in, one over the network does not
        let _served = l.accept().unwrap();
        let remote = pipe_name(&h, &me).replace(r"\\.\", r"\\localhost\");
        let e = OpenOptions::new().read(true).write(true).open(&remote).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(5), "{remote}: {e}");
        Connection::open(&h).unwrap();
        std::fs::remove_dir_all(&h).ok();
    }
}
