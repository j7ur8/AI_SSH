//! Validates the release manifest an update actually depends on.
//!
//! A release can look complete and still be un-updatable: the manifest can use
//! the wrong field names, or name a platform whose entry is incomplete. Both
//! failures only surface in the field, on a user's machine, at update time.
//! This test checks the same contract the updater plugin checks, using its own
//! deserializer, so the release workflow can catch it before publishing.
//!
//! One input comes from the environment, because it only exists after a build:
//!
//!   AISSH_UPDATE_MANIFEST   path to a generated latest.json
//!
//! Without it the test falls back to the committed fixture, which still pins
//! the schema. The signature checks live in `updater_signature.rs`, which runs
//! on every platform.

// The manifest test asserts the macOS entries against the manifest the macOS
// build generates; the Windows entry is pinned below. The macOS gate keeps the
// test binary startable on Windows, where the desktop package pulls in
// WebView2Loader.dll through the updater plugin and cargo stages that DLL
// beside the application binary rather than beside test binaries.
#![cfg(target_os = "macos")]

use std::{fs, path::Path, path::PathBuf};

/// Must match the `platforms` keys the generator writes.
const MACOS_PLATFORMS: [&str; 2] = ["darwin-aarch64", "darwin-x86_64"];
const WINDOWS_PLATFORM: &str = "windows-x86_64";

fn repository_root() -> PathBuf {
    // CARGO_MANIFEST_DIR is <repo>/apps/desktop/src-tauri, so the repository root
    // is three levels up.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("repository root")
        .to_path_buf()
}

fn manifest_path() -> PathBuf {
    env_path("AISSH_UPDATE_MANIFEST")
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/latest.json"))
}

/// Reads a path from the environment, resolving a relative one against the
/// repository root.
///
/// `cargo test` runs with the package directory as the working directory, so a
/// repo-relative path such as `target/.../AI SSH.app.tar.gz` would otherwise not
/// be found.
fn env_path(key: &str) -> Option<PathBuf> {
    let value = std::env::var_os(key)?;
    let path = PathBuf::from(value);
    Some(if path.is_absolute() {
        path
    } else {
        repository_root().join(path)
    })
}

/// The plugin parses this section when it initializes, and a section it rejects
/// stops the app from starting at all, so it is worth checking without launching
/// the app.
#[test]
fn the_configured_updater_section_is_accepted_by_the_plugin() {
    let config = repository_root().join("apps/desktop/src-tauri/tauri.conf.json");
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config).expect("read tauri.conf.json"))
            .expect("tauri.conf.json is valid JSON");
    let section = &parsed["plugins"]["updater"];
    assert!(
        !section.is_null(),
        "plugins.updater is missing from tauri.conf.json"
    );

    let updater: tauri_plugin_updater::Config = serde_json::from_value(section.clone())
        .unwrap_or_else(|error| panic!("the plugin would reject this configuration: {error}"));

    assert!(
        !updater.endpoints.is_empty(),
        "the plugin fails to build without an endpoint"
    );
    for endpoint in &updater.endpoints {
        assert_eq!(
            endpoint.scheme(),
            "https",
            "a release build refuses a non-https endpoint and the app would not start"
        );
    }
    assert!(
        !updater.pubkey.is_empty(),
        "without a public key every update download is refused"
    );
}

#[test]
fn the_manifest_parses_into_the_updaters_own_schema() {
    let path = manifest_path();
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));

    // Deserializing with the plugin's type is the point: field names, the
    // semver version, the RFC3339 pub_date and the platform map all have to
    // match what the updater expects, or it rejects the manifest at update time.
    let release: tauri_plugin_updater::RemoteRelease =
        serde_json::from_str(&raw).unwrap_or_else(|error| {
            panic!(
                "{} is not a valid updater manifest: {error}",
                path.display()
            )
        });

    assert!(
        !release.version.to_string().is_empty(),
        "the manifest must name the version it publishes"
    );

    for platform in MACOS_PLATFORMS {
        let url = release
            .download_url(platform)
            .unwrap_or_else(|error| panic!("{platform} is missing from the manifest: {error}"));
        assert_eq!(url.scheme(), "https", "{platform} must download over https");
        assert!(
            url.path().ends_with(".app.tar.gz"),
            "{platform} must point at the updater archive, got {url}"
        );

        let signature = release
            .signature(platform)
            .unwrap_or_else(|error| panic!("{platform} has no signature: {error}"));
        assert!(
            !signature.is_empty(),
            "{platform} needs a signature or the download is refused"
        );
    }

    // Both architectures have to be present, because one universal download
    // serves either of them.
    assert_eq!(
        release.signature(MACOS_PLATFORMS[0]).unwrap().to_owned(),
        release.signature(MACOS_PLATFORMS[1]).unwrap().to_owned(),
        "a universal build signs one archive, so both platforms share its signature"
    );

    // The Windows updater installs the NSIS installer itself, not a .app
    // archive, so the key has to name that artifact. The macOS build job
    // validates a manifest for its own artifacts only; the publish job merges
    // in the Windows entry (and checks the final shape there). So this entry is
    // required only when the manifest is a complete one, such as the committed
    // fixture or the manifest the publish step produces.
    let platforms = serde_json::from_str::<serde_json::Value>(&raw)
        .expect("latest.json is valid JSON")
        .get("platforms")
        .cloned()
        .expect("latest.json has a platforms object");
    if platforms.get(WINDOWS_PLATFORM).is_none() {
        eprintln!("skipping {WINDOWS_PLATFORM}: this manifest covers macOS artifacts only");
        return;
    }

    let url = release
        .download_url(WINDOWS_PLATFORM)
        .unwrap_or_else(|error| panic!("{WINDOWS_PLATFORM} is missing from the manifest: {error}"));
    assert_eq!(
        url.scheme(),
        "https",
        "{WINDOWS_PLATFORM} must download over https"
    );
    assert!(
        url.path().ends_with("-setup.exe"),
        "{WINDOWS_PLATFORM} must point at the NSIS installer, got {url}"
    );
    assert!(
        !release
            .signature(WINDOWS_PLATFORM)
            .unwrap_or_else(|error| panic!("{WINDOWS_PLATFORM} has no signature: {error}"))
            .is_empty(),
        "{WINDOWS_PLATFORM} needs a signature or the update is refused"
    );
}
