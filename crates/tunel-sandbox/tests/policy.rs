//! Rendered policies must parse unchanged. Invalid directive syntax and
//! restrictions that private tmp mounts would override must be refused.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use tunel_sandbox::policy::{parse, render, Directive, Ready, INTERFACE_VERSION};

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

/// The base policy includes required directives so tests of other directives
/// reach their checks.
fn base() -> Vec<Directive> {
    vec![
        Directive::Ready(Ready::Resident),
        Directive::CredentialsHide(p("/run/user/1000/credentials")),
    ]
}

fn with(body: &str) -> String {
    format!("tunel-sandbox-policy 1\nready resident\ncredentials-hide /run/user/1000/credentials\n{body}")
}

#[track_caller]
fn refused(text: &str) -> String {
    match parse(text) {
        Ok(d) => panic!("accepted {text:?} as {d:?}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn the_interface_version_is_one() {
    assert_eq!(INTERFACE_VERSION, 1);
}

#[test]
fn a_policy_without_its_version_line_is_refused() {
    refused("ready resident\ncredentials-hide /run/c\n");
    refused("# a comment only\nready resident\ncredentials-hide /run/c\n");
    refused("tunel-sandbox-policy 2\nready resident\ncredentials-hide /run/c\n");
    refused("tunel-sandbox-policy\nready resident\ncredentials-hide /run/c\n");
    refused("tunel-sandbox-policy 1 extra\nready resident\ncredentials-hide /run/c\n");
    refused("");
    // A version line after a directive cannot satisfy the required header.
    refused("ready resident\ntunel-sandbox-policy 1\ncredentials-hide /run/c\n");
    let ok = parse("# written by tunel-cp\n\ntunel-sandbox-policy 1\nready resident\ncredentials-hide /run/c\n")
        .expect("a valid policy");
    assert_eq!(
        ok,
        vec![
            Directive::Ready(Ready::Resident),
            Directive::CredentialsHide(p("/run/c"))
        ]
    );
}

#[test]
fn each_unknown_directive_is_refused() {
    for line in [
        "rwx /a",
        "RW /a",
        "hide! /a",
        "ro?? /a",
        "write /a",
        "ready",
        "ready later",
        "private-tmp /a",
        "credentials-own",
        "tunel-sandbox-policy 1",
        "readonly /a",
    ] {
        let e = refused(&with(&format!("{line}\n")));
        assert!(
            e.contains("line 4"),
            "{line:?}: the refusal names the line: {e}"
        );
    }
}

#[test]
fn an_extra_token_is_refused() {
    for line in [
        "rw /a /b",
        "rw? /a /b",
        "ro /a /b",
        "hide /a /b",
        "ro-cgroup /a",
        "private-tmp /a /b /c",
        "credentials-own /run/user/1000/credentials/u.service /x",
    ] {
        refused(&with(&format!("{line}\n")));
    }
    refused("tunel-sandbox-policy 1\nready resident extra\ncredentials-hide /run/c\n");
    refused("tunel-sandbox-policy 1\nready resident\ncredentials-hide /run/c /run/d\n");
}

#[test]
fn a_malformed_escape_is_refused() {
    for path in [
        "/a%", "/a%4", "/a%G0",
        "/a%2a",  // Lowercase hex is refused: the renderer encodes `*` as `%2A`.
        "/a%00b", // Reject embedded NUL bytes.
        "/a%2Fb", // Do not escape the safe byte `/`.
        "/a%41",  // Do not escape the safe byte `A`.
        "/a\"b",  // Quotes require escaping.
        "/a\\b", "/a%b",
    ] {
        refused(&with(&format!("rw {path}\n")));
    }
}

#[test]
fn a_relative_or_unnormalised_path_is_refused() {
    for path in [
        "a/b",
        "./a",
        "~/a",
        "%2E/a",
        "/a/../etc",
        "/a/./b",
        "/a//b",
        "/a/",
    ] {
        refused(&with(&format!("rw {path}\n")));
    }
    refused(&with("private-tmp /a b\n"));
    refused(&with("private-tmp a /b\n"));
}

#[test]
fn paths_with_awkward_bytes_round_trip() {
    let awkward = [
        "/home/op/my project",
        "/home/op/it's \"quoted\"",
        "/home/op/back\\slash",
        "/home/op/100%",
        "/home/op/tab\there",
        "/home/op/new\nline",
        "/home/op/%41 literally",
        "/home/op/ünïcode",
        "/home/op/#not-a-comment",
    ];
    let mut d = base();
    for (i, a) in awkward.iter().enumerate() {
        let optional = i % 2 == 0;
        d.push(Directive::Rw {
            path: p(a),
            optional,
        });
        d.push(Directive::Ro {
            path: p(a),
            optional,
        });
        d.push(Directive::Hide {
            path: p(a),
            optional,
        });
    }
    let raw = PathBuf::from(OsString::from_vec(b"/home/op/\xff\xfe".to_vec()));
    d.push(Directive::Rw {
        path: raw,
        optional: false,
    });
    d.push(Directive::PrivateTmp {
        tmp: p("/store/sandbox/u 1/tmp"),
        var_tmp: p("/store/sandbox/u 1/var-tmp"),
    });
    d.push(Directive::RoCgroup);
    d.push(Directive::CredentialsOwn(p(
        "/run/user/1000/credentials/a b.service",
    )));
    let text = render(&d);
    assert!(text.starts_with("tunel-sandbox-policy 1\n"), "{text}");
    assert_eq!(parse(&text).expect("render's own output parses"), d);
    for line in text.lines().skip(1) {
        assert!(
            line.bytes().all(|b| b.is_ascii_graphic() || b == b' '),
            "every rendered line is printable ASCII: {line:?}"
        );
    }
}

#[test]
fn an_encoded_newline_cannot_add_a_directive() {
    let mut d = base();
    d.push(Directive::Ro {
        path: p("/home/op/x\nrw /etc"),
        optional: false,
    });
    d.push(Directive::Hide {
        path: p("/home/op/y\r\nrw /etc\nz"),
        optional: true,
    });
    let text = render(&d);
    assert_eq!(
        text.lines().count(),
        1 + d.len(),
        "one line per directive: {text:?}"
    );
    let back = parse(&text).expect("parses");
    assert_eq!(back, d);
    assert!(
        !back.iter().any(|x| matches!(x, Directive::Rw { .. })),
        "no rw directive appeared: {back:?}"
    );
    // Refusal messages must also encode path newlines to prevent extra lines.
    let e = parse(&format!("{}rw /home/op/x%0Arw%20/etc/\n", with(""))).unwrap_err();
    assert!(!e.to_string().contains('\n'), "{e}");
}

#[test]
fn ready_and_the_credentials_cover_are_each_required_once() {
    refused("tunel-sandbox-policy 1\ncredentials-hide /run/c\n");
    refused("tunel-sandbox-policy 1\nready resident\n");
    refused("tunel-sandbox-policy 1\nready resident\nready app\ncredentials-hide /run/c\n");
    refused(
        "tunel-sandbox-policy 1\nready app\ncredentials-hide /run/c\ncredentials-hide /run/d\n",
    );
    let app =
        parse("tunel-sandbox-policy 1\nready app\ncredentials-hide /run/c\n").expect("app shape");
    assert_eq!(app[0], Directive::Ready(Ready::App));
}

#[test]
fn credentials_own_is_one_child_of_the_hidden_tree() {
    let own = |l: &str| with(&format!("{l}\n"));
    parse(&own("credentials-own /run/user/1000/credentials/r.service")).expect("a direct child");
    refused(&own("credentials-own /run/user/1000/credentials"));
    refused(&own(
        "credentials-own /run/user/1000/credentials/a/b.service",
    ));
    refused(&own("credentials-own /run/user/1000/other/r.service"));
    refused(&own("credentials-own /run/user/1000/credentials/a.service\ncredentials-own /run/user/1000/credentials/b.service"));
}

#[test]
fn a_restriction_private_tmp_would_cover_is_refused() {
    let pt = "private-tmp /store/t /store/v\n";
    for line in [
        "rw /tmp/x",
        "rw? /tmp",
        "ro /var/tmp/pin",
        "ro? /tmp/a/b",
        "hide /tmp/tunel-mcp-relay.sock",
        "hide? /var/tmp",
    ] {
        let e = refused(&with(&format!("{pt}{line}\n")));
        assert!(e.contains("private"), "{line}: {e}");
        // Directive order must not bypass the private tmp restriction check.
        refused(&with(&format!("{line}\n{pt}")));
    }
    let cover = "tunel-sandbox-policy 1\nready resident\ncredentials-hide /tmp/creds\nprivate-tmp /store/t /store/v\n";
    refused(cover);
    // Without private tmp mounts, these restrictions can take effect.
    parse(&with("rw /tmp/x\nhide /var/tmp/y\n")).expect("no private tmp");
    // Compare path components rather than text prefixes.
    parse(&with(&format!("{pt}rw /tmpfoo\nhide /var/tmpx\n"))).expect("not under /tmp");
}

#[test]
fn hiding_the_root_is_refused() {
    refused(&with("hide /\n"));
    // Hiding `/tmp` would obstruct the tmpfs used to stage hide placeholders.
    refused(&with("hide /tmp\n"));
    refused("tunel-sandbox-policy 1\nready resident\ncredentials-hide /tmp\n");
    refused("tunel-sandbox-policy 1\nready resident\ncredentials-hide /\n");
}

#[test]
fn a_restriction_inside_a_private_tmp_source_is_refused() {
    let pt = "private-tmp /store/t /store/v\n";
    for line in [
        "ro /store/t/pin",
        "hide? /store/v",
        "rw /store/t/x",
        "hide /store/v/a/b",
    ] {
        let e = refused(&with(&format!("{pt}{line}\n")));
        assert!(e.contains("private-tmp source"), "{line}: {e}");
    }
    let cover = "tunel-sandbox-policy 1\nready resident\ncredentials-hide /store/t/creds\nprivate-tmp /store/t /store/v\n";
    refused(cover);
    // Neither a source's parent nor a sibling is copied by its recursive bind.
    parse(&with(&format!("{pt}hide /store\nro /store/tx\n"))).expect("not inside a source");
}
