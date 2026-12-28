//! What Windows says about processes.
use super::Seen;
use std::collections::HashMap;
use std::process::{Command, Stdio};

/// A Windows job object, without limits at first: a process that a member starts is a member too.
pub struct Job(isize);

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(attributes: *const u8, name: *const u16) -> isize;
    fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
    fn IsProcessInJob(process: isize, job: isize, result: *mut i32) -> i32;
    fn SetInformationJobObject(job: isize, class: i32, information: *const u64, length: u32) -> i32;
    #[link_name = "OpenProcess"]
    fn open_process(access: u32, inherit: i32, pid: u32) -> isize;
    #[link_name = "CloseHandle"]
    fn close_handle(handle: isize) -> i32;
}

impl Job {
    pub fn new() -> Result<Job, String> {
        // SAFETY: a plain Win32 call; no attributes and no name.
        match unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) } {
            0 => Err(std::io::Error::last_os_error().to_string()),
            job => Ok(Job(job)),
        }
    }

    fn with(pid: u32, access: u32, work: impl FnOnce(isize) -> bool) -> Result<(), String> {
        // SAFETY: the handle is checked, used only in between and closed once.
        unsafe {
            let process = open_process(access, 0, pid);
            if process == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let done = if work(process) { Ok(()) } else { Err(std::io::Error::last_os_error().to_string()) };
            close_handle(process);
            done
        }
    }

    pub fn add(&self, pid: u32) -> Result<(), String> {
        const SET_QUOTA_AND_TERMINATE: u32 = 0x0101;
        // SAFETY: both handles are open.
        Job::with(pid, SET_QUOTA_AND_TERMINATE, |p| unsafe { AssignProcessToJobObject(self.0, p) != 0 })
    }

    /// Windows closes the job when this process ends, and with it ends its members.
    pub fn end_all_when_closed(&self) -> Result<(), String> {
        const EXTENDED_LIMITS: i32 = 9;
        const KILL_ON_JOB_CLOSE: u64 = 0x2000;
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION, 144 bytes; LimitFlags are the 4 bytes at 16
        let mut limits = [0u64; 18];
        limits[2] = KILL_ON_JOB_CLOSE;
        // SAFETY: the handle is open, and the structure has the length that is given.
        match unsafe { SetInformationJobObject(self.0, EXTENDED_LIMITS, limits.as_ptr(), 144) } {
            0 => Err(std::io::Error::last_os_error().to_string()),
            _ => Ok(()),
        }
    }

    pub fn has(&self, pid: u32) -> bool {
        const QUERY_LIMITED: u32 = 0x1000;
        let mut is = 0;
        // SAFETY: both handles are open, and the out pointer is a local.
        Job::with(pid, QUERY_LIMITED, |p| unsafe { IsProcessInJob(p, self.0, &mut is) != 0 }).is_ok() && is != 0
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: closed once. Its processes run on, unless `end_all_when_closed` says otherwise.
        unsafe { close_handle(self.0) };
    }
}

/// `taskkill /T /F` on the process and its descendants (no console window flashes).
pub fn kill_tree(pid: u32) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/T", "/F", "/PID", &pid.to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    crate::platform::no_window(&mut cmd);
    let _ = cmd.status();
}

pub fn see(pid: u32) -> Seen {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
        fn GetProcessTimes(process: isize, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const QUERY_LIMITED: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    if pid == 0 {
        return Seen::Nothing;
    }
    // SAFETY: plain Win32 calls. The out pointers are locals that outlive the calls (a FILETIME is 8 bytes, and a u64 is
    // aligned more strictly than it needs), and the handle is closed once.
    unsafe {
        let h = OpenProcess(QUERY_LIMITED, 0, pid);
        if h == 0 {
            return match std::io::Error::last_os_error().raw_os_error() {
                Some(87) => Seen::Nothing, // ERROR_INVALID_PARAMETER: no such process
                Some(5) => Seen::Closed,   // ERROR_ACCESS_DENIED
                _ => Seen::Unknown,
            };
        }
        let (mut code, mut created, mut exited, mut kernel, mut user) = (0u32, 0u64, 0u64, 0u64, 0u64);
        let seen = if GetExitCodeProcess(h, &mut code) == 0 {
            Seen::Unknown
        } else if code != STILL_ACTIVE {
            Seen::Nothing
        } else if GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) == 0 {
            Seen::Running(0)
        } else {
            Seen::Running(created)
        };
        CloseHandle(h);
        seen
    }
}

/// The parent of every process that runs now.
pub fn parents() -> HashMap<u32, u32> {
    /// PROCESSENTRY32W
    #[repr(C)]
    struct Entry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        exe: [u16; 260],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Process32FirstW(snapshot: isize, entry: *mut Entry) -> i32;
        fn Process32NextW(snapshot: isize, entry: *mut Entry) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const PROCESSES: u32 = 2;
    let mut all = HashMap::new();
    // SAFETY: plain Win32 calls. `Entry` has the layout of PROCESSENTRY32W and says its size, as the calls ask for; it outlives
    // them, and the handle is closed once.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(PROCESSES, 0);
        if snapshot == -1 {
            return all;
        }
        let mut e: Entry = std::mem::zeroed();
        e.size = size_of::<Entry>() as u32;
        let mut more = Process32FirstW(snapshot, &mut e) != 0;
        while more {
            all.insert(e.pid, e.parent);
            more = Process32NextW(snapshot, &mut e) != 0;
        }
        CloseHandle(snapshot);
    }
    all
}
