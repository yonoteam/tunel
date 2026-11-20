# web-push local compatibility patch

Base: published web-push 0.10.4 by Julius de Bruijn and Andrew Ealovega.
Source: https://crates.io/crates/web-push/0.10.4
Archive: https://static.crates.io/crates/web-push/web-push-0.10.4.crate
SHA-256: `1f2332e5400bb42c21bcab3ca2cd3400ab4b1d5ecbe276b533ce9acb59c56602`
License: Apache-2.0; original LICENSE retained verbatim.

This is the sole maintained copy used by the workspace. Local changes replace
chrono date parsing with httpdate 1.0.3 and use jwt-simple 0.13.0's pure Rust
backend. Only Cargo.toml and src/error.rs differ from the archive, and both
carry change notices. All other src/ files are byte-identical to the archive;
VAPID key/signing APIs, encryption and HTTP client behavior needed no changes.

Only Cargo.toml, src/, LICENSE, README.md and this provenance file are shipped.
Upstream test key resources, examples, development metadata and lockfile are
omitted; the manifest omits their targets and development dependencies. The
upstream cfg(test) modules remain in src/ but cannot run without the omitted
resources and development dependencies. Project-owned
compatibility tests generate their own keys. The original archive is retained
outside the published tree for comparison.
