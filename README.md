# AI SSH

AI SSH is a local SSH session service. AI clients use the `aissh-mcp` stdio server; the MCP process delegates all connection ownership to `aisshd` over a same-user local endpoint — a Unix socket on Unix, a named pipe on Windows. The Tauri desktop app is the primary front end: it observes active and historical sessions and edits targets, and its CLI view opens interactive shells that run on the same daemon sessions. The same helpers also run headless on Linux, macOS and Windows, with `config.toml` as the interface.

## Logs

Every component writes an owner-only daily log file under `~/.aissh/logs/`:

| File | Component |
| --- | --- |
| `aissh-aisshd-YYYY-MM-DD.log` | daemon (`apps/daemon`) |
| `aissh-aissh-mcp-YYYY-MM-DD.log` | MCP adapter (`apps/mcp-server`) |
| `aissh-desktop-YYYY-MM-DD.log` | desktop native code and React frontend errors |

The default level is `info`, so warnings and errors are always kept. Set `RUST_LOG` to override the filter temporarily (for example `RUST_LOG=debug aisshd`). Files rotate by local day and are pruned after 14 days; logging retention is independent of `retention_days`, which governs session recordings. The directory is created with the same owner-only protection as the rest of `~/.aissh` (mode `0700`/`0600` on Unix, a user-only DACL on Windows). If logging cannot be initialized, the process continues with stderr logging and records one line explaining the fallback, and panics are still reported.

Log records deliberately avoid config contents, private keys, proxy credentials, file contents, shell/PTY output, and full command text. Error entries carry the stable error code (`ErrorPayload.code`), retryability, operation name, and request/session identifiers instead. Structured context keys that look like credentials are redacted, and free-form error text is scrubbed for common patterns such as `password=...`, `Bearer ...`, and URL userinfo; because this is pattern-based, unusual formats embedded in third-party error text cannot be guaranteed to be caught. Frontend reports pass through `log_frontend_error`, which caps every field before writing.

## Security model

- Host-key verification is deliberately disabled. The accepted SHA256 fingerprint is recorded in the session history.
- Passwords and private-key passphrases are plaintext in `~/.aissh/config.toml`; recordings are plaintext SQLite data.
- `config.toml` and private keys must be readable only by their owner. Unix states that as mode `0600` and checks it; Windows states it as a DACL that grants access to nobody but that account, `SYSTEM` and `Administrators`, and reads the DACL back to check it. Directories are `0700`, or carry the same inheritable DACL so everything created inside inherits it. Keys outside `~/.aissh/keys` are rejected.
- Login passwords are never returned through MCP and are never injected into `sudo` or other prompts.
- The local endpoint is reachable only by the account that owns it. On Unix the socket is mode `0600` and the daemon compares the connecting peer's UID against its own. On Windows the pipe is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a second process cannot attach to the name a running daemon owns, and with `PIPE_REJECT_REMOTE_CLIENTS`, so no client can arrive over SMB; the daemon then compares the client's token user SID against its own and refuses a connection it cannot attribute.
- `ssh_file_upload` and `ssh_file_download` read and write **local** paths on this machine at the MCP client's request. They require an absolute path (or `~`), and a download refuses to replace an existing file unless `overwrite` is set. This grants a same-UID MCP client nothing it could not already do for itself, but it is a deliberate widening of what the daemon touches and is stated here explicitly.
- Update checks fetch a manifest from `github.com` over https; that is the only outbound request the app makes on its own. An update is installed only if a minisign signature matches the public key compiled into the app, and never without confirmation.
- The update check can be routed through a proxy (`http`, `https` or `socks5`, with or without a password) from the menu bar's `Proxies…` entry. The setting lives in `~/.aissh/update-proxy.toml`, which only the desktop app reads and which carries the same owner-only protection as `config.toml`; a password in the proxy address is plaintext there. An empty setting disables every proxy for the check, including system proxy settings, rather than falling back to them.
- `ssh_file_write` and `ssh_file_read` accept `sudo: true`, which runs the privileged step through `sudo -n` over an exec channel. That only works when passwordless sudo is permitted for the login user; the login password is never supplied to it.

## Development

Prerequisites are current stable Rust (1.85+) and Node.js 20+. On macOS that is Xcode command-line tools and macOS 12+. On Windows it is a C compiler for the crates that build C — either the MSVC toolchain or the GNU one with mingw-w64 — and WebView2, which Windows 10 and 11 already ship.

MSVC is what the CI and the release use. The GNU toolchain also builds and runs the app, with two differences worth knowing about.

`ld` reports `.rsrc merge failure: multiple non-default manifests` because it links a default manifest of its own next to the one `tauri-build` embeds. The merged resource keeps the common-controls and execution-level declarations, and DPI awareness is set at runtime by the windowing library rather than by the manifest, so a GNU build behaves like an MSVC one here.

`WebView2Loader.dll` has to sit beside the executable under GNU, because `webview2-com-sys` links that loader statically under MSVC and dynamically everywhere else. The Windows bundle stages the copy `tauri-build` leaves next to the binary and lists it as a resource, so an installed GNU build starts without any extra setup; only a hand-copied executable would need the DLL placed beside it.

```sh
cd apps/desktop
npm install
npm run tauri dev
```

`npm run tauri dev` builds the daemon and MCP helpers, starts the desktop app, and adds the AI SSH icon to the macOS menu bar or the Windows notification area. If `aisshd` is not already running, approve the native startup dialog. The app creates `~/.aissh/config.toml` automatically and opens the configuration window when no targets exist.

On Windows, `~` is `%USERPROFILE%`, and the local endpoint is a named pipe rather than a socket file: the daemon logs it as `\\.\pipe\aissh-<hash>`, where the hash is derived from the configuration root so two roots never share one pipe.

To build and open a standalone debug app:

```sh
cd apps/desktop
npm run tauri build -- --debug
open "../../target/debug/bundle/macos/AI SSH.app"     # macOS
```

On Windows the bundle is an installer under `target\debug\bundle\nsis\`, and the standalone debug app is `target\debug\ai-ssh-desktop.exe`.

A local build produces the app but not the signed update archive. That is deliberate: enabling `createUpdaterArtifacts` in `tauri.conf.json` makes every `tauri build` require the private signing key, which only the release workflow holds. The release enables it with a `--config` override instead.

After the app is running, click the AI SSH icon in the macOS menu bar — or the notification area on Windows — and choose **Open AI SSH**. The window's close button hides it to the notification area and does not stop the app; use **Quit AI SSH** to exit it.

Targets and credentials can be edited in the app's **Configuration** tab. Private keys must be placed in `~/.aissh/keys` with mode `0600`, or on Windows with an ACL only your account can read. Copying a key into that directory is enough there, because the directory carries an inheritable owner-only DACL.

**Save and test** writes the configuration first, then opens a short session against the selected target and reports the result in the banner. **Reload** re-reads `config.toml`, so a target added by another instance or by hand becomes visible; Save refuses to overwrite a file that changed on disk since the view loaded it, rather than silently dropping those changes.

The legacy `scripts/install-local.sh` command installs `aisshd` as a login LaunchAgent on macOS. `scripts/install-local.ps1` is its Windows counterpart and adds a logon entry under the current user. Neither is required for normal desktop development: the app starts its bundled helper automatically. The Windows installer places both helpers at the app's install directory; the macOS app installs them into `~/.aissh/bin`.

`aissh-mcp` and `aisshd` are versioned together: both exchange protocol version 3, and a mismatch is refused with `PROTOCOL_MISMATCH` rather than half-working. After rebuilding, replace both helpers and restart the daemon. On Windows the installer does that when it upgrades the app; the macOS app and the headless scripts use `~/.aissh/bin`.

Configure an MCP client with the stable executable path:

```json
{
  "mcpServers": {
    "ai-ssh": {
      "command": "/Users/YOUR_USER/.aissh/bin/aissh-mcp"
    }
  }
}
```

On Windows the MCP adapter lives in the AI SSH install directory, for example `C:\Program Files\AI SSH\aissh-mcp.exe`.

## Headless deployment

The desktop app is one front end, not a requirement. `aisshd` and `aissh-mcp` build and run on their own, including Linux, and own the same endpoints and configuration:

```sh
cargo build --release -p aisshd -p aissh-mcp
./target/release/aisshd            # binds ~/.aissh/run/aisshd.sock
```

For embedding into container images, build fully static Linux binaries:

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl -p aisshd -p aissh-mcp
```

The results are self-contained executables that depend on nothing but the kernel. `scripts/install-local.sh` installs `aisshd` as a login LaunchAgent on macOS, and `scripts/install-local.ps1` is its Windows counterpart.

In headless mode targets are edited in `~/.aissh/config.toml`; changes take effect on daemon restart or via the `ReloadConfig` request. A configuration written without the desktop-only `quit_daemon_on_app_exit` and `launch_at_login` keys loads with both false, and the desktop app can open a file written this way.

Only one daemon can serve a configuration root: the Windows endpoint is a named pipe derived from the root, and the Unix socket is exclusive. Do not run a headless `aisshd` and the app's bundled helper against the same root at once.

Ordinary commands should use `ssh_exec_start` followed by `ssh_command_poll`. The command runs through `/bin/sh -c`, so shell builtins, pipelines, redirections, and compound scripts are supported. PTY tools are reserved for interactive prompts, persistent shell state, and full-screen terminal programs. A logical session permits only one foreground exec or PTY at a time.

### Moving files

Use `ssh_file_upload`, `ssh_file_download`, `ssh_file_write`, and `ssh_file_read` rather than piping base64 through a shell heredoc. They run over a real SFTP subsystem channel, so nothing passes through shell quoting and no encoding round trip can alter the bytes.

Every write is staged: the content lands at a sibling temp path in the destination directory, its bytes are hashed, the remote host is asked for the digest of what actually arrived, and only a match is renamed into place. A truncated or mangled transfer therefore cannot appear at the destination, and a mismatch fails with `TRANSFER_VERIFY_FAILED` while the previous content is left untouched. Downloads use the same discipline locally. Verification needs a hashing tool (`sha256sum` or `shasum -a 256`) on the remote host; without one the transfer still completes and reports `verified: false` rather than pretending otherwise.

`ssh_file_write` with `if_changed: true` compares the remote digest first and skips an identical write, and `ssh_file_read` reports the full size alongside `truncated` so a capped read is never mistaken for a complete file. `ssh_file_read` uses SFTP, so for a path the login user cannot open (for example a Docker volume under `/var/lib/docker`) pass `sudo: true`. `ssh_file_stat` follows symlinks, and `ssh_file_mkdir` creates parents by default.

Event sequence numbers are scoped to the session, not to an individual command. Start polling a new command with `after_sequence: 0`, then pass the returned `next_sequence` to the next call. Output is returned in ascending order. A terminal `command.status` means remote execution has ended, but paged output may remain; stop only when `poll_complete` is true.

### Waiting for output instead of sleeping

`ssh_command_poll` blocks up to `wait_seconds` (default 30, maximum 300) and returns as soon as output arrives. It only ever waits during a genuinely quiet phase, so a long build no longer needs a client-side sleep loop. When the budget expires with nothing new, `progress.timed_out` is set and `progress.seconds_since_last_output` reports how long the command has been silent — that pair is what distinguishes steady work from a stall. `ssh_shell_read` takes the same argument but defaults to 0 so an observer never blocks.

### Reading responses efficiently

`ssh_command_poll`, `ssh_shell_read`, and `ssh_file_read` accept `detail`, which defaults to `compact`:

- Output is returned as `chunks`: one entry per run of same-stream events, carrying the merged text and the sequence range it covers. `detail: "full"` restores the per-event `events` array with a `data_base64` field on each entry.
- The full command text is not echoed back on every page. The first page carries `command_preview` (at most 200 characters); later pages omit it, since the caller already has it.
- `content[].text` carries the rendered output, bounded at 8 KiB, rather than a JSON re-serialization of the whole payload. `structuredContent` remains the machine-readable channel.

For reference, a 338-line file-hash listing arrives as about 37 KB in the default mode instead of about 103 KB in `full`.

### Truncation has three separate causes

`truncation` names each one instead of leaving `recording_truncated: false` to be misread as "the output was complete":

| Field | Meaning |
| --- | --- |
| `page_truncated` | This response was cut short. More output is waiting; keep polling. Same as `has_more`. |
| `recording_truncated` | The session's `recording_limit_mib` budget dropped earlier output. It is no longer in storage. |
| `live_tail_dropped` | The in-memory overflow buffer discarded its oldest entries. Some output is unrecoverable. |

### When a connection drops

If the SSH transport ends before an exit status arrives, the command is reported as `interrupted`, not `failed` — the two are deliberately different, because a dropped link says nothing about the exit code. The response sets `remote_state_unknown` and adds a warning that distinguishes the two cases: if output was received, the remote process definitely started and may still be running; if nothing was received, whether it started is unknown.

The daemon never re-runs an interrupted command, since it cannot know how far it got. It drops the dead connection and reconnects on the next command, up to `reconnect_attempts` times with `reconnect_backoff_seconds` between attempts. A session whose reconnect fails is reported as `disconnected` rather than keeping a dead handle around.

### Watching concurrent work

`ssh_commands_list` lists commands across every session, newest first, defaulting to running ones, with a `command_preview` and `seconds_since_last_output` for each. Pair it with `ssh_command_cancel` to manage several long tasks at once.

Long-running non-interactive work can use `ssh_exec_background`. It returns the same command handle used by `ssh_command_poll` and `ssh_command_cancel`, does not occupy the session foreground, and defaults to a 24-hour timeout. Closing the session cancels its foreground and background commands.

## Workspace

- `apps/daemon`: daemon, local endpoint server (Unix socket or named pipe), lifecycle tasks
- `apps/mcp-server`: MCP JSON-RPC stdio adapter
- `apps/desktop`: Tauri 2 tray and React/xterm.js observer
- `crates/protocol`: versioned MessagePack IPC contract
- `crates/ipc`: the local transport, and the peer-identity check that goes with it
- `crates/config`: versioned TOML and owner-only enforcement (mode bits or a DACL)
- `crates/ssh`: `russh` authentication, exec and PTY channels, SFTP subsystem, and the staged/verified transfer engine
- `crates/session`: concurrency, timeout, cancellation, and idle state
- `crates/storage`: SQLite WAL history, retention, and recording caps
- `crates/logging`: shared daily file logging, retention, redaction, and panic hook

## Icons

`apps/desktop/src-tauri/icons/icon.svg` is the source. The raster set that the bundle and the UI favicon are built from is generated, not hand-edited:

```sh
cd apps/desktop
npm run icons
```

That writes every size plus `icon.icns` and `icon.ico` into `src-tauri/icons`. Two things about the set are deliberate:

- `bundle.icon` lists `icons/128x128.png` first. Tauri derives the window and menu bar tray icon from the first `.png` in that list, and it embeds the decoded pixels in the binary, so a 128px source is crisp where it matters without carrying a megabyte of unused pixels.
- The Android and iOS outputs and the Windows Store logos that `tauri icon` can emit are not committed. The app ships a macOS bundle and a Windows installer, never a store package, so the script deletes them and re-running it leaves a clean tree.

Re-running `npm run icons` rewrites `icon.icns` even when the artwork has not changed: the writer emits its image elements in a non-deterministic order, so the bytes differ while every embedded image is identical. Commit that file when the design changes, not on every regeneration.

## Automatic updates

The app checks for a new release shortly after launch, and asks before installing one. A check the user did not ask for stays silent about being up to date and about failing, so an offline launch never opens a dialog; **Check for Updates…** in the menu bar reports the outcome either way.

Installing downloads the update archive, verifies a minisign signature over those exact bytes, replaces the app bundle and restarts the app. The `aisshd` daemon and any SSH session it owns are separate processes, so a restart does not interrupt them.

The signature is independent of Apple code signing: it is what makes a download tamper-proof, and it is the reason the app can update itself while releases remain unsigned. The public key lives in `apps/desktop/src-tauri/tauri.conf.json`; the private key and its password are repository secrets used only when building a release.

The release workflow builds both the macOS bundle and the Windows installer, so `latest.json` carries `darwin-*` and `windows-x86_64` entries. A Windows build checks the same manifest and updates from the NSIS installer, whose signature is verified before it runs.

```
TAURI_SIGNING_PRIVATE_KEY           contents of ~/.tauri/ai-ssh-updater.key
TAURI_SIGNING_PRIVATE_KEY_PASSWORD  contents of ~/.tauri/ai-ssh-updater.key.password
```

Without `TAURI_SIGNING_PRIVATE_KEY` the release workflow stops before building, because a release that cannot sign an update archive would ship an app that can never update itself.

Generate the key pair once with `scripts/generate-updater-key.sh`. It writes both halves outside the repository, prints the exact `gh secret set` commands, and refuses to overwrite an existing pair. Keep both files backed up: they cannot be regenerated, and rotating the key means every installed copy needs one manual download before it can auto-update again. The first release that contains the updater also has to be installed by hand for the same reason.

An installed app polls `https://github.com/j7ur8/AI_SSH/releases/latest/download/latest.json`, so a release is only picked up once it is the repository's latest published release and carries that file as an asset.

## Release

Releases are cut from a tag, and the tag workflow keeps the version and the tag in step.

1. Run the **Tag** workflow from the Actions tab (or `workflow_dispatch`) with the version to release, for example `0.2.0`. Use `dry_run` first to see the diff without pushing.
2. That run validates the version, confirms it is newer and the tag is free, runs the tests, bumps the version in `Cargo.toml`, `apps/desktop/package.json` and `apps/desktop/src-tauri/tauri.conf.json`, commits, creates the annotated tag, and pushes it.
3. It then invokes the **Release** workflow, which checks that the tag matches the declared version, builds the universal `.app` for `aarch64-apple-darwin` and `x86_64-apple-darwin` together with the Windows NSIS installer, verifies both bundles, and publishes a GitHub Release.

A release publishes the zipped macOS app and the Windows installer, each with a SHA-256 file, plus the updater inputs: the `.app.tar.gz`, the installer, their `.sig` files, and `latest.json`. `scripts/generate-update-manifest.py` writes the manifest. Before publishing, the workflow checks the macOS manifest against `tauri_plugin_updater::RemoteRelease`, verifies each artifact's signature against the public key compiled into the app, and checks that every platform key is present, so a release cannot go out that installed copies would refuse to install.

Pushing a `v*` tag by hand also starts the Release workflow, so tagging locally with `git tag -a v0.2.0 && git push origin v0.2.0` works too. In that case bump the version first, or the tag check will fail on purpose.

The version is declared in three files because three toolchains read it. They must agree, and `scripts/bump-version.sh` is the only thing that should change them:

```sh
scripts/bump-version.sh --check       # fail if the three disagree
scripts/bump-version.sh --print       # the agreed version
scripts/bump-version.sh --set 0.2.0   # write it everywhere and sync Cargo.lock
```

### Why the app is unsigned

Signing and notarization need credentials tied to a specific Apple Developer ID, and the repository intentionally holds none. The Release workflow therefore publishes an unsigned app and the release notes tell the reader to open it once with Control-click > Open. To sign, add the Apple secrets to the repository and a signing step to the `build` job; Tauri reads `APPLE_CERTIFICATE`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID` from the environment.

The Windows installer is unsigned as well, so SmartScreen warns on first run. Signing it means adding a code-signing certificate and a signing step to the `build-windows` job.

### How the app carries its helpers

`npm run prepare:helpers` builds `aisshd` and `aissh-mcp` and stages them into `src-tauri/binaries`, which the bundle ships as a resource. On Windows the files are staged under their plain names and the installer copies them to the install root, beside `ai-ssh-desktop.exe`, so an MCP client points at the same directory as the app. On macOS a universal build stages one helper per architecture, and the app installs whichever one matches the machine it runs on into `~/.aissh/bin`, so a single download is native on both. `scripts/prepare-helpers.mjs --target universal-apple-darwin` does that staging by hand; `AISSH_HELPER_TARGET` does the same for `npm run tauri build`.

CI runs in `.github/workflows/ci.yml`: hermetic Rust checks, a job that starts a real `sshd` and runs the SFTP and MCP integration harnesses against it, the desktop app type-check and native tests, and a static `x86_64-unknown-linux-musl` build of the headless helpers.

## Tests

```sh
cargo fmt --all -- --check
cargo test --workspace --exclude ai-ssh-desktop --all-targets
cargo test -p ai-ssh-desktop        # macOS or Windows
```

The desktop crate is excluded on Linux because a Tauri build needs `webkit2gtk`; CI runs its tests on macOS and type-checks it on Windows.
