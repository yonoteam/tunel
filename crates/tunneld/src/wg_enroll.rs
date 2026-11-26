//! Allocate addresses and render peer blocks without interface access so
//! tests need no privilege. The CLI applies the config append and `wg set`.

use std::collections::HashSet;

/// Reserve `.1` for the server and allocate from `.2` through `.254`.
/// Read used addresses from both `Address` and `AllowedIPs` lines in the
/// configured `/24`. Refuse when no device address remains.
pub fn next_free_host(conf_text: &str, subnet_base: &str) -> anyhow::Result<u8> {
    let prefix = format!("{subnet_base}.");
    let mut used: HashSet<u8> = HashSet::new();
    used.insert(1);
    for line in conf_text.lines() {
        let line = line.trim();
        let value = line
            .strip_prefix("AllowedIPs")
            .or_else(|| line.strip_prefix("Address"));
        let Some(rest) = value else { continue };
        let rest = rest.trim_start_matches([' ', '=']).trim();
        for token in rest.split(',') {
            let ip = token.trim().split('/').next().unwrap_or("");
            if let Some(host) = ip.strip_prefix(&prefix) {
                if let Ok(h) = host.parse::<u8>() {
                    used.insert(h);
                }
            }
        }
    }
    (2u8..=254)
        .find(|h| !used.contains(h))
        .ok_or_else(|| anyhow::anyhow!("wg subnet {subnet_base}.0/24 is full"))
}

/// Write the enrolment timestamp before the operator's label. The
/// address-reuse guard uses `proto::wg_conf::peer_enrolled_at`, which
/// reads the first numeric `enrolled` comment above the block. A label
/// such as `enrolled 1 long ago` must not override that timestamp and
/// allow revocation of a peer newer than the target device record.
/// The label is for operator reference only.
pub fn render_peer_block(
    client_pub: &str,
    host: u8,
    subnet_base: &str,
    label: &str,
    enrolled_at_ms: u64,
) -> String {
    format!(
        "\n# enrolled {enrolled_at_ms}\n# {label}\n[Peer]\nPublicKey = {client_pub}\n\
         AllowedIPs = {subnet_base}.{host}/32\n"
    )
}

/// Describe both live-interface removal and config-file removal for
/// `--dry-run`, with testable output independent of command execution.
///
/// The `block_present` flag records whether the file contains the key
/// before removal. A peer added by `wg set`, or one whose block was
/// already removed, can exist only on the interface. Report that the
/// file will remain unchanged so the operator can distinguish this
/// case from a command that did nothing.
pub fn render_peer_removal(iface: &str, peer_pub: &str, conf: &str, block_present: bool) -> String {
    let file_line = if block_present {
        format!("# would remove the [Peer] block naming {peer_pub} from {conf}")
    } else {
        format!("# {conf} names no block for {peer_pub}: the file would not change")
    };
    format!(
        "# dry-run: no changes applied\n\
         # would run: wg set {iface} peer {peer_pub} remove\n\
         {file_line}\n"
    )
}
