//! Index command — build the ranked search index for this repository.

use std::path::Path;

use clap::Args;
use colored::Colorize;

use crate::search;

#[derive(Args)]
pub struct IndexArgs {
    /// Force a full rebuild even if the index is already current.
    #[arg(short, long)]
    pub force: bool,
}

pub fn run(root: &Path, args: &IndexArgs) -> i32 {
    match search::index::build(root, args.force) {
        Ok(stats) => {
            if stats.rebuilt {
                println!(
                    "{}",
                    format!("Indexed {} files, {} chunks.", stats.files, stats.chunks).green()
                );
            } else {
                println!(
                    "{}",
                    format!("Index up to date ({} files).", stats.files).green()
                );
            }
        }
        Err(e) => {
            eprintln!("{}", format!("Error: {e}").red());
            return 1;
        }
    }
    0
}
