//! `proxy -- <CMD> [ARGS]...` child process management with process-tree cleanup.

use std::io::{self, IsTerminal as _};
use std::process::Stdio;

use tokio::process::{Child, Command};

/// Child command line and the environment variables that receive the proxy URL.
#[derive(Debug, Clone)]
pub struct ChildSpec {
    pub program: String,
    pub args: Vec<String>,
    pub export_env: Vec<String>,
}

/// Managed child process that terminates its entire process tree on forced shutdown or drop.
pub struct ChildProcess {
    child: Child,
    #[cfg(windows)]
    job: Option<win_job::JobGuard>,
}

impl ChildProcess {
    /// Waits for the child process to exit.
    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    /// Terminates the child and any descendant processes (process group on Unix, Job Object on
    /// Windows) so orphan grandchildren cannot keep stdio pipes open.
    pub fn terminate(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id()
            && let Ok(pgid) = i32::try_from(pid)
            && pgid > 0
        {
            // Negative PID signals the entire process group created via `process_group(0)`.
            // SAFETY: `kill(-pgid, SIGKILL)` is a standard POSIX syscall with valid arguments.
            unsafe {
                unix_kill::kill(-pgid, unix_kill::SIGKILL);
            }
        }
        #[cfg(windows)]
        {
            // Dropping the Job Object closes its handle, triggering `KILL_ON_JOB_CLOSE`.
            self.job.take();
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            self.terminate();
        }
    }
}

/// Spawns the child with `export_env` variables set to `proxy_url`.
///
/// The child inherits a piped or redirected stdin, but reads from a null stdin when ours is a
/// terminal: on Unix it runs in its own process group, where reading the controlling terminal
/// (or switching it to raw mode) stops it with `SIGTTIN` / `SIGTTOU`, and runners that detect a
/// TTY may enter a watch mode that never exits. Stdout is redirected to our stderr so stdout
/// stays reserved for the report.
///
/// # Errors
///
/// Returns the spawn error (e.g. command not found).
pub fn spawn(spec: &ChildSpec, proxy_url: &str) -> io::Result<ChildProcess> {
    let mut cmd = build_command(spec);
    let stdin = if io::stdin().is_terminal() {
        Stdio::null()
    } else {
        Stdio::inherit()
    };
    cmd.stdin(stdin)
        .stdout(Stdio::from(io::stderr()))
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    for name in &spec.export_env {
        cmd.env(name, proxy_url);
    }
    let child = cmd.spawn()?;
    #[cfg(windows)]
    let job = child.id().and_then(win_job::attach);
    Ok(ChildProcess {
        child,
        #[cfg(windows)]
        job,
    })
}

fn build_command(spec: &ChildSpec) -> Command {
    #[cfg(windows)]
    if needs_cmd_shim(&spec.program) {
        let mut cmd = Command::new("cmd.exe");
        cmd.arg("/D").arg("/S").arg("/C").arg(&spec.program);
        cmd.args(&spec.args);
        return cmd;
    }
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    cmd
}

/// Maps a child exit status to an integer code (`128 + signal` for signal-terminated Unix
/// processes).
pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

#[cfg(unix)]
mod unix_kill {
    pub const SIGKILL: i32 = 9;

    unsafe extern "C" {
        pub fn kill(pid: i32, sig: i32) -> i32;
    }
}

#[cfg(windows)]
fn needs_cmd_shim(program: &str) -> bool {
    use std::path::Path;

    let path = Path::new(program);
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        return ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat");
    }
    // Resolve bare command names (e.g. `npm`, `yarn`, `pytest`) via `PATH` + `PATHEXT`.
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    let exts: Vec<&str> = pathext.split(';').filter(|e| !e.is_empty()).collect();
    if path.components().count() > 1 {
        return exts.iter().any(|ext| {
            let candidate = format!("{program}{ext}");
            Path::new(&candidate).is_file()
                && (ext.eq_ignore_ascii_case(".cmd") || ext.eq_ignore_ascii_case(".bat"))
        });
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        for ext in &exts {
            let candidate = dir.join(format!("{program}{ext}"));
            if candidate.is_file() {
                return ext.eq_ignore_ascii_case(".cmd") || ext.eq_ignore_ascii_case(".bat");
            }
        }
    }
    false
}

#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    type Handle = *mut c_void;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_TERMINATE: u32 = 0x0001;

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(
            job: Handle,
            info_class: u32,
            info: *const c_void,
            info_len: u32,
        ) -> i32;
        fn OpenProcess(desired_access: u32, inherit_handles: i32, pid: u32) -> Handle;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    pub struct JobGuard(Handle);

    // SAFETY: Win32 Job Object handles are kernel handles safe to transfer across threads.
    unsafe impl Send for JobGuard {}

    impl Drop for JobGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned valid Job Object handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub fn attach(pid: u32) -> Option<JobGuard> {
        // SAFETY: Standard Win32 Job Object setup with properly sized `#[repr(C)]` struct.
        unsafe {
            let job = CreateJobObjectW(ptr::null(), ptr::null());
            if job.is_null() {
                return None;
            }
            let guard = JobGuard(job);
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&raw const info).cast::<c_void>(),
                u32::try_from(size_of::<JobObjectExtendedLimitInformation>()).ok()?,
            );
            if ok == 0 {
                return None;
            }
            let proc = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if proc.is_null() {
                return None;
            }
            let assigned = AssignProcessToJobObject(job, proc);
            CloseHandle(proc);
            if assigned == 0 {
                return None;
            }
            Some(guard)
        }
    }
}
