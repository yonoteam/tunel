#[test]
fn render_client_config_is_well_formed() {
    let cfg = tunneld::wg::render_client_config(
        "PRIVB64=",
        "10.7.0.2",
        "SRVPUBB64=",
        "vpn.example.com:51820",
        Some("10.7.0.1"),
    );
    assert!(cfg.contains("[Interface]"));
    assert!(cfg.contains("PrivateKey = PRIVB64="));
    assert!(cfg.contains("Address = 10.7.0.2/32"));
    assert!(cfg.contains("DNS = 10.7.0.1"));
    assert!(cfg.contains("[Peer]"));
    assert!(cfg.contains("PublicKey = SRVPUBB64="));
    assert!(cfg.contains("Endpoint = vpn.example.com:51820"));
    assert!(cfg.contains("AllowedIPs = 10.7.0.0/24"));
    assert!(cfg.contains("PersistentKeepalive = 25"));
}
