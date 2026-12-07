//! `proxy -- <CMD> [ARGS]...` child process management.

use std::io;
use std::process::Stdio;

use tokio::process::{Child, Command};

/// Child command line and the environment variables that receive the proxy URL.
#[derive(Debug, Clone)]
pub struct ChildSpec {
    pub program: String,
    pub args: Vec<String>,
    pub export_env: Vec<String>,
}

/// Spawns the child with `export_env` variables set to `proxy_url`.
///
/// The child's stdout is redirected to our stderr so stdout stays reserved for the report.
///
/// # Errors
///
/// Returns the spawn error (e.g. command not found).
pub fn spawn(spec: &ChildSpec, proxy_url: &str) -> io::Result<Child> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(io::stderr()))
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    for name in &spec.export_env {
        cmd.env(name, proxy_url);
    }
    cmd.spawn()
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
