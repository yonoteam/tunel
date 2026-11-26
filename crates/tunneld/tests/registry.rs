use tunneld::registry::{owner_to_restore, Registry, RegistryError, MAX_NOTIFY_MODELS};

/// The daemon-owned registry is mode `0600`, so desk `pair` and `issue-token` commands
/// require root. Saving replaces its inode by rename. A root writer must restore the
/// original owner or the daemon cannot write afterward. This ownership failure caused a
/// pairing failure on the first live deployment.
#[test]
fn a_root_write_gives_the_registry_back_to_the_daemon() {
    assert_eq!(
        owner_to_restore(Some((998, 998)), 0),
        Some((998, 998)),
        "root replacing the daemon's file must restore the daemon's ownership"
    );
}

/// The registry does not attempt ownership restoration during ordinary daemon saves. An
/// unprivileged chown could fail every save.
#[test]
fn the_daemon_writing_its_own_registry_restores_nothing() {
    assert_eq!(owner_to_restore(Some((998, 998)), 998), None);
}

/// The registry skips redundant ownership restoration on a root-owned registry to avoid
/// unnecessary chown failures.
#[test]
fn a_root_owned_registry_needs_no_restoring() {
    assert_eq!(owner_to_restore(Some((0, 0)), 0), None);
}

#[test]
fn a_registry_that_does_not_exist_yet_has_no_owner_to_restore() {
    assert_eq!(owner_to_restore(None, 0), None);
}

fn setup() -> (tempfile::TempDir, Registry) {
    let dir = tempfile::tempdir().unwrap();
    let reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    (dir, reg)
}

#[test]
fn token_roundtrip_and_single_use() {
    let (_d, mut reg) = setup();
    let t = reg.issue_token(60_000).unwrap();
    assert_eq!(t.len(), 32);
    assert!(reg.redeem_token(&t).is_ok());
    assert!(matches!(
        reg.redeem_token(&t),
        Err(RegistryError::UnknownToken)
    ));
}

#[test]
fn expired_token_rejected() {
    let (_d, mut reg) = setup();
    let t = reg.issue_token(0).unwrap();
    proto::testing::window(
        std::time::Duration::from_millis(5),
        "the zero lifetime runs out",
    );
    assert!(matches!(
        reg.redeem_token(&t),
        Err(RegistryError::ExpiredToken)
    ));
}

#[test]
fn enroll_persists_and_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let noise_pub = vec![7u8; 32];
    let device_id = {
        let mut reg = Registry::load_or_create(&path).unwrap();
        reg.enroll("phone", &noise_pub, "aa".repeat(32).as_str())
            .unwrap()
            .device_id
    };
    let reg = Registry::load_or_create(&path).unwrap();
    let dev = reg
        .by_noise_pub(&noise_pub)
        .expect("device survived reload");
    assert_eq!(dev.device_id, device_id);
    assert_eq!(dev.name, "phone");
}

#[test]
fn unknown_noise_pub_is_none() {
    let (_d, reg) = setup();
    assert!(reg.by_noise_pub(&[1u8; 32]).is_none());
}

#[test]
fn re_enrolling_same_keys_replaces_not_duplicates() {
    let (_d, mut reg) = setup();
    let noise_pub = vec![7u8; 32];
    let sign_pub = "aa".repeat(32);
    reg.enroll("phone", &noise_pub, &sign_pub).unwrap();
    reg.enroll("phone-renamed", &noise_pub, &sign_pub).unwrap();
    let found = reg.by_noise_pub(&noise_pub).expect("device present");
    assert_eq!(found.name, "phone-renamed");
}

#[test]
fn enroll_rejects_partial_key_collision() {
    let (_d, mut reg) = setup();
    let noise_pub = vec![7u8; 32];
    let sign_pub = "aa".repeat(32);
    reg.enroll("phone", &noise_pub, &sign_pub).unwrap();

    // A different Noise key must not take over a device id whose signing key already
    // exists.
    let attacker_noise_pub = vec![9u8; 32];
    let result = reg.enroll("attacker", &attacker_noise_pub, &sign_pub);
    assert!(result.is_err());

    let found = reg
        .by_noise_pub(&noise_pub)
        .expect("original device present");
    assert_eq!(found.name, "phone");
    assert_eq!(found.sign_pub, sign_pub);
    assert!(reg.by_noise_pub(&attacker_noise_pub).is_none());

    let result = reg.enroll("phone", &noise_pub, &sign_pub);
    assert!(result.is_ok());
    let found = reg.by_noise_pub(&noise_pub).expect("device present");
    assert_eq!(found.name, "phone");
}

#[test]
fn set_push_subscription_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.json");
    // Drop the first registry before reopening. Its cross-process file lock is held for its
    // entire lifetime, so two live instances would deadlock.
    let dev = {
        let mut reg = tunneld::registry::Registry::load_or_create(&path).unwrap();
        let noise = [2u8; 32];
        let dev = reg.enroll("iphone", &noise, &"ab".repeat(32)).unwrap();
        reg.set_push_subscription(&dev.device_id, r#"{"endpoint":"x"}"#)
            .unwrap();
        dev
    };
    let reg2 = tunneld::registry::Registry::load_or_create(&path).unwrap();
    assert_eq!(
        reg2.device(&dev.device_id)
            .unwrap()
            .push_subscription
            .as_deref(),
        Some(r#"{"endpoint":"x"}"#)
    );
}

/// Derive distinct key pairs for the fixture names. Reusing both keys would re-pair one
/// device rather than create another enrolment.
fn enrol(reg: &mut Registry, name: &str) -> String {
    let seed = name
        .bytes()
        .fold(17u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
    reg.enroll(name, &[seed; 32], &hex::encode([seed ^ 0x5a; 32]))
        .unwrap()
        .device_id
}

#[test]
fn notification_opt_ins_are_per_device_and_default_to_off() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let (a, b) = (enrol(&mut reg, "phone-a"), enrol(&mut reg, "phone-b"));

    assert!(reg.notify_models(&a).is_empty());
    assert!(reg.notify_targets("m1").is_empty());

    reg.set_notify(&a, "m1", true).unwrap();
    // An opt-in without a push subscription cannot identify a delivery endpoint.
    assert!(reg.notify_targets("m1").is_empty());
    reg.set_push_subscription(&a, r#"{"endpoint":"x"}"#)
        .unwrap();
    reg.set_push_subscription(&b, r#"{"endpoint":"y"}"#)
        .unwrap();

    assert_eq!(reg.notify_targets("m1").len(), 1);
    assert!(
        reg.notify_models(&b).is_empty(),
        "one device's choice leaked to another"
    );
    assert!(
        reg.notify_targets("m2").is_empty(),
        "an opt-in for one session answered for another"
    );

    reg.set_notify(&a, "m1", false).unwrap();
    assert!(reg.notify_targets("m1").is_empty());
}

/// Persist notification choices so daemon restarts preserve the sessions each device opted
/// into.
#[test]
fn notification_opt_ins_survive_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let id = {
        let mut reg = Registry::load_or_create(&path).unwrap();
        let id = enrol(&mut reg, "phone-a");
        reg.set_notify(&id, "m1", true).unwrap();
        id
    };
    let reloaded = Registry::load_or_create(&path).unwrap();
    assert!(reloaded.notify_models(&id).contains("m1"));
}

/// Default missing `notify_models` to an empty set so legacy registries retain their
/// enrolments without enabling notifications on upgrade.
#[test]
fn a_registry_written_without_the_field_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let id = {
        let mut reg = Registry::load_or_create(&path).unwrap();
        enrol(&mut reg, "phone-a")
    };
    let raw = std::fs::read_to_string(&path).unwrap();
    let mut store: serde_json::Value = serde_json::from_str(&raw).unwrap();
    for dev in store["devices"].as_array_mut().unwrap() {
        dev.as_object_mut().unwrap().remove("notify_models");
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

    let reloaded = Registry::load_or_create(&path).expect("an older registry still loads");
    assert!(reloaded.device(&id).is_some(), "the enrolment survived");
    assert!(reloaded.notify_models(&id).is_empty());
}

/// The app keeps its key pair in IndexedDB and presents it again when re-pairing. Preserve
/// opt-ins in the exact-both-keys branch, or push subscription renewal on next launch would
/// leave previously selected session alerts disabled.
#[test]
fn re_pairing_the_same_device_keeps_its_notification_choices() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    let noise = [7u8; 32];
    let sign = "aa".repeat(32);
    let id = reg.enroll("phone", &noise, &sign).unwrap().device_id;
    reg.set_notify(&id, "m1", true).unwrap();

    let repaired = reg.enroll("phone", &noise, &sign).unwrap();
    assert!(
        repaired.notify_models.contains("m1"),
        "re-pairing silenced a session the owner had asked about"
    );
    assert!(reg.notify_models(&id).contains("m1"));
    // Clear the old endpoint, which may return HTTP 410. The app sends its current
    // subscription on next launch.
    assert!(repaired.push_subscription.is_none());

    let other = reg.enroll("other", &[9u8; 32], &"bb".repeat(32)).unwrap();
    assert!(other.notify_models.is_empty());
}

/// Validate model ids before storing them. Each retained id occupies registry space and
/// requires an atomic whole-file rewrite under the shared lock.
#[test]
fn the_registry_refuses_a_model_id_that_is_not_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    let a = enrol(&mut reg, "phone-a");
    for bad in ["", &"a".repeat(129), "../../etc/passwd", "has space"] {
        assert!(
            reg.set_notify(&a, bad, true).is_err(),
            "stored an implausible model_id: {bad:?}"
        );
    }
    assert!(reg.notify_models(&a).is_empty());
    // Accept the resident-id syntax: a sanitized directory stem followed by a hex suffix.
    assert!(reg.set_notify(&a, "my.proj_2-ab12", true).is_ok());
}

/// The registry avoids redundant atomic rewrites while other connections wait for the
/// registry lock.
#[test]
fn setting_what_is_already_set_does_not_rewrite_the_registry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let a = enrol(&mut reg, "phone-a");
    reg.set_notify(&a, "m1", true).unwrap();

    let stamp = |p: &std::path::Path| std::fs::metadata(p).unwrap().modified().unwrap();
    // Compare inode identity as well as timestamps. Atomic save replaces the inode, while
    // coarse timestamp resolution could conceal a rewrite.
    #[cfg(unix)]
    let ino = |p: &std::path::Path| {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(p).unwrap().ino()
    };
    let (was, was_ino) = (stamp(&path), ino(&path));

    reg.set_notify(&a, "m1", true).unwrap();
    assert_eq!(
        ino(&path),
        was_ino,
        "turning on what is already on rewrote the registry"
    );
    reg.set_notify(&a, "m2", false).unwrap();
    assert_eq!(
        ino(&path),
        was_ino,
        "turning off what was never on rewrote the registry"
    );
    assert_eq!(stamp(&path), was);

    reg.set_notify(&a, "m2", true).unwrap();
    assert_ne!(ino(&path), was_ino, "a real change did not reach the disk");
}

/// The registry bounds the number of stored ids as well as each id’s shape. Otherwise a
/// device can grow the registry indefinitely through valid ids, with every addition
/// rewriting it under lock. Check file size and set membership after refusal because an
/// error alone does not establish unchanged storage.
#[test]
fn the_sixty_fifth_notify_is_refused_and_the_registry_does_not_grow() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let a = enrol(&mut reg, "phone-a");
    for n in 0..MAX_NOTIFY_MODELS {
        reg.set_notify(&a, &format!("m{n:04}"), true)
            .unwrap_or_else(|e| panic!("opt-in {n} was refused: {e}"));
    }
    assert_eq!(reg.notify_models(&a).len(), MAX_NOTIFY_MODELS);
    let size = std::fs::metadata(&path).unwrap().len();

    assert_eq!(
        reg.set_notify(&a, "m9999", true),
        Err(RegistryError::TooManyNotify)
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        size,
        "a refused opt-in still grew the registry"
    );
    assert!(!reg.notify_models(&a).contains("m9999"));

    // Bound currently stored ids. Reasserting an existing opt-in and disabling one must
    // work at capacity, so a device can always release and reuse a slot.
    assert!(reg.set_notify(&a, "m0000", true).is_ok());
    assert!(reg.set_notify(&a, "m0000", false).is_ok());
    assert!(
        reg.set_notify(&a, "m9999", true).is_ok(),
        "a slot freed by switching an alert off was not usable"
    );
}

/// Prune opt-ins absent from the activity map so deleted residents do not retain registry
/// entries for the enrolment’s lifetime.
#[test]
fn prune_removes_ids_the_activity_map_no_longer_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let a = enrol(&mut reg, "phone-a");
    for id in ["m1", "m2", "m3"] {
        reg.set_notify(&a, id, true).unwrap();
    }

    let live: std::collections::BTreeSet<String> = ["m2".to_string()].into_iter().collect();
    assert_eq!(
        reg.prune_notify(&live).unwrap(),
        2,
        "the count is what the caller logs; it has to be the number actually removed"
    );
    assert_eq!(reg.notify_models(&a), live);

    // Activity maps publish on every change. A prune with no obsolete ids must avoid
    // another atomic registry rewrite.
    #[cfg(unix)]
    let ino = |p: &std::path::Path| {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(p).unwrap().ino()
    };
    let was_ino = ino(&path);
    assert_eq!(reg.prune_notify(&live).unwrap(), 0);
    assert_eq!(
        ino(&path),
        was_ino,
        "a prune with nothing to remove rewrote the registry"
    );
}

#[test]
fn enroll_rejects_non_normalized_sign_pub() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    let noise = [1u8; 32];
    assert!(reg.enroll("x", &noise, "SHORT").is_err());
    let up = "AB".repeat(32);
    let dev = reg.enroll("x", &noise, &up).unwrap();
    assert_eq!(dev.device_id, "ab".repeat(32));
}

/// The registry contains device records, push subscriptions and redeemable enrolment tokens
/// granting watch and stop access. Its published pathname can be opened without directory
/// listing permission, so enforce mode `0600` on creation and every atomic rewrite.
#[cfg(unix)]
#[test]
fn the_registry_is_never_readable_by_other_accounts() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

    // End this registry’s scope before reopening the same file lock. Shadowing a binding
    // would not drop its lock.
    {
        let mut reg = Registry::load_or_create(&path).unwrap();
        reg.issue_token(60_000).unwrap();
        assert_eq!(mode(&path), 0o600, "a freshly written registry");

        // The replacement inode must carry the restricted mode. Rename does not inherit
        // permissions from the old inode.
        reg.enroll("phone", &[3u8; 32], &"cd".repeat(32)).unwrap();
        assert_eq!(mode(&path), 0o600, "after a rewrite");
    }

    // Rewrite a world-readable legacy inode to confirm the replacement restores mode
    // `0600`.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut reg = Registry::load_or_create(&path).unwrap();
    reg.issue_token(60_000).unwrap();
    assert_eq!(mode(&path), 0o600, "after inheriting a loose mode");
}

// Device enrolment and WireGuard peers have independent lifetimes. Record the connection’s
// tunnel address so full revocation can remove both.

/// The registry records the address used to resolve a peer key and the connection time
/// used by the address-reuse guard. A peer enrolled after the record last connected may
/// be another device reusing its address and must not be revoked through that stale
/// record.
#[test]
fn a_connection_records_the_tunnel_address_and_when() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    let d = r.enroll("phone", &[1u8; 32], &"ab".repeat(32)).unwrap();
    r.note_seen(&d.device_id, "10.7.0.5".parse().unwrap(), 1_000, "10.7.0")
        .unwrap();
    let d = r.device(&d.device_id).unwrap();
    assert_eq!(d.last_ip.as_deref(), Some("10.7.0.5"));
    assert_eq!(d.last_seen_at, 1_000);
}

/// The registry never records the server address `<base>.1`, which could direct
/// revocation at the operator’s route to this host. Do not record loopback either:
/// unrelated local connections would claim one tunnel address and falsely trigger the
/// shared-address refusal.
#[test]
fn the_servers_own_address_and_loopback_are_never_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    let d = r.enroll("phone", &[1u8; 32], &"ab".repeat(32)).unwrap();
    for refused in ["10.7.0.1", "127.0.0.1", "::1"] {
        r.note_seen(&d.device_id, refused.parse().unwrap(), 1_000, "10.7.0")
            .unwrap();
        assert_eq!(
            r.device(&d.device_id).unwrap().last_ip,
            None,
            "{refused} was recorded"
        );
    }
    // Also record a valid tunnel address to rule out an implementation that never writes
    // any address.
    r.note_seen(&d.device_id, "10.7.0.9".parse().unwrap(), 2_000, "10.7.0")
        .unwrap();
    assert_eq!(
        r.device(&d.device_id).unwrap().last_ip.as_deref(),
        Some("10.7.0.9")
    );
}

/// Return the removed record for operator feedback, and return none on a repeated removal.
/// Retrying a partially completed revoke must not fail merely because its identity was
/// already removed.
/// The caller has to distinguish "I removed this" from "there was nothing to remove".
#[test]
fn remove_takes_the_record_out_and_reports_what_it_took() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.json");
    let mut r = Registry::load_or_create(&path).unwrap();
    let d = r.enroll("phone", &[1u8; 32], &"ab".repeat(32)).unwrap();
    let taken = r.remove(&d.device_id).unwrap();
    assert_eq!(taken.map(|t| t.device_id), Some(d.device_id.clone()));
    assert!(r.device(&d.device_id).is_none());
    assert!(r.remove(&d.device_id).unwrap().is_none());
    drop(r);
    let reloaded = Registry::load_or_create(&path).unwrap();
    assert!(reloaded.device(&d.device_id).is_none());
}

/// The registry reports other enrolments sharing an address, excluding the target
/// itself. Ambiguity must be detectable so revocation can refuse instead of selecting a
/// device by guesswork.
#[test]
fn sharing_ip_names_the_other_records_on_one_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Registry::load_or_create(&dir.path().join("r.json")).unwrap();
    let a = r.enroll("a", &[1u8; 32], &"ab".repeat(32)).unwrap();
    let b = r.enroll("b", &[2u8; 32], &"cd".repeat(32)).unwrap();
    r.note_seen(&a.device_id, "10.7.0.5".parse().unwrap(), 1, "10.7.0")
        .unwrap();
    r.note_seen(&b.device_id, "10.7.0.5".parse().unwrap(), 2, "10.7.0")
        .unwrap();
    assert_eq!(
        r.sharing_ip("10.7.0.5", &a.device_id),
        vec![b.device_id.clone()]
    );
    assert_eq!(
        r.sharing_ip("10.7.0.5", &b.device_id),
        vec![a.device_id.clone()]
    );
    assert!(r.sharing_ip("10.7.0.6", &a.device_id).is_empty());
}

/// Default missing connection fields when loading a legacy registry so an upgrade preserves
/// enrolled devices.
#[test]
fn a_registry_written_before_these_fields_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.json");
    std::fs::write(
        &path,
        serde_json::json!({
            "tokens": [],
            "devices": [{
                "device_id": "ab".repeat(32),
                "name": "an old phone",
                "noise_pub": "01".repeat(32),
                "sign_pub": "ab".repeat(32),
                "enrolled_at": 1_700_000_000_000u64
            }]
        })
        .to_string(),
    )
    .unwrap();
    let r = Registry::load_or_create(&path).unwrap();
    let d = r.device(&"ab".repeat(32)).expect("the old device loaded");
    assert_eq!(d.name, "an old phone");
    assert_eq!(d.last_ip, None);
    assert_eq!(d.last_seen_at, 0);
}

/// Call `ws::note_connection` directly with a real tunnel address because local socket
/// fixtures use loopback, which `note_seen` rejects. Returning without writing fails this
/// test. Removing the call from `ws::connection` does not, so the walkthrough separately
/// covers that wiring through its configured test address.
#[test]
fn the_connection_path_records_a_real_tunnel_address() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.json");
    let device_id = {
        let mut r = Registry::load_or_create(&path).unwrap();
        r.enroll("phone", &[1u8; 32], &"ab".repeat(32))
            .unwrap()
            .device_id
    };
    tunneld::ws::note_connection(
        &path,
        &device_id,
        "10.7.0.5".parse().unwrap(),
        "10.7.0",
        1_234,
    )
    .unwrap();
    let r = Registry::load_or_create(&path).unwrap();
    let d = r.device(&device_id).unwrap();
    assert_eq!(d.last_ip.as_deref(), Some("10.7.0.5"));
    assert_eq!(d.last_seen_at, 1_234);
}

fn enrolled(path: &std::path::Path) -> (Registry, String) {
    let mut reg = Registry::load_or_create(path).unwrap();
    let id = reg
        .enroll("phone", &[7u8; 32], "aa".repeat(32).as_str())
        .unwrap()
        .device_id;
    (reg, id)
}

#[test]
fn rename_trims_and_persists_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let (mut reg, id) = enrolled(&path);
    reg.rename(&id, "  Kitchen iPad \n").unwrap();
    // The registry holds a lock on its file for as long as it lives.
    drop(reg);
    let reg = Registry::load_or_create(&path).unwrap();
    let dev = reg.devices().iter().find(|d| d.device_id == id).unwrap();
    assert_eq!(dev.name, "Kitchen iPad");
}

#[test]
fn rename_refuses_blank_and_too_long_and_leaves_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let (mut reg, id) = enrolled(&path);
    assert!(matches!(reg.rename(&id, ""), Err(RegistryError::BlankName)));
    assert!(matches!(
        reg.rename(&id, " \t "),
        Err(RegistryError::BlankName)
    ));
    assert!(matches!(
        reg.rename(&id, &"x".repeat(proto::payload::DEVICE_NAME_MAX + 1)),
        Err(RegistryError::NameTooLong)
    ));
    // Exactly the ceiling is allowed, counted in characters and not bytes.
    reg.rename(&id, &"é".repeat(proto::payload::DEVICE_NAME_MAX))
        .unwrap();
    // Length is judged after trimming.
    reg.rename(
        &id,
        &format!(" {} ", "y".repeat(proto::payload::DEVICE_NAME_MAX)),
    )
    .unwrap();
    let dev = reg.devices().iter().find(|d| d.device_id == id).unwrap();
    assert_eq!(dev.name, "y".repeat(proto::payload::DEVICE_NAME_MAX));
    assert_eq!(proto::payload::DEVICE_NAME_MAX, 32);
}

#[test]
fn rename_refuses_an_unknown_device() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reg, _) = enrolled(&dir.path().join("registry.json"));
    assert!(matches!(
        reg.rename("nobody", "name"),
        Err(RegistryError::UnknownDevice)
    ));
}
