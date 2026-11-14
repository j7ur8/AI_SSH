//! Verifies a built update artifact against the public key compiled into the
//! app.
//!
//! This lives apart from `update_release.rs` because it has to run on Windows
//! as well as macOS: the Windows release publishes an NSIS installer and the
//! updater verifies its minisign signature before running it. It deliberately
//! avoids importing `tauri_plugin_updater`, so the test binary does not pull in
//! `WebView2Loader.dll` and stays startable on Windows.
//!
//! Two inputs come from the environment, because they only exist after a build:
//!
//!   AISSH_UPDATE_ARCHIVE    path to the built installer or archive
//!   AISSH_UPDATE_SIGNATURE  path to its .sig
//!
//! Without them both tests report that they were skipped.

use std::{
    fs,
    path::{Path, PathBuf},
};

fn repository_root() -> PathBuf {
    // CARGO_MANIFEST_DIR is <repo>/apps/desktop/src-tauri, so the repository root
    // is three levels up.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("repository root")
        .to_path_buf()
}

/// Reads a path from the environment, resolving a relative one against the
/// repository root.
///
/// `cargo test` runs with the package directory as the working directory, so a
/// repo-relative path would otherwise not be found.
fn env_path(key: &str) -> Option<PathBuf> {
    let value = std::env::var_os(key)?;
    let path = PathBuf::from(value);
    Some(if path.is_absolute() {
        path
    } else {
        repository_root().join(path)
    })
}

/// The public key the app will verify updates with, read from the config so the
/// test cannot pass against a key that is not the one actually shipped.
fn configured_public_key() -> String {
    let config = repository_root().join("apps/desktop/src-tauri/tauri.conf.json");
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config).expect("read tauri.conf.json"))
            .expect("tauri.conf.json is valid JSON");
    parsed["plugins"]["updater"]["pubkey"]
        .as_str()
        .expect("plugins.updater.pubkey is configured")
        .to_owned()
}

/// Mirrors the updater's own verification step: the config value and the .sig
/// file are both base64 around a minisign document.
fn decode_base64(value: &str, what: &str) -> String {
    use base64::Engine;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(value)
        .unwrap_or_else(|error| panic!("{what} is not valid base64: {error}"));
    String::from_utf8(decoded).unwrap_or_else(|error| panic!("{what} is not UTF-8: {error}"))
}

#[test]
fn the_built_artifact_matches_the_configured_public_key() {
    let (Some(archive), Some(signature)) = (
        env_path("AISSH_UPDATE_ARCHIVE"),
        env_path("AISSH_UPDATE_SIGNATURE"),
    ) else {
        eprintln!(
            "skipping: set AISSH_UPDATE_ARCHIVE and AISSH_UPDATE_SIGNATURE to verify a built release"
        );
        return;
    };

    let bytes =
        fs::read(&archive).unwrap_or_else(|e| panic!("cannot read {}: {e}", archive.display()));
    let signature_text = fs::read_to_string(&signature)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", signature.display()));

    let key = minisign_verify::PublicKey::decode(&decode_base64(
        &configured_public_key(),
        "plugins.updater.pubkey",
    ))
    .expect("configured public key parses");
    let parsed_signature =
        minisign_verify::Signature::decode(&decode_base64(signature_text.trim(), "the .sig file"))
            .expect("the signature parses");

    key.verify(&bytes, &parsed_signature, true).expect(
        "the updater must accept this artifact: signature does not match the configured key",
    );
}

#[test]
fn a_tampered_artifact_is_rejected() {
    let (Some(archive), Some(signature)) = (
        env_path("AISSH_UPDATE_ARCHIVE"),
        env_path("AISSH_UPDATE_SIGNATURE"),
    ) else {
        eprintln!(
            "skipping: set AISSH_UPDATE_ARCHIVE and AISSH_UPDATE_SIGNATURE to verify a built release"
        );
        return;
    };

    // Without this, the test above would pass even if verification were not
    // actually happening.
    let mut bytes = fs::read(&archive).expect("read the archive");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;

    let key =
        minisign_verify::PublicKey::decode(&decode_base64(&configured_public_key(), "pubkey"))
            .expect("public key parses");
    let parsed_signature = minisign_verify::Signature::decode(&decode_base64(
        fs::read_to_string(&signature)
            .expect("read the signature")
            .trim(),
        "signature",
    ))
    .expect("signature parses");

    assert!(
        key.verify(&bytes, &parsed_signature, true).is_err(),
        "a modified artifact must not verify"
    );
}
