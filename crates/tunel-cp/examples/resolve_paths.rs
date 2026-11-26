//! JSON-lines adapter for the path-form precision harness. It is not a daemon.
use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde::Deserialize;

#[derive(Deserialize)]
struct Request {
    root: PathBuf,
    candidates: Vec<String>,
}

fn main() -> anyhow::Result<()> {
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for line in std::io::stdin().lock().lines() {
        let request: Request = serde_json::from_str(&line?)?;
        let resolved =
            tunel_cp::resolve_paths::resolve_candidates(&request.root, &request.candidates);
        let results: Vec<_> = resolved.iter().map(|(path, _)| path).collect();
        let reasons: Vec<_> = resolved
            .iter()
            .map(|(_, reason)| format!("{reason:?}").to_lowercase())
            .collect();
        serde_json::to_writer(
            &mut out,
            &serde_json::json!({"results": results, "reasons": reasons}),
        )?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}
