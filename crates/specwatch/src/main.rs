mod cli;
mod cmd;
mod exit;
mod proxy;
mod term;

use std::process::ExitCode;

use anstream::ColorChoice;
use clap::Parser;
use tracing_subscriber::EnvFilter;

use crate::cli::{Cli, ColorWhen, Command};
use crate::term::resolve_color_choice;

fn main() -> ExitCode {
    install_panic_hook();

    let cli = Cli::parse();
    init_tracing(cli.quiet_level(), cli.verbose_level(), cli.color_when());

    let status = match cli.command {
        Command::Verify(args) => cmd::verify::run(args),
        Command::Coverage(args) => cmd::coverage::run(args),
        Command::Explain(args) => cmd::explain::run(args),
        Command::Completions(args) => cmd::completions::run(args),
        Command::Proxy(args) => cmd::proxy::run(*args),
        Command::Patch(args) => cmd::patch::run(args),
    };

    status.into_exit_code()
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        eprintln!(
            "\nspecwatch encountered an unexpected internal error.\n\
             Please report this issue at: https://github.com/uni-bit/specwatch/issues"
        );
    }));
}

fn init_tracing(quiet: bool, verbose: u8, color: ColorWhen) {
    let default_filter = if quiet {
        "error"
    } else {
        match verbose {
            0 => "warn",
            1 => "info",
            2 => "debug",
            _ => "trace",
        }
    };

    let ansi = match resolve_color_choice(color) {
        ColorChoice::Never => false,
        ColorChoice::Always | ColorChoice::AlwaysAnsi => true,
        ColorChoice::Auto => anstream::AutoStream::choice(&std::io::stderr()) != ColorChoice::Never,
    };

    let filter =
        EnvFilter::try_from_env("SPECWATCH_LOG").unwrap_or_else(|_| EnvFilter::new(default_filter));

    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(ansi)
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
