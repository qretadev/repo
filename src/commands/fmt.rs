//! Format command.
//!
//! Preference: if the project defines a `fmt`/`format` task in any runner, run
//! ONLY that (the project knows how it wants to be formatted). Otherwise fall
//! back to the built-in formatters as before. Write mode is best-effort and
//! never fails the exit code; `--check` is a gate: it exits non-zero when a
//! formatter check fails.

use clap::Args;
use colored::Colorize;

use crate::commands::common::{all_ok, cost_filter, opts, run_group, Mode};
use crate::detect::{Detector, Kind};
use crate::run::RunResult;
use crate::Globals;

#[derive(Args)]
pub struct FmtArgs {
    /// Check formatting without applying fixes
    #[arg(long)]
    pub check: bool,
    /// List formatting commands without running
    #[arg(long)]
    pub list: bool,
}

pub fn run(d: &Detector, g: &Globals, args: &FmtArgs) -> i32 {
    if args.list {
        d.list_commands(Kind::Fmt, "formatters", true);
        d.list_runners(&["fmt", "format"]);
        return 0;
    }

    let opts = opts(g);
    let opts = &opts;
    let detected = d.detect_project_types();

    if g.verbose {
        let h = format!(
            "{} across projects{}",
            if args.check {
                "🔍 Checking formatting"
            } else {
                "✨ Formatting"
            },
            if g.cost > 0 {
                format!(" (cost ≤ {})", g.cost)
            } else {
                String::new()
            }
        );
        println!("{}", h.bold());
    }

    let mode = Mode::Check(args.check);

    // A project-defined `fmt` (or `format`) task wins outright — run only it.
    let repo_fmt = d.runner_cmd("fmt").or_else(|| d.runner_cmd("format"));
    if let Some(cmd) = &repo_fmt {
        if g.verbose {
            println!();
            println!("{}", "Project-defined format:".blue());
        }
        let results = run_group(std::slice::from_ref(cmd), opts, &mode);
        return fmt_exit_code(args.check, &results);
    }

    // No project formatter: built-in universal + per-project (best-effort).
    let universal = cost_filter(d.get_applicable(d.universal_commands().get(Kind::Fmt)), g);
    let mut ran = false;
    let mut results = Vec::new();
    if !universal.is_empty() {
        ran = true;
        if g.verbose {
            println!();
            println!("{}", "Universal:".blue());
        }
        results.extend(run_group(&universal, opts, &mode));
    }

    for project in &detected {
        let cmds = cost_filter(d.get_applicable(project.commands.get(Kind::Fmt)), g);
        if cmds.is_empty() {
            continue;
        }
        ran = true;
        if g.verbose {
            println!();
            println!("{}", format!("{}:", project.name).blue());
        }
        results.extend(run_group(&cmds, opts, &mode));
    }

    if !ran {
        println!("{}", "No formatters configured".yellow());
    }
    fmt_exit_code(args.check, &results)
}

/// `--check` is the CI gate (`repo fmt --check` in a pipeline must fail when
/// formatting is wrong); writing formatters stay best-effort (exit 0).
fn fmt_exit_code(check: bool, results: &[RunResult]) -> i32 {
    i32::from(check && !all_ok(results))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(success: bool) -> RunResult {
        RunResult {
            name: "Fake".into(),
            success,
            exit_code: i32::from(!success),
            stdout: String::new(),
            stderr: String::new(),
            cmd: vec!["fake".into()],
            duration_ms: 0,
            report: false,
        }
    }

    #[test]
    fn check_mode_fails_when_a_formatter_check_fails() {
        assert_eq!(fmt_exit_code(true, &[result(false)]), 1);
        assert_eq!(fmt_exit_code(true, &[result(true)]), 0);
        assert_eq!(fmt_exit_code(true, &[]), 0);
    }

    #[test]
    fn write_mode_never_fails_the_exit_code() {
        assert_eq!(fmt_exit_code(false, &[result(false)]), 0);
    }
}
