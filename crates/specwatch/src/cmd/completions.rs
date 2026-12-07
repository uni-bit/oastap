//! `specwatch completions` subcommand emitting shell completion scripts to stdout.

use std::io;

use clap::CommandFactory;
use clap_complete::generate;

use crate::cli::{Cli, CompletionsArgs};
use crate::exit::ExitStatus;

/// Runs `specwatch completions <SHELL>`.
pub fn run(args: CompletionsArgs) -> ExitStatus {
    let mut cmd = Cli::command();
    generate(args.shell, &mut cmd, "specwatch", &mut io::stdout());
    ExitStatus::Ok
}
