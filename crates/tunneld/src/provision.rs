use base64::Engine as _;

pub struct CaMaterial {
    pub ca_cert_pem: String,
    pub ca_key_pem: String,
}

fn subtree(host: &str) -> rcgen::GeneralSubtree {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => {
            let (net, len) = match ip {
                std::net::IpAddr::V4(v4) => (std::net::IpAddr::V4(v4), 32),
                std::net::IpAddr::V6(v6) => (std::net::IpAddr::V6(v6), 128),
            };
            rcgen::GeneralSubtree::IpAddress(rcgen::CidrSubnet::from_addr_prefix(net, len))
        }
        Err(_) => rcgen::GeneralSubtree::DnsName(host.to_string()),
    }
}

pub fn generate_ca(host: &str) -> anyhow::Result<CaMaterial> {
    let mut params = rcgen::CertificateParams::new(vec![])?;
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.distinguished_name = {
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(
            rcgen::DnType::CommonName,
            format!("tunel local CA ({host})"),
        );
        dn
    };
    // Constrained to this host, and measured to be necessary: iOS grants a
    // user-installed CA full trust, so an unconstrained one could vouch for
    // any site the phone visits. This bounds the damage of the private key
    // beside it to the single name this daemon serves.
    params.name_constraints = Some(rcgen::NameConstraints {
        permitted_subtrees: vec![subtree(host)],
        excluded_subtrees: vec![],
    });
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    Ok(CaMaterial {
        ca_cert_pem: cert.pem(),
        ca_key_pem: key.serialize_pem(),
    })
}

pub fn generate_server_cert(ca: &CaMaterial, host: &str) -> anyhow::Result<(String, String)> {
    let ca_key = rcgen::KeyPair::from_pem(&ca.ca_key_pem)?;
    let ca_params = rcgen::CertificateParams::from_ca_cert_pem(&ca.ca_cert_pem)?;
    let ca_cert = ca_params.self_signed(&ca_key)?; // reconstruct issuer for signing

    let mut params = rcgen::CertificateParams::new(vec![host.to_string()])?;
    // Distinguish independently keyed issuers with the same host/subject name.
    params.use_authority_key_identifier_extension = true;
    params.distinguished_name = {
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, host);
        dn
    };
    let key = rcgen::KeyPair::generate()?;
    let cert = params.signed_by(&key, &ca_cert, &ca_key)?;
    Ok((cert.pem(), key.serialize_pem()))
}

pub fn generate_wg_keypair() -> (String, String) {
    let kp = snow::Builder::new(proto::noise::XX.parse().unwrap())
        .generate_keypair()
        .expect("wg keygen");
    let b64 = base64::engine::general_purpose::STANDARD;
    (b64.encode(&kp.private), b64.encode(&kp.public))
}

pub fn generate_vapid_pem() -> anyhow::Result<Vec<u8>> {
    use p256::elliptic_curve::Generate as _;
    use p256::pkcs8::EncodePrivateKey;
    let sk = p256::SecretKey::try_generate()?;
    Ok(sk.to_pkcs8_pem(Default::default())?.as_bytes().to_vec())
}

/// Derive the VAPID application server key (uncompressed P-256 public point,
/// base64url no-pad) the browser passes to `pushManager.subscribe`.
pub fn vapid_public_key_b64url(vapid_pem: &[u8]) -> anyhow::Result<String> {
    use p256::elliptic_curve::sec1::ToSec1Point;
    use p256::pkcs8::DecodePrivateKey;
    let sk = p256::SecretKey::from_pkcs8_pem(std::str::from_utf8(vapid_pem)?)?;
    let point = sk.public_key().to_sec1_point(false); // uncompressed 0x04||X||Y
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(point.as_bytes()))
}
