//! `specwatch explain` subcommand showing rule catalog details (`RuleId::ALL`).

use specwatch_core::check::RuleId;

use crate::cli::ExplainArgs;
use crate::exit::ExitStatus;

/// Runs `specwatch explain`.
pub fn run(args: ExplainArgs) -> ExitStatus {
    if args.list || args.rule_id.is_none() {
        for &rule in RuleId::ALL {
            let meta = rule.meta();
            println!(
                "{:<28} [{:<7}] {}",
                meta.code,
                meta.default_severity.as_str(),
                meta.short_description
            );
        }
        return ExitStatus::Ok;
    }

    let code = args.rule_id.as_deref().unwrap_or_default();
    let Some(rule) = RuleId::from_code(code) else {
        eprintln!(
            "error: unknown rule ID `{code}` (run `specwatch explain --list` to see all rules)"
        );
        return ExitStatus::Usage;
    };

    let meta = rule.meta();
    println!("Rule:        {}", meta.code);
    println!("Severity:    {}", meta.default_severity.as_str());
    println!("Summary:     {}", meta.short_description);
    println!("Description: {}", meta.full_description);
    ExitStatus::Ok
}
