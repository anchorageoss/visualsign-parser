//! `hyperliquid-drift`: compare the Hyperliquid parser's pins with an SDK release.
//!
//! ```text
//! hyperliquid-drift --signing signing.py --exchange exchange.py --upstream 0.24.1 [--report out.md]
//! ```
//!
//! Prints a markdown report (and writes it to `--report` if given). Exit codes:
//! 0 no drift, 3 drift, anything else an error.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use hyperliquid_drift::{Pins, compare, report, scan};

/// Exit code for "drift found, report written".
const DRIFT: u8 = 3;

#[derive(Parser)]
#[command(
    name = "hyperliquid-drift",
    about = "Compare the Hyperliquid parser's pinned schema with a hyperliquid-python-sdk release"
)]
struct Cli {
    /// The release's `hyperliquid/utils/signing.py`.
    #[arg(long)]
    signing: PathBuf,
    /// The release's `hyperliquid/exchange.py`.
    #[arg(long)]
    exchange: PathBuf,
    /// The release compared, as shown in the report (for example its tag).
    #[arg(long)]
    upstream: String,
    /// Also write the report here.
    #[arg(long)]
    report: Option<PathBuf>,
}

fn run(cli: &Cli) -> Result<bool, String> {
    let read = |p: &PathBuf| {
        std::fs::read_to_string(p).map_err(|e| format!("reading {}: {e}", p.display()))
    };
    let up = scan(&read(&cli.signing)?, &read(&cli.exchange)?)?;
    let pins = Pins::from_crate();
    let drift = compare(&pins, &up);
    let text = report(&pins, &up, &drift, &cli.upstream);
    print!("{text}");
    if let Some(path) = &cli.report {
        std::fs::write(path, &text).map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    Ok(!drift.is_empty())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(false) => ExitCode::SUCCESS,
        Ok(true) => ExitCode::from(DRIFT),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
