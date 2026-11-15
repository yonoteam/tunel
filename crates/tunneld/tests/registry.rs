use tunneld::registry::{owner_to_restore, Registry, RegistryError, MAX_NOTIFY_MODELS};

/// The registry is mode 600 and owned by the daemon's own account, so the
/// operator commands that read it — `pair`, `issue-token` — have to be run as
/// root. Saving replaces the file by renaming a fresh one over it, and a fresh
/// file created by root is owned by root. The daemon then cannot write its own
/// registry again, and pairing fails from that point on with no hint as to why.
///
/// The first live deployment lost a pairing to exactly this, and the checklist
/// had told the operator to use `sudo`.
///
/// So a root writer hands the file back to whoever owned it.
#[test]
fn a_root_write_gives_the_registry_back_to_the_daemon() {
    assert_eq!(
        owner_to_restore(Some((998, 998)), 0),
        Some((998, 998)),
        "root replacing the daemon's file must restore the daemon's ownership"
    );
}

/// The daemon writing its own registry has nothing to hand back, and must not
/// try: a non-root process cannot chown, so attempting it would turn every
/// ordinary save into an error.
#[test]
fn the_daemon_writing_its_own_registry_restores_nothing() {
    assert_eq!(owner_to_restore(Some((998, 998)), 998), None);
}

/// A registry that is already root's own stays root's own — restoring it would
/// be a no-op, and asking for no-ops invites failures on hosts where they are
/// not free.
#[test]
fn a_root_owned_registry_needs_no_restoring() {
    assert_eq!(owner_to_restore(Some((0, 0)), 0), None);
}

/// Nothing to preserve when the file is being created for the first time.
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
    assert_eq!(found.name, "phone-renamed"); // old entry replaced, not shadowing
}

#[test]
fn enroll_rejects_partial_key_collision() {
    let (_d, mut reg) = setup();
    let noise_pub = vec![7u8; 32];
    let sign_pub = "aa".repeat(32);
    reg.enroll("phone", &noise_pub, &sign_pub).unwrap();

    // attacker presents a different noise_pub but the victim's sign_pub:
    // a partial collision that must be rejected, not treated as a takeover.
    let attacker_noise_pub = vec![9u8; 32];
    let result = reg.enroll("attacker", &attacker_noise_pub, &sign_pub);
    assert!(result.is_err());

    // original device is unchanged
    let found = reg
        .by_noise_pub(&noise_pub)
        .expect("original device present");
    assert_eq!(found.name, "phone");
    assert_eq!(found.sign_pub, sign_pub);
    assert!(reg.by_noise_pub(&attacker_noise_pub).is_none());

    // full match (same noise_pub AND same device_id) is a legitimate re-pair
    let result = reg.enroll("phone", &noise_pub, &sign_pub);
    assert!(result.is_ok());
    let found = reg.by_noise_pub(&noise_pub).expect("device present");
    assert_eq!(found.name, "phone");
}

#[test]
fn set_push_subscription_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.json");
    // Scoped: a `Registry` holds a cross-process lock on the file for its
    // whole life, so the first has to be dropped before the reload — two live
    // at once would wait on each other for ever.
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

/// Enrols one device and hands back its id. The key material is derived from
/// the name so two names are two devices: the registry keys on the key pair,
/// and enrolling twice with the same keys is a re-pair, not a second phone.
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

    // Nothing is on until somebody asks. A session nobody asked about does
    // not notify.
    assert!(reg.notify_models(&a).is_empty());
    assert!(reg.notify_targets("m1").is_empty());

    reg.set_notify(&a, "m1", true).unwrap();
    // Still nothing to send to: an opt-in without a subscription is a
    // preference, not an endpoint.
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

/// The set must survive a reload, or a restart quietly reverts every device to
/// the default and the user is notified about sessions they never asked about
/// — or, worse, silently stops being notified about the one they did.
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

/// A registry written before this field existed must still load, and its
/// devices must come back opted out rather than failing the parse — which is
/// what makes an opt-in outlive an upgrade instead of taking every enrolment
/// with it.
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

/// A phone that re-pairs is the same phone: the app keeps its keypair in
/// IndexedDB, so re-pairing an installed app presents the keys it already had
/// and the registry takes its exact-both-keys branch. Its choices have to come
/// with it — the app re-sends its push subscription on the next launch, so
/// without this the phone comes back fully connected and push-enabled and then
/// says nothing about the one session its owner was waiting on.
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
    // The endpoint does not come with it, and should not: a stale one answers
    // 410 and the app re-sends its own on the next launch.
    assert!(repaired.push_subscription.is_none());

    // A different phone starts from silence, not from this one's choices.
    let other = reg.enroll("other", &[9u8; 32], &"bb".repeat(32)).unwrap();
    assert!(other.notify_models.is_empty());
}

/// Every distinct id stored is a key kept for the life of the enrolment and one
/// atomic rewrite of the whole registry under a lock others wait on, so an
/// enrolled device must not be able to name anything it likes.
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
    // The shape a real resident id has — a sanitised directory stem and a hex
    // suffix — is still accepted.
    assert!(reg.set_notify(&a, "my.proj_2-ab12", true).is_ok());
}

/// A no-op setter that rewrites the registry burns an atomic write under a
/// lock other connections are waiting on, for nothing.
#[test]
fn setting_what_is_already_set_does_not_rewrite_the_registry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mut reg = Registry::load_or_create(&path).unwrap();
    let a = enrol(&mut reg, "phone-a");
    reg.set_notify(&a, "m1", true).unwrap();

    let stamp = |p: &std::path::Path| std::fs::metadata(p).unwrap().modified().unwrap();
    // The registry's own writes are what this is watching; a coarse clock
    // would report the same instant for two real writes, so compare inode
    // identity as well — save() renames a fresh file over the old one.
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

    // And a real change still lands.
    reg.set_notify(&a, "m2", true).unwrap();
    assert_ne!(ino(&path), was_ino, "a real change did not reach the disk");
}

/// The shape check bounds each id a device may store; this bounds how many of
/// them there can be, and that is the half that decides how large the file can
/// get. Without it an enrolled phone grows `registry.json` one well-formed
/// id at a time, forever, each one an atomic rewrite under a lock other
/// connections wait on.
///
/// The assertion is the aggregate, not the element: what a bound has to do is
/// leave the file exactly as it was. A refusal that still wrote is the defect
/// this exists to stop, and it is invisible to any assertion about the
/// returned error alone.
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

    // The bound is on how many are held, never on how many have been asked
    // for. Re-asserting one already stored is not a new key, and turning one
    // off at the ceiling has to work — a device that could not switch an alert
    // off once it was full would be stuck with the sixty-four it happened to
    // pick first.
    assert!(reg.set_notify(&a, "m0000", true).is_ok());
    assert!(reg.set_notify(&a, "m0000", false).is_ok());
    assert!(
        reg.set_notify(&a, "m9999", true).is_ok(),
        "a slot freed by switching an alert off was not usable"
    );
}

/// A resident that no longer exists cannot notify anybody, so the opt-in
/// naming it is a key kept for the life of the enrolment against nothing at
/// all. The activity map is the list of what exists; this is what keeps the
/// stored sets to it.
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

    // A prune with nothing to remove must not rewrite the registry: this runs
    // on every published activity map, and the map is published whenever it
    // changes for any reason at all.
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
    // uppercase 64-hex is accepted and stored lowercased
    let up = "AB".repeat(32);
    let dev = reg.enroll("x", &noise, &up).unwrap();
    assert_eq!(dev.device_id, "ab".repeat(32));
}

/// The registry holds every enrolled device record, every push subscription,
/// and every unexpired enrollment token — a token read out of it can be
/// redeemed to enroll a device with full watch and stop rights. Its name is
/// fixed and published in `deploy/tunneld.toml.example`, so a state directory
/// that cannot be listed protects nothing: any account can open the file by
/// name. It must therefore be unreadable to anyone but the daemon, from the
/// moment it is created and after every rewrite.
#[cfg(unix)]
#[test]
fn the_registry_is_never_readable_by_other_accounts() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

    // Scoped: the reload below takes the same cross-process lock this one
    // holds, and a shadowed binding is not a dropped one.
    {
        let mut reg = Registry::load_or_create(&path).unwrap();
        reg.issue_token(60_000).unwrap();
        assert_eq!(mode(&path), 0o600, "a freshly written registry");

        // A rewrite goes through a temp file and a rename, so the mode has to
        // be carried by the new file rather than inherited from the old one.
        reg.enroll("phone", &[3u8; 32], &"cd".repeat(32)).unwrap();
        assert_eq!(mode(&path), 0o600, "after a rewrite");
    }

    // A registry left world-readable by an older build does not stay that way:
    // the rename replaces the file wholesale, so the next write must carry the
    // mode rather than the old inode's.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut reg = Registry::load_or_create(&path).unwrap();
    reg.issue_token(60_000).unwrap();
    assert_eq!(mode(&path), 0o600, "after inheriting a loose mode");
}

// ---------------------------------------------------------------------------
// Which tunnel a device connects from.
//
// A phone's enrolment is an identity; its WireGuard peer is a separate thing
// with a separate lifetime, and nothing on the record used to connect the two.
// Removing a device fully means removing both, so the record has to learn the
// tunnel address it arrives on — there is no other place that knows.

/// Property: a connection is remembered as an address and a time.
///
/// Both halves are needed and neither is decoration. The address is what the
/// removal helper resolves to a peer key. The time is what stops a stale
/// record removing a stranger: an address freed by one revoke and reissued by
/// `wg-enroll` belongs to someone else, and the only way to tell is that the
/// new peer was enrolled after this record last connected.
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

/// Property: the server's own tunnel address and loopback are never recorded.
///
/// Both would be catastrophic in the same way and for different reasons.
/// `<base>.1` is the address the operator reaches the machine on, and a record
/// carrying it turns a revoke into cutting the only route in. Loopback is what
/// every test stack and every local tool connects from, so recording it would
/// make a dozen unrelated records claim the same "tunnel" and make the
/// two-devices-on-one-address guard fire on nothing.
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
    // …and a real tunnel address still is, so the refusals above are not a
    // `note_seen` that simply never writes anything.
    r.note_seen(&d.device_id, "10.7.0.9".parse().unwrap(), 2_000, "10.7.0")
        .unwrap();
    assert_eq!(
        r.device(&d.device_id).unwrap().last_ip.as_deref(),
        Some("10.7.0.9")
    );
}

/// Property: `remove` takes the record out and says what it took, and a
/// second call reports nothing rather than failing.
///
/// The caller shows the operator what went, and has to be able to tell "I
/// removed this" from "there was nothing to remove" — the second is what a
/// retry after a half-finished revoke looks like, and it is not an error.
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
    // And it is gone from disk, not just from this copy.
    drop(r);
    let reloaded = Registry::load_or_create(&path).unwrap();
    assert!(reloaded.device(&d.device_id).is_none());
}

/// Property: two records on one tunnel address are findable, and a record
/// never finds itself.
///
/// One address held by two enrolments is ambiguous, and a revoke that guessed
/// would disconnect whichever device it picked. The caller refuses instead —
/// but only if it can see the ambiguity, and only if the record being revoked
/// does not count as its own collision.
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

/// Property: a registry written before these fields existed still loads, with
/// the device intact and the new fields at their defaults.
///
/// This is the upgrade every real server does. A record that failed to parse
/// would un-pair a phone that is sitting in someone's pocket, and the failure
/// would arrive at the moment the new binary starts.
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

/// Property: the code path a real connection runs writes the address.
///
/// This is a unit test of `ws::note_connection` rather than an end-to-end
/// one, and the reason is worth stating: every test stack connects over
/// loopback, which `note_seen` refuses on purpose, so the positive path
/// cannot be reached through a socket here. A test asserting that nothing was
/// written would pass identically with the whole call deleted, which is no
/// test at all. A configurable listen address is what makes the end-to-end version
/// possible.
///
/// Mutation: delete the `note_connection` call from `ws::connection` — this
/// test still passes, which is exactly why the walkthrough story exists too.
/// Mutation: make `note_connection` return `Ok(())` without writing — this
/// fails.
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
