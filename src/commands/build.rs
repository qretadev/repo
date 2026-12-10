//! Build command. There is no `--check` mode: cheaper check-flavoured
//! entries (e.g. rust `cargo check`) are separate commands, gated by
//! cost like everything else.

use crate::commands::common::{execute, opts, Mode, Plan};
use crate::detect::{Detector, Kind};
use crate::Globals;
use clap::Args;
use colored::Colorize;

#[derive(Args)]
pub struct BuildArgs {
    /// List build commands without running
    #[arg(long)]
    pub list: bool,
}

pub fn run(d: &Detector, g: &Globals, args: &BuildArgs) -> i32 {
    if args.list {
        d.list_commands(Kind::Build, "build commands", false);
        return 0;
    }

    let opts = opts(g);
    let detected = d.detect_project_types();
    if detected.is_empty() {
        println!("{}", "No buildable projects detected".yellow());
        return 0;
    }

    if g.verbose {
        let h = format!(
            "{} projects{}",
            "🔨 Building",
            if g.cost > 0 {
                format!(" (cost ≤ {})", g.cost)
            } else {
                String::new()
            }
        );
        println!("{}", h.bold());
    }

    let plan = Plan {
        kind: Kind::Build,
        include_universal: false,
        cost_filter: true,
        continue_on_error: false,
        mode: Mode::Normal,
    };
    execute(d, g, &detected, &plan, &opts)
}
