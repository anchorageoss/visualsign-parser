//! Command-line surface of the `solana-idl-fetch` tool.
//!
//! Modes (the same as the Python script this crate replaces; the exit code
//! for "no on-chain IDL" moved from 2 to 3):
//!
//! ```text
//! solana-idl-fetch <program_id> [--rpc URL] [--out FILE]
//!                 [--compare FILE] [--provenance FILE]
//! solana-idl-fetch --record-repo <https-url> --commit <40-hex-sha>
//!                 --path <path-in-repo> --idl <idl.json> --program-id <id>
//! solana-idl-fetch --record-issuer '<who supplied it>' [--notes '<text>']
//!                 --idl <idl.json> --program-id <id>
//! solana-idl-fetch --record-unknown '<why the origin is unknown>'
//!                 --idl <idl.json> --program-id <id>
//! ```
//!
//! Exit codes: 0 fetched (or recorded), 3 ([`EXIT_NO_IDL`]) the program
//! has no on-chain IDL, 2 the invocation itself is wrong (clap's usage-error
//! code, so a usage error is never mistaken for "no IDL"), 1 every other
//! error (record-mode validation, RPC and decoding failures).

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::compare;
use crate::json::{self, Json};
use crate::record::{self, is_full_sha, record_path_for, sha256_hex, utc_now_iso};
use crate::rpc::{HttpRpc, Rpc};
use crate::solana::{
    decode_idl_account, idl_address, parse_program_id, program_last_deployed_slot,
};
use solana_pubkey::Pubkey;

pub const DEFAULT_RPC: &str = "https://api.mainnet-beta.solana.com";

/// Exit code when the program publishes no on-chain Anchor IDL. Distinct
/// from 2, which clap (and the missing-program-id check) use for usage
/// errors.
pub const EXIT_NO_IDL: i32 = 3;

/// Exit code for a usage error, matching clap's.
pub const EXIT_USAGE: i32 = 2;

#[derive(Parser, Debug)]
#[command(about = "Fetch the Anchor IDL a Solana program publishes on chain.")]
struct Cli {
    /// program id to fetch (base58)
    program_id: Option<String>,

    /// JSON-RPC endpoint (default: https://api.mainnet-beta.solana.com)
    #[arg(long, default_value = DEFAULT_RPC)]
    rpc: String,

    /// write the IDL JSON here instead of stdout
    #[arg(long)]
    out: Option<PathBuf>,

    /// committed IDL JSON to summarize differences against (to stderr)
    #[arg(long)]
    compare: Option<PathBuf>,

    /// with --out, also write an 'onchain' provenance record here for the IDL just written
    #[arg(long)]
    provenance: Option<PathBuf>,

    /// write a 'repo' provenance record for an existing IDL: https URL of the repo it came from
    #[arg(long)]
    record_repo: Option<String>,

    /// full 40-hex commit of the repo the IDL came from (with --record-repo)
    #[arg(long)]
    commit: Option<String>,

    /// path of the IDL inside that repo (with --record-repo)
    #[arg(long)]
    path: Option<String>,

    /// write an 'issuer' provenance record for an existing IDL: free text naming who supplied it
    #[arg(long)]
    record_issuer: Option<String>,

    /// write an 'unknown' provenance record for an existing IDL: free text on why the origin can't be established
    #[arg(long)]
    record_unknown: Option<String>,

    /// free-text notes for --record-issuer
    #[arg(long, default_value = "")]
    notes: String,

    /// existing IDL file the record mode describes
    #[arg(long)]
    idl: Option<PathBuf>,

    /// program id (base58) the record mode writes the record for
    #[arg(long = "program-id")]
    record_program_id: Option<String>,
}

impl Cli {
    /// How many record modes are selected (presence, not emptiness: the
    /// empty-value errors come later, exactly like the Python script).
    fn record_mode_count(&self) -> usize {
        [
            self.record_repo.is_some(),
            self.record_issuer.is_some(),
            self.record_unknown.is_some(),
        ]
        .into_iter()
        .filter(|selected| *selected)
        .count()
    }
}

/// Run the tool. Returns the process exit code; `Err` becomes code 1.
fn run(cli: &Cli) -> Result<i32> {
    let record_modes = cli.record_mode_count();
    if record_modes > 0 {
        return run_record_mode(cli, record_modes);
    }
    let Some(program_id) = cli.program_id.as_deref() else {
        // A missing positional argument is a usage error, like clap's.
        eprintln!("error: program_id is required unless recording a provenance record");
        return Ok(EXIT_USAGE);
    };
    let rpc = HttpRpc::new(&cli.rpc)?;
    run_fetch(cli, &rpc, program_id, &mut std::io::stderr().lock())
}

/// Fetch mode. Progress and the compare summary go to `stderr`.
fn run_fetch(
    cli: &Cli,
    rpc: &dyn Rpc,
    program_id: &str,
    stderr: &mut dyn std::io::Write,
) -> Result<i32> {
    let program = parse_program_id(program_id)?;
    let address = idl_address(&program)?;
    let info = rpc.get_account_info(&address.to_string(), None)?;
    let Some(data) = info.data else {
        writeln!(
            stderr,
            "{program_id} has no on-chain Anchor IDL (account {address} not found)"
        )?;
        return Ok(EXIT_NO_IDL);
    };
    let idl = decode_idl_account(&data)?;
    let text = format!("{}\n", json::pretty(&idl));
    // Read the --compare file before --out is written: with the same path
    // for both, reading it afterwards would compare the IDL with itself.
    let committed = cli
        .compare
        .as_deref()
        .map(|committed_path| -> Result<Json> {
            let committed_text = fs::read_to_string(committed_path)
                .with_context(|| format!("failed to read {}", committed_path.display()))?;
            json::parse(&committed_text)
                .map_err(anyhow::Error::msg)
                .with_context(|| format!("{} is not valid JSON", committed_path.display()))
        })
        .transpose()?;
    if let Some(out) = &cli.out {
        write_text_file(out, &text)?;
    } else {
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(text.as_bytes())
            .context("failed to write the IDL JSON to stdout")?;
        stdout.flush().context("failed to flush stdout")?;
    }
    writeln!(stderr, "IDL account: {address}")?;
    if let Some(committed) = &committed {
        for line in compare::compare_lines(&idl, committed)? {
            writeln!(stderr, "{line}")?;
        }
    }
    if let Some(provenance) = &cli.provenance {
        if cli.out.is_none() {
            bail!("--provenance requires --out (the record hashes the exact IDL bytes written)");
        }
        // The slot is context in the record, never a reason to fail a
        // fetch: any failure along the way means "unknown".
        let last_deployed = program_last_deployed_slot(rpc, program_id);
        let record_text = record::onchain_record(
            program_id,
            &sha256_hex(text.as_bytes()),
            &utc_now_iso(),
            &address.to_string(),
            info.slot,
            last_deployed,
        );
        write_text_file(provenance, &record_text)?;
        writeln!(stderr, "provenance record: {}", provenance.display())?;
        writeln!(stderr, "rpc slot: {}", info.slot)?;
        match last_deployed {
            Some(slot) => writeln!(stderr, "program last deployed slot: {slot}")?,
            None => writeln!(stderr, "program last deployed slot: unknown")?,
        }
    }
    Ok(0)
}

fn run_record_mode(cli: &Cli, mode_count: usize) -> Result<i32> {
    if mode_count > 1 {
        bail!("pass at most one of --record-repo, --record-issuer, --record-unknown");
    }
    if cli.program_id.is_some() {
        bail!("record modes take the program id via --program-id, not the positional argument");
    }
    if (cli.commit.is_some() || cli.path.is_some()) && cli.record_repo.is_none() {
        bail!("--commit and --path only apply to --record-repo");
    }
    if !cli.notes.is_empty() && cli.record_issuer.is_none() {
        bail!("--notes only applies to --record-issuer");
    }
    for (flag, value) in [
        ("--out", &cli.out),
        ("--compare", &cli.compare),
        ("--provenance", &cli.provenance),
    ] {
        if value.is_some() {
            bail!("{flag} only applies to an on-chain fetch, not to a record mode");
        }
    }
    let (Some(idl), Some(record_program_id)) =
        (cli.idl.as_deref(), cli.record_program_id.as_deref())
    else {
        bail!("record modes need --idl FILE and --program-id ID");
    };
    if !idl.is_file() {
        bail!("{} not found", idl.display());
    }
    Pubkey::from_str(record_program_id)
        .map_err(|e| anyhow::anyhow!("invalid --program-id: {e}"))?;

    let idl_bytes = fs::read(idl).with_context(|| format!("failed to read {}", idl.display()))?;
    let idl_sha256 = sha256_hex(&idl_bytes);
    let recorded_at = utc_now_iso();

    let record_text = if let Some(repo) = cli.record_repo.as_deref() {
        if !repo.starts_with("https://") {
            bail!("--record-repo must be an https URL");
        }
        let (Some(commit), Some(path)) = (cli.commit.as_deref(), cli.path.as_deref()) else {
            bail!("--record-repo needs --commit and --path");
        };
        if !is_full_sha(commit) {
            bail!("--commit must be a full 40-character lowercase hex SHA");
        }
        if path.is_empty() {
            bail!("--path must not be empty");
        }
        record::repo_record(
            record_program_id,
            &idl_sha256,
            &recorded_at,
            repo,
            commit,
            path,
        )
    } else if let Some(issuer) = cli.record_issuer.as_deref() {
        if issuer.is_empty() {
            bail!("--record-issuer must not be empty");
        }
        record::issuer_record(
            record_program_id,
            &idl_sha256,
            &recorded_at,
            issuer,
            &cli.notes,
        )
    } else if let Some(unknown) = cli.record_unknown.as_deref() {
        if unknown.is_empty() {
            bail!("--record-unknown must not be empty (say why the origin is unknown)");
        }
        record::unknown_record(record_program_id, &idl_sha256, &recorded_at, unknown)
    } else {
        bail!("record mode not selected");
    };

    let record_path = record_path_for(Path::new(idl))?;
    write_text_file(&record_path, &record_text)?;
    eprintln!("provenance record: {}", record_path.display());
    Ok(0)
}

fn write_text_file(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text.as_bytes()).with_context(|| format!("failed to write {}", path.display()))
}

/// Parse the process arguments and run. Returns the exit code.
pub fn main() -> i32 {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            1
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::rpc::AccountInfo;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;

    /// The System program id: valid base58.
    const PROGRAM_ID: &str = "11111111111111111111111111111111";
    const ONCHAIN_IDL: &str =
        "{\"instructions\": [{\"name\": \"noop\", \"accounts\": [], \"args\": []}]}";
    const COMMITTED_IDL: &str =
        "{\"instructions\": [{\"name\": \"old\", \"accounts\": [], \"args\": []}]}\n";

    /// Serves one canned getAccountInfo reply for every address.
    struct FakeRpc {
        data: Option<Vec<u8>>,
    }

    impl Rpc for FakeRpc {
        fn get_account_info(
            &self,
            _address: &str,
            _data_slice: Option<(u64, u64)>,
        ) -> Result<AccountInfo> {
            Ok(AccountInfo {
                data: self.data.clone(),
                owner: self.data.as_ref().map(|_| PROGRAM_ID.to_string()),
                slot: 42,
            })
        }
    }

    /// Anchor IDL account bytes: discriminator, authority, u32 LE length,
    /// zlib-compressed JSON.
    fn idl_account_payload(idl_json_text: &str) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(idl_json_text.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut data = Vec::new();
        data.extend_from_slice(&[7u8; 8]);
        data.extend_from_slice(&[0u8; 32]);
        data.extend_from_slice(&u32::try_from(compressed.len()).unwrap().to_le_bytes());
        data.extend_from_slice(&compressed);
        data
    }

    fn parse_cli(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("solana-idl-fetch").chain(args.iter().copied()))
            .unwrap()
    }

    #[test]
    fn compare_against_the_out_path_reads_the_committed_idl_first() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("idl.json");
        fs::write(&path, COMMITTED_IDL).unwrap();
        let path_arg = path.to_string_lossy().into_owned();
        let cli = parse_cli(&[PROGRAM_ID, "--out", &path_arg, "--compare", &path_arg]);
        let rpc = FakeRpc {
            data: Some(idl_account_payload(ONCHAIN_IDL)),
        };
        let mut stderr = Vec::new();
        let code = run_fetch(&cli, &rpc, PROGRAM_ID, &mut stderr).unwrap();
        assert_eq!(code, 0);
        let stderr = String::from_utf8(stderr).unwrap();
        // The committed file was compared before being overwritten.
        assert!(stderr.contains("identical: no"), "{stderr}");
        assert!(stderr.contains("added: noop"), "{stderr}");
        assert!(stderr.contains("removed: old"), "{stderr}");
        // And --out now holds the on-chain IDL.
        let written = json::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            json::canonical(&written),
            json::canonical(&json::parse(ONCHAIN_IDL).unwrap())
        );
    }

    #[test]
    fn unreadable_compare_file_leaves_out_unwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out.json");
        let missing = tmp.path().join("missing.json");
        let cli = parse_cli(&[
            PROGRAM_ID,
            "--out",
            &out.to_string_lossy(),
            "--compare",
            &missing.to_string_lossy(),
        ]);
        let rpc = FakeRpc {
            data: Some(idl_account_payload(ONCHAIN_IDL)),
        };
        assert!(run_fetch(&cli, &rpc, PROGRAM_ID, &mut Vec::new()).is_err());
        assert!(!out.exists());
    }

    #[test]
    fn missing_idl_account_exits_3() {
        let cli = parse_cli(&[PROGRAM_ID]);
        let rpc = FakeRpc { data: None };
        let mut stderr = Vec::new();
        let code = run_fetch(&cli, &rpc, PROGRAM_ID, &mut stderr).unwrap();
        assert_eq!(code, EXIT_NO_IDL);
        assert_eq!(code, 3);
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(stderr.contains("has no on-chain Anchor IDL"), "{stderr}");
    }
}
