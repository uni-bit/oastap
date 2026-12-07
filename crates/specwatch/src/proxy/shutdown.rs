//! Shutdown triggers: termination signals and the second-signal force exit (`exit 130`).

use std::time::Duration;

/// Why the proxy began shutting down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    /// Ctrl-C / SIGTERM (Unix) / Ctrl-Break (Windows).
    Signal,
    /// `--max-duration` elapsed.
    MaxDuration,
    /// The wrapped `-- <CMD>` child exited with this code.
    ChildExited(i32),
}

/// Process exit code used when a second signal arrives during shutdown.
pub const FORCED_EXIT_CODE: i32 = 130;

/// Resolves on the first termination signal.
pub async fn termination_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(windows)]
    {
        match tokio::signal::windows::ctrl_break() {
            Ok(mut brk) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = brk.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Resolves after `limit`, or never when `None`.
pub async fn max_duration(limit: Option<Duration>) {
    match limit {
        Some(limit) => tokio::time::sleep(limit).await,
        None => std::future::pending::<()>().await,
    }
}

/// Arms the "second Ctrl-C aborts immediately" behaviour: no report is written and the process
/// exits with code 130.
pub fn arm_force_exit() {
    tokio::spawn(async {
        termination_signal().await;
        eprintln!("specwatch: second interrupt received; aborting without report");
        std::process::exit(FORCED_EXIT_CODE);
    });
}
