//! `specwatch coverage` subcommand (`verify` preset with `--fail-on never` default).

use specwatch_core::report::FailOnLevel;

use crate::cli::CoverageArgs;
use crate::cmd::verify::run_har_verification;
use crate::exit::ExitStatus;

/// Runs `specwatch coverage`.
pub fn run(args: CoverageArgs) -> ExitStatus {
    run_har_verification(
        &args.common,
        &args.har_files,
        &args.base_urls,
        args.include_preflight,
        args.max_har_size,
        args.require_complete,
        FailOnLevel::Never,
        args.show_uncovered,
    )
}
