//! WireGuard client enrollment helpers: allocate the next free tunnel address
//! and render the peer block appended to the server's `wg0.conf`. These are
//! pure so the allocation logic is unit-testable without touching the
//! interface; the CLI subcommand performs the privileged `wg set` and append.

use std::collections::HashSet;

/// Lowest unused host octet in `<subnet_base>.0/24`, scanning the addresses
/// already present in an existing `wg0.conf` (`Address` and `AllowedIPs`
/// lines). `.1` is the server and always taken; devices count up from `.2`.
/// Errors if the `/24` is full.
pub fn next_free_host(conf_text: &str, subnet_base: &str) -> anyhow::Result<u8> {
    let prefix = format!("{subnet_base}.");
    let mut used: HashSet<u8> = HashSet::new();
    used.insert(1); // server always holds .1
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

/// The `[Peer]` block appended to `wg0.conf` for a freshly enrolled device.
///
/// Two comment lines sit above the section header, and their **order is
/// load-bearing**. `enrolled_at_ms` is the whole input to the address-reuse
/// guard that decides whether a peer may be removed for a given record
/// (`tunel_wg_helper::verify::enrolment_allows_removal`), and the reader that
/// feeds it — `proto::wg_conf::peer_enrolled_at` — takes the first comment
/// above the block that parses as a number after the word `enrolled`. `label`
/// is operator-supplied text: a device called `enrolled 1 long ago` would
/// otherwise date its own block to the epoch, and a peer dated before every
/// record is a peer any revoke may remove. Writing the date first means the
/// label can never be read as one.
///
/// `label` is recorded for operator legibility, and for nothing else.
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

/// What a `--dry-run` peer removal says it would do.
///
/// Rendered rather than printed inline so the sentences are testable without
/// running the command, and so the two halves an operator has to check — the
/// live interface and the file on disk — are always both named. They are two
/// separate places a peer can exist, and a removal that mentioned only one
/// would leave the other unaccounted for.
///
/// `block_present` is the answer to "does the config file name this key",
/// asked before anything is touched. A key the interface holds and the file
/// never named is an ordinary state — a peer added with `wg set` by hand, or
/// one whose block a previous removal already took — and it has to be said out
/// loud, because an operator who is told a file will change and then finds it
/// identical has no way to tell that from a command that did nothing.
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
