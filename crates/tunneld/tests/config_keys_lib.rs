use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "../../tunel-updated/tests/common/run.rs"]
mod run;
use run::run_with_timeout;

fn repo_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn fixture() -> tempfile::TempDir {
    let scratch = repo_root().join("tmp/step4-task1");
    std::fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::Builder::new()
        .prefix("config-keys-")
        .tempdir_in(scratch)
        .unwrap();
    // Render the shipped templates without the optional key, as on a server
    // installed before preview_socket was written explicitly.
    for name in ["cp", "tunneld"] {
        let template =
            std::fs::read_to_string(repo_root().join(format!("deploy/{name}.toml.example")))
                .unwrap();
        let rendered = template
            .replace("__PREFIX__", dir.path().to_str().unwrap())
            .replace("__HOST__", "10.7.0.1")
            .replace("__WG_ADDR__", "10.7.0.1")
            .replace("__WG_ENDPOINT__", "vpn.example.com:51820")
            .replace("__WG_SERVER_PUB__", "test-public-key")
            .lines()
            .filter(|line| !line.trim_start().starts_with("preview_socket"))
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        let doc: toml::Table = toml::from_str(&rendered).unwrap();
        assert!(!doc.contains_key("preview_socket"));
        std::fs::write(dir.path().join(format!("{name}.toml")), rendered).unwrap();
    }
    dir
}

fn library(prefix: &Path, body: &str) -> Output {
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(format!(
            "set -euo pipefail; . scripts/lib/config-keys.sh; {body}"
        ))
        .current_dir(repo_root())
        .env("P", prefix)
        .env("UPDATER_STORE", prefix.join("updater-store"));
    run_with_timeout(cmd, "config-keys library", "killed")
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

const ENSURE: &str =
    "config_keys_preflight \"$P\"; ensure_config_keys \"$P\" \"$P/state/preview.sock\"";

fn assert_preview_at_top_level(prefix: &Path) {
    for name in ["cp", "tunneld"] {
        let text = std::fs::read_to_string(prefix.join(format!("{name}.toml"))).unwrap();
        let doc: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(
            doc.get("preview_socket").and_then(toml::Value::as_str),
            Some(prefix.join("state/preview.sock").to_str().unwrap()),
            "{name}.toml must name the shared socket at the top level"
        );
    }
}

#[test]
fn library_runs_under_set_e() {
    let dir = fixture();
    success(library(dir.path(), ENSURE));
    assert_preview_at_top_level(dir.path());
}

#[test]
fn preflight_refuses_an_unanchored_tunneld_toml_and_changes_nothing() {
    let dir = fixture();
    std::fs::write(
        dir.path().join("tunneld.toml"),
        "listen = \"127.0.0.1:9443\"\n",
    )
    .unwrap();
    let before =
        ["cp.toml", "tunneld.toml"].map(|name| std::fs::read(dir.path().join(name)).unwrap());
    let output = library(dir.path(), "config_keys_preflight \"$P\"");
    assert!(
        !output.status.success(),
        "unanchored config must be refused"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("REFUSING:"), "stderr={stderr}");
    for (name, bytes) in ["cp.toml", "tunneld.toml"].into_iter().zip(before) {
        assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), bytes);
    }
}

#[test]
fn deploy_pending_guard_refuses() {
    let dir = fixture();
    let store = dir.path().join("updater-store");
    std::fs::create_dir(&store).unwrap();
    std::fs::write(store.join("watchdog.json"), "{}").unwrap();
    let output = library(dir.path(), "refuse_if_deploy_pending \"$UPDATER_STORE\"");
    assert!(!output.status.success(), "pending deploy must be refused");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "REFUSING: a phone-approved deploy is still being checked ({}/watchdog.json exists). The updater restores the previous build if no device confirms the new one, which would undo this update. Wait for the result on the phone (at most five minutes after the restart), then run this again.\n",
            store.display()
        )
    );
}

#[test]
fn ensure_is_idempotent() {
    let dir = fixture();
    success(library(dir.path(), ENSURE));
    let before =
        ["cp.toml", "tunneld.toml"].map(|name| std::fs::read(dir.path().join(name)).unwrap());
    success(library(dir.path(), ENSURE));
    for (name, bytes) in ["cp.toml", "tunneld.toml"].into_iter().zip(before) {
        let after = std::fs::read(dir.path().join(name)).unwrap();
        assert!(after == bytes, "the second ensure must leave {name} alone");
        let text = String::from_utf8(after).unwrap();
        assert_eq!(
            text.lines()
                .filter(|line| line.trim_start().starts_with("preview_socket ="))
                .count(),
            1,
            "{name} must have exactly one preview_socket line"
        );
    }
    assert_preview_at_top_level(dir.path());
}
