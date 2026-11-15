/// Render a WireGuard client config. AllowedIPs routes only the tunnel subnet
/// (split tunnel) so the phone's other traffic is unaffected.
pub fn render_client_config(
    device_priv_b64: &str,
    device_ip: &str,
    server_pub_b64: &str,
    endpoint: &str,
    dns: Option<&str>,
) -> String {
    let subnet = device_ip
        .rsplit_once('.')
        .map(|(p, _)| format!("{p}.0/24"))
        .unwrap_or_else(|| "10.7.0.0/24".to_string());
    let dns_line = match dns {
        Some(d) => format!("DNS = {d}\n"),
        None => String::new(),
    };
    format!(
        "[Interface]\n\
         PrivateKey = {device_priv_b64}\n\
         Address = {device_ip}/32\n\
         {dns_line}\n\
         [Peer]\n\
         PublicKey = {server_pub_b64}\n\
         Endpoint = {endpoint}\n\
         AllowedIPs = {subnet}\n\
         PersistentKeepalive = 25\n"
    )
}
