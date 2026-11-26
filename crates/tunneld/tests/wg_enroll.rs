use tunneld::wg_enroll::{next_free_host, render_peer_block, render_peer_removal};

#[test]
fn next_free_host_starts_at_2_on_a_server_only_conf() {
    let conf = "[Interface]\nPrivateKey = X\nAddress = 10.7.0.1/24\nListenPort = 51820\n";
    assert_eq!(next_free_host(conf, "10.7.0").unwrap(), 2);
}

#[test]
fn next_free_host_skips_existing_peers_and_fills_the_lowest_gap() {
    let conf = "\
[Interface]
Address = 10.7.0.1/24
[Peer]
AllowedIPs = 10.7.0.2/32
[Peer]
AllowedIPs = 10.7.0.4/32
";
    assert_eq!(next_free_host(conf, "10.7.0").unwrap(), 3);
}

#[test]
fn next_free_host_errors_when_the_subnet_is_full() {
    let mut conf = String::from("[Interface]\nAddress = 10.7.0.1/24\n");
    for h in 2..=254 {
        conf.push_str(&format!("[Peer]\nAllowedIPs = 10.7.0.{h}/32\n"));
    }
    assert!(next_free_host(&conf, "10.7.0").is_err());
}

#[test]
fn render_peer_block_carries_pubkey_allowed_ip_and_label() {
    let block = render_peer_block("PUBKEY==", 5, "10.7.0", "iphone", 1_725_000_000_000);
    assert!(block.contains("[Peer]"));
    assert!(block.contains("PublicKey = PUBKEY=="));
    assert!(block.contains("AllowedIPs = 10.7.0.5/32"));
    assert!(block.contains("# iphone"));
}

/// Read the emitted timestamp through `proto::wg_conf::peer_enrolled_at`, the parser used
/// by the address-reuse guard. Checking only date text would miss a writer/parser mismatch.
#[test]
fn the_enrolment_date_written_here_is_the_one_the_reuse_guard_reads() {
    let conf = format!(
        "[Interface]\nAddress = 10.7.0.1/24\n{}",
        render_peer_block("PUBKEY==", 5, "10.7.0", "iphone", 1_725_000_000_000)
    );
    assert_eq!(
        proto::wg_conf::peer_enrolled_at(&conf, "PUBKEY=="),
        Some(1_725_000_000_000),
        "the guard could not read the date this block wrote: {conf}"
    );
}

/// The guard reads the first parseable line above the peer block. Put the actual enrolment
/// timestamp before the operator label so `enrolled 1` in a label cannot supply a false
/// date.
#[test]
fn a_label_that_looks_like_a_date_does_not_become_one() {
    let conf = format!(
        "[Interface]\nAddress = 10.7.0.1/24\n{}",
        render_peer_block(
            "PUBKEY==",
            5,
            "10.7.0",
            "enrolled 1 long ago",
            1_725_000_000_000
        )
    );
    assert_eq!(
        proto::wg_conf::peer_enrolled_at(&conf, "PUBKEY=="),
        Some(1_725_000_000_000),
        "the label was read as the enrolment date: {conf}"
    );
}

/// Remove the enrolment date with its peer block so it cannot be interpreted as the next
/// peer’s date.
#[test]
fn the_block_this_writes_comes_out_whole() {
    let conf = format!(
        "[Interface]\nAddress = 10.7.0.1/24\n{}{}",
        render_peer_block("AAA=", 5, "10.7.0", "iphone", 1_725_000_000_000),
        render_peer_block("BBB=", 6, "10.7.0", "laptop", 1_726_000_000_000)
    );
    let out = proto::wg_conf::remove_peer_block(&conf, "AAA=").expect("AAA= is in the file");
    assert!(!out.contains("AAA="), "the key survived: {out}");
    assert!(!out.contains("iphone"), "the label was orphaned: {out}");
    assert!(
        !out.contains("1725000000000"),
        "the date was orphaned: {out}"
    );
    assert_eq!(
        proto::wg_conf::peer_enrolled_at(&out, "BBB="),
        Some(1_726_000_000_000),
        "the survivor's date moved: {out}"
    );
}

/// A dry run must describe interface and config changes precisely enough to compare against
/// `wg show` and the file.
#[test]
fn a_dry_run_names_the_interface_the_key_and_the_file() {
    let said = render_peer_removal("wg0", "PUBKEY==", "/etc/wireguard/wg0.conf", true);
    assert!(said.contains("wg set wg0 peer PUBKEY== remove"), "{said}");
    assert!(said.contains("/etc/wireguard/wg0.conf"), "{said}");
    assert!(said.contains("no changes applied"), "{said}");

    // Explain that an interface-only peer has no config block to edit, or an unchanged file
    // could be mistaken for command failure.
    let orphan = render_peer_removal("wg0", "PUBKEY==", "/etc/wireguard/wg0.conf", false);
    assert!(
        orphan.contains("wg set wg0 peer PUBKEY== remove"),
        "{orphan}"
    );
    assert!(
        orphan.contains("names no block"),
        "an absent block must be said out loud: {orphan}"
    );
}
