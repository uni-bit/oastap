//! Process exit status definitions and precedence rules (`docs/cli-spec.md` §5).

use std::process::ExitCode;

/// Deterministic CLI exit status codes.
///
/// Precedence: `Usage(2) > Spec(3) > Input(4) > ChildFailed(5) > Failed(1) > Ok(0)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    Ok,
    Failed,
    Usage,
    Spec,
    Input,
    /// Wrapped child process (`proxy -- <CMD>`) exited non-zero. Constructed from W2-03 onwards.
    #[allow(dead_code)]
    ChildFailed,
}

impl ExitStatus {
    /// Returns the numeric POSIX/Windows process exit code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Failed => 1,
            Self::Usage => 2,
            Self::Spec => 3,
            Self::Input => 4,
            Self::ChildFailed => 5,
        }
    }

    const fn priority(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Failed => 1,
            Self::ChildFailed => 2,
            Self::Input => 3,
            Self::Spec => 4,
            Self::Usage => 5,
        }
    }

    /// Combines two [`ExitStatus`] values keeping the higher-precedence failure.
    #[must_use]
    #[allow(dead_code)]
    pub const fn combine(self, other: Self) -> Self {
        if other.priority() > self.priority() {
            other
        } else {
            self
        }
    }

    /// Converts into [`std::process::ExitCode`].
    pub fn into_exit_code(self) -> ExitCode {
        ExitCode::from(self.code())
    }
}

#[cfg(test)]
mod tests {
    use super::ExitStatus;

    #[test]
    fn exit_status_precedence_matches_cli_spec() {
        assert_eq!(
            ExitStatus::Ok.combine(ExitStatus::Failed),
            ExitStatus::Failed
        );
        assert_eq!(
            ExitStatus::Failed.combine(ExitStatus::ChildFailed),
            ExitStatus::ChildFailed
        );
        assert_eq!(
            ExitStatus::ChildFailed.combine(ExitStatus::Input),
            ExitStatus::Input
        );
        assert_eq!(
            ExitStatus::Input.combine(ExitStatus::Spec),
            ExitStatus::Spec
        );
        assert_eq!(
            ExitStatus::Spec.combine(ExitStatus::Usage),
            ExitStatus::Usage
        );
    }
}
