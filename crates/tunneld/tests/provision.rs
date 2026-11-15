use base64::Engine as _;
use tunneld::provision;
use x509_parser::extensions::{GeneralName, ParsedExtension};

#[test]
fn ca_has_critical_name_constraints_and_signs_server_cert() {
    let ca = provision::generate_ca("10.7.0.1").unwrap();
    assert!(ca.ca_cert_pem.contains("BEGIN CERTIFICATE"));
    let (_, cert) = x509_parser::pem::parse_x509_pem(ca.ca_cert_pem.as_bytes()).unwrap();
    let der = cert.parse_x509().unwrap();
    let ext = der
        .extensions()
        .iter()
        .find(|e| e.oid.to_id_string() == "2.5.29.30")
        .expect("nameConstraints present");
    assert!(
        ext.critical,
        "nameConstraints MUST be critical (iOS requirement)"
    );

    // The extension doesn't just exist and claim criticality — it must actually
    // restrict the permitted subtree to this host as an IP /32, with nothing
    // excluded (a regression that broadened the subtree or swapped
    // permitted/excluded would still pass a critical-only check).
    let ParsedExtension::NameConstraints(nc) = ext.parsed_extension() else {
        panic!("expected NameConstraints parsed extension");
    };
    let permitted = nc
        .permitted_subtrees
        .as_ref()
        .expect("permitted_subtrees present");
    assert_eq!(permitted.len(), 1, "expected exactly one permitted subtree");
    match &permitted[0].base {
        GeneralName::IPAddress(bytes) => {
            assert!(
                bytes.starts_with(&[10, 7, 0, 1]),
                "permitted IPAddress subtree must restrict to 10.7.0.1, got {bytes:?}"
            );
        }
        other => panic!("expected IPAddress general name, got {other:?}"),
    }
    assert!(
        nc.excluded_subtrees.is_none() || nc.excluded_subtrees.as_ref().unwrap().is_empty(),
        "excluded_subtrees must be empty for a correctly scoped CA"
    );

    // The CA signs a usable server cert.
    let (cert_pem, key_pem) = provision::generate_server_cert(&ca, "10.7.0.1").unwrap();
    assert!(cert_pem.contains("BEGIN CERTIFICATE"));
    assert!(key_pem.contains("PRIVATE KEY"));
}

#[test]
fn generate_ca_dns_host_constrains_to_dns_name() {
    let ca = provision::generate_ca("vpn.example.com").unwrap();
    let (_, cert) = x509_parser::pem::parse_x509_pem(ca.ca_cert_pem.as_bytes()).unwrap();
    let der = cert.parse_x509().unwrap();
    let ext = der
        .extensions()
        .iter()
        .find(|e| e.oid.to_id_string() == "2.5.29.30")
        .expect("nameConstraints present");
    assert!(
        ext.critical,
        "nameConstraints MUST be critical (iOS requirement)"
    );

    let ParsedExtension::NameConstraints(nc) = ext.parsed_extension() else {
        panic!("expected NameConstraints parsed extension");
    };
    let permitted = nc
        .permitted_subtrees
        .as_ref()
        .expect("permitted_subtrees present");
    assert_eq!(permitted.len(), 1, "expected exactly one permitted subtree");
    match &permitted[0].base {
        GeneralName::DNSName(name) => {
            assert_eq!(*name, "vpn.example.com");
        }
        other => panic!("expected DNSName general name, got {other:?}"),
    }
    assert!(
        nc.excluded_subtrees.is_none() || nc.excluded_subtrees.as_ref().unwrap().is_empty(),
        "excluded_subtrees must be empty for a correctly scoped CA"
    );
}

#[test]
fn wg_and_vapid_keys_are_well_formed() {
    let (priv_b64, pub_b64) = provision::generate_wg_keypair();
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&priv_b64)
            .unwrap()
            .len(),
        32
    );
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&pub_b64)
            .unwrap()
            .len(),
        32
    );
    let vapid = provision::generate_vapid_pem().unwrap();
    assert!(std::str::from_utf8(&vapid).unwrap().contains("PRIVATE KEY"));
}

#[test]
fn provision_writes_vapid_public_key_base64url() {
    let vapid_pem = tunneld::provision::generate_vapid_pem().unwrap();
    let pub_b64u = tunneld::provision::vapid_public_key_b64url(&vapid_pem).unwrap();
    // base64url, no padding, decodes to a 65-byte uncompressed P-256 point (0x04 || X || Y)
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&pub_b64u)
        .unwrap();
    assert_eq!(raw.len(), 65);
    assert_eq!(raw[0], 0x04);
}
