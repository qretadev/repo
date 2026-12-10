//! Test command.
//!
//! `--coverage`/`--watch` select a command's `coverage:`/`watch:`
//! template from defaults.yaml; they never append flags to the plain
//! command (each runner spells those differently, and most reject
//! unknown flags). A command without the requested template is
//! reported and fails the run instead of silently running plain.

use clap::Args;
use colored::Colorize;

use crate::commands::common::all_ok;
use crate::detect::{Detector, Kind};
use crate::run::{run_commands, RunOptions, Task};
use crate::Globals;

#[derive(Args)]
pub struct TestArgs {
    /// Run tests in watch mode, using a command's `watch:` template
    /// when it defines one (commands without one are reported, exit 1)
    #[arg(long)]
    pub watch: bool,
    /// Run tests with coverage, using a command's `coverage:` template
    /// when it defines one (commands without one are reported, exit 1)
    #[arg(long)]
    pub coverage: bool,
    /// List test commands without running
    #[arg(long)]
    pub list: bool,
}

pub fn run(d: &Detector, g: &Globals, args: &TestArgs) -> i32 {
    if args.list {
        d.list_commands(Kind::Test, "test commands", true);
        return 0;
    }

    let opts = RunOptions {
        verbose: g.verbose,
        ..Default::default()
    };
    let opts = &opts;
    let commands = d.get_commands_by_type(Kind::Test);
    if commands.is_empty() {
        println!("{}", "No testable projects detected".yellow());
        return 0;
    }

    if g.verbose {
        println!("{}", "🧪 Running tests".bold());
    }

    let mut tasks: Vec<Task> = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();
    for c in &commands {
        match resolve_test_cmd(
            &c.cmd,
            c.coverage_cmd.as_deref(),
            c.watch_cmd.as_deref(),
            args.coverage,
            args.watch,
        ) {
            Some(cmd) => tasks.push(Task {
                name: c.name.clone(),
                cmd,
                cost: c.cost,
                report: c.report,
            }),
            None => unsupported.push(c.name.clone()),
        }
    }
    if !unsupported.is_empty() {
        let flag = if args.watch { "--watch" } else { "--coverage" };
        eprintln!(
            "{}",
            format!("No {flag} support in: {}", unsupported.join(", ")).yellow()
        );
    }
    if tasks.is_empty() {
        return 1;
    }
    let results = run_commands(&tasks, opts);
    if !unsupported.is_empty() {
        return 1;
    }
    i32::from(!all_ok(&results))
}

/// Resolve the argv for a test command: the watch template when
/// `--watch` is requested, else the coverage template when
/// `--coverage` is, else the plain command. `None` when a requested
/// mode has no template (the caller reports it instead of appending a
/// flag the runner may not accept).
fn resolve_test_cmd(
    cmd: &[String],
    coverage: Option<&[String]>,
    watch: Option<&[String]>,
    want_coverage: bool,
    want_watch: bool,
) -> Option<Vec<String>> {
    if want_watch {
        return watch.map(<[String]>::to_vec);
    }
    if want_coverage {
        return coverage.map(<[String]>::to_vec);
    }
    Some(cmd.to_vec())
}

#[cfg(test)]
mod tests {
    use super::resolve_test_cmd;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn plain_mode_uses_the_command_itself() {
        let cmd = argv(&["cargo", "test"]);
        assert_eq!(
            resolve_test_cmd(&cmd, None, None, false, false),
            Some(cmd.clone())
        );
    }

    #[test]
    fn coverage_and_watch_use_templates_not_appended_flags() {
        let cmd = argv(&["go", "test"]);
        let cov = argv(&["go", "test", "-cover"]);
        let watch = argv(&["go", "test", "-watch"]);
        assert_eq!(
            resolve_test_cmd(&cmd, Some(&cov), Some(&watch), true, false),
            Some(cov.clone())
        );
        assert_eq!(
            resolve_test_cmd(&cmd, Some(&cov), Some(&watch), false, true),
            Some(watch)
        );
        // Both flags: watch wins (its template is the fuller invocation).
        assert_eq!(
            resolve_test_cmd(&cmd, Some(&cov), Some(&argv(&["w"])), true, true),
            Some(argv(&["w"]))
        );
    }

    #[test]
    fn requested_mode_without_template_is_unsupported() {
        let cmd = argv(&["cargo", "test"]);
        assert_eq!(resolve_test_cmd(&cmd, None, None, true, false), None);
        assert_eq!(resolve_test_cmd(&cmd, None, None, false, true), None);
    }
}
