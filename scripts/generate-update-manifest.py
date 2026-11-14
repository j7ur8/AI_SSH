#!/usr/bin/env python3
"""Builds the updater manifest that a release publishes as `latest.json`.

The Tauri updater fetches this document from the endpoint configured in
`tauri.conf.json`, picks the entry for the platform it is running on, and
installs the archive that entry names only after checking a minisign signature
over those exact bytes. Both macOS platform keys point at the same universal
archive, because one download has to work on either architecture. The Windows
key points at the NSIS installer, which is the artifact the Windows updater
runs.

The field names and shapes are not ours to choose: they are parsed into
`tauri_plugin_updater::RemoteRelease`, and a manifest that does not match is
rejected at update time. `cargo test -p ai-ssh-desktop` validates the output of
this script against that type.
"""

import argparse
import datetime
import json
import pathlib
import sys

# The keys the updater looks up once it has resolved its own target triple.
MACOS_PLATFORMS = ("darwin-aarch64", "darwin-x86_64")
WINDOWS_PLATFORM = "windows-x86_64"


def read_signature(parser: argparse.ArgumentParser, path: str, what: str) -> str:
    signature_path = pathlib.Path(path)
    if not signature_path.is_file():
        parser.error(f"no {what} signature at {signature_path}")
    signature = signature_path.read_text().strip()
    if not signature:
        parser.error(f"the {what} signature at {signature_path} is empty")
    return signature


def asset_url(parser: argparse.ArgumentParser, repository: str, tag: str, archive: str) -> str:
    if " " in archive:
        # A space in an asset name is rewritten by GitHub in some download URLs,
        # which would make the manifest point somewhere that does not exist.
        parser.error(f"archive name {archive!r} must be URL safe; rename it before uploading")
    return f"https://github.com/{repository}/releases/download/{tag}/{archive}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="release version, without a leading v")
    parser.add_argument("--tag", required=True, help="release tag, for example v0.2.0")
    parser.add_argument("--repository", required=True, help="owner/name on GitHub")
    parser.add_argument(
        "--archive",
        required=True,
        help="release asset file name of the .app.tar.gz, as it will be uploaded",
    )
    parser.add_argument("--signature", required=True, help="path to the .sig produced by tauri signer")
    parser.add_argument(
        "--windows-archive",
        help="release asset file name of the NSIS installer, as it will be uploaded",
    )
    parser.add_argument(
        "--windows-signature",
        help="path to the .sig of the NSIS installer produced by tauri signer",
    )
    parser.add_argument("--output", required=True, help="path to write the manifest to")
    args = parser.parse_args()

    if args.version.startswith("v") or args.tag != f"v{args.version}":
        parser.error(f"tag {args.tag!r} does not match version {args.version!r}")
    if (args.windows_archive is None) != (args.windows_signature is None):
        parser.error("--windows-archive and --windows-signature go together")

    macos_url = asset_url(parser, args.repository, args.tag, args.archive)
    macos_signature = read_signature(parser, args.signature, "macOS")

    platforms = {
        platform: {"url": macos_url, "signature": macos_signature}
        for platform in MACOS_PLATFORMS
    }
    if args.windows_archive is not None:
        platforms[WINDOWS_PLATFORM] = {
            "url": asset_url(parser, args.repository, args.tag, args.windows_archive),
            "signature": read_signature(parser, args.windows_signature, "Windows"),
        }

    manifest = {
        "version": args.version,
        "pub_date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": platforms,
    }

    output = pathlib.Path(args.output)
    output.write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"wrote {output} for {args.version}")
    print(json.dumps(manifest, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
