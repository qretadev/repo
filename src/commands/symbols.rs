//! Symbols command — build/refresh the tree-sitter symbol store.

use crate::symbols;
use std::path::Path;

use clap::Args;
use colored::Colorize;

#[derive(Args)]
pub struct SymbolsArgs {
    /// Force a full rebuild even if the store is current.
    #[arg(short, long)]
    pub force: bool,
}

pub fn run(root: &Path, args: &SymbolsArgs) -> i32 {
    match symbols::build(root, args.force) {
        Ok(stats) => {
            if stats.rebuilt {
                println!(
                    "{}",
                    format!(
                        "Indexed {} files: {} definitions, {} import edges.",
                        stats.files, stats.defs, stats.imports
                    )
                    .green()
                );
            } else {
                println!(
                    "{}",
                    format!("Symbol store up to date ({} definitions).", stats.defs).green()
                );
            }
            0
        }
        Err(e) => {
            eprintln!("{}", format!("Error: {e}").red());
            1
        }
    }
}
