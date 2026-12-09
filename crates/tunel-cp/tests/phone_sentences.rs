//! The control plane's fixed sentences the app maps to its own words, written
//! to `tests/phone-sentences.json` so the app's tests compare its tables
//! against a file Rust generates instead of a hand-kept copy. A sentence added
//! or changed here changes the file, and the app's test then names the
//! sentence it has no words for.

use std::fs;
use std::path::Path;

const REGENERATE: &str =
    "TUNEL_UPDATE_PHONE_SENTENCES=1 cargo test -p tunel-cp --test phone_sentences";

fn rendered() -> String {
    let mut sentences = tunel_cp::testing::phone_sentences();
    let object = sentences
        .as_object_mut()
        .expect("the phone sentences are an object");
    object.insert(
        "generator".into(),
        "crates/tunel-cp/tests/phone_sentences.rs".into(),
    );
    object.insert("regenerate".into(), REGENERATE.into());
    // `serde_json::Map` keeps keys sorted, so the file's order is stable.
    serde_json::to_string_pretty(&sentences).expect("the phone sentences render") + "\n"
}

#[test]
fn the_checked_in_phone_sentences_are_what_the_code_sends() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/phone-sentences.json");
    let want = rendered();
    if std::env::var_os("TUNEL_UPDATE_PHONE_SENTENCES").is_some() {
        fs::write(&path, &want).expect("the phone sentences file can be written");
        return;
    }
    match fs::read_to_string(&path) {
        Ok(found) => assert!(
            found == want,
            "{} differs from what the code sends.\nRegenerate with `{REGENERATE}`, then read the diff.",
            path.display(),
        ),
        Err(err) => panic!(
            "{} could not be read: {err}\nRegenerate with `{REGENERATE}`, then read the diff.",
            path.display(),
        ),
    }
}
