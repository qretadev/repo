//! Standalone antipat command — anti-pattern scan above the lint floor.
//!
//! Merged from the retired `~/bin/antipat` Python tool; the engine lives in
//! `crate::codehealth`. Reports ALL current findings on every run (state is
//! recorded but never suppresses output), so a repeat scan re-shows the same
//! issues instead of a misleading "no new findings".

use std::path::PathBuf;

use clap::Args;

use crate::codehealth;

#[derive(Args)]
pub struct AntipatArgs {
    /// Directory to scan (defaults to the current directory)
    #[arg(default_value = ".")]
    pub path: PathBuf,
    /// Scan only one language (rust, ts, py, go, swift, kotlin)
    #[arg(long)]
    pub lang: Option<String>,
    /// Exit 1 when any finding exists
    #[arg(long)]
    pub fail: bool,
    /// Emit findings as JSON
    #[arg(long)]
    pub json: bool,
    /// Example hits to print per rule
    #[arg(long, default_value_t = 3)]
    pub top: usize,
    /// Compatibility alias: findings are always shown (suppression removed)
    #[arg(long)]
    pub delta: bool,
    /// Compatibility alias: findings are always shown (suppression removed)
    #[arg(long)]
    pub all: bool,
}

pub fn run(args: &AntipatArgs) -> i32 {
    codehealth::antipat_run(
        &args.path,
        args.lang.as_deref(),
        args.top,
        args.json,
        args.fail,
    )
}
