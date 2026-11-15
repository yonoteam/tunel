//! Shared by cardlink, cp_fence, e2e, pairing, serve, shutdown, and version;
//! each target declares only the helper files it uses.

pub(crate) fn provision_tls(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let ca = tunneld::provision::generate_ca("127.0.0.1").unwrap();
    let (cert_pem, key_pem) = tunneld::provision::generate_server_cert(&ca, "127.0.0.1").unwrap();
    let cert_path = dir.join("tls.crt");
    let key_path = dir.join("tls.key");
    std::fs::write(&cert_path, cert_pem).unwrap();
    std::fs::write(&key_path, key_pem).unwrap();
    (cert_path, key_path)
}
