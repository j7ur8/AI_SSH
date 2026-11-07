# AI SSH

AI SSH is a headless local SSH session service for AI clients. The `aissh-mcp` stdio server exposes SSH operations as MCP tools; the MCP process delegates all connection ownership to `aisshd` over a same-user local endpoint — a Unix socket on Linux and macOS, a named pipe on Windows.

`aisshd` owns every SSH connection, records all session output to a SQLite history, and survives client restarts. There is no UI and no HTTP server: the only surfaces are the local IPC endpoint and the MCP stdio adapter.

## Security model

- Host-key verification is deliberately disabled. The accepted SHA256 fingerprint is recorded and displayed.
- Passwords and private-key passphrases are plaintext in `~/.aissh/config.toml`; recordings are plaintext SQLite data.
- `config.toml` and private keys must be readable only by their owner. Unix states that as mode `0600` and checks it; Windows states it as a DACL that grants access to nobody but that account, `SYSTEM` and `Administrators`, and reads the DACL back to check it. Directories are `0700`, or carry the same inheritable DACL so everything created inside inherits it. Keys outside `~/.aissh/keys` are rejected.
- Login passwords are never returned through MCP and are never injected into `sudo` or other prompts.
- The local endpoint is reachable only by the account that owns it. On Unix the socket is mode `0600` and the daemon compares the connecting peer's UID against its own. On Windows the pipe is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a second process cannot attach to the name a running daemon owns, and with `PIPE_REJECT_REMOTE_CLIENTS`, so no client can arrive over SMB; the daemon then compares the client's token user SID against its own and refuses a connection it cannot attribute.
- `ssh_file_upload` and `ssh_file_download` read and write **local** paths on this machine at the MCP client's request. They require an absolute path (or `~`), and a download refuses to replace an existing file unless `overwrite` is set. This grants a same-UID MCP client nothing it could not already do for itself, but it is a deliberate widening of what the daemon touches and is stated here explicitly.
- `ssh_file_write` and `ssh_file_read` accept `sudo: true`, which runs the privileged step through `sudo -n` over an exec channel. That only works when passwordless sudo is permitted for the login user; the login password is never supplied to it.

## Configuration

Everything lives under the configuration root, `~/.aissh` by default. `AISSH_ROOT` relocates the entire tree (config, keys, data, run, bin) — that is how test harnesses and embedding hosts get an isolated instance.

`config.toml` declares daemon settings and SSH targets:

```toml
version = 1
retention_days = 30
idle_timeout_seconds = 1800
connect_timeout_seconds = 15
keepalive_seconds = 30
recording_limit_mib = 500
reconnect_attempts = 1
reconnect_backoff_seconds = 2

[[targets]]
id = "kali"
name = "Kali tool container"
host = "j7h3ck-kali-proj_001"
port = 22
username = "kali"

[targets.auth]
type = "password"
password = "..."
```

Private keys referenced by `targets.auth` must live in `~/.aissh/keys` (mode `0600`). Edits take effect on daemon restart, or immediately via the `ReloadConfig` request.

## Building

Prerequisites are current stable Rust (1.85+). On Windows a C compiler is needed for the crates that build C (`rusqlite` with the bundled SQLite).

```sh
cargo build --release -p aisshd -p aissh-mcp
```

For embedding into container images, build fully static linux binaries:

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl -p aisshd -p aissh-mcp
```

The results are self-contained executables that depend on nothing but the kernel.

## Running

Start the daemon with no arguments:

```sh
./aisshd            # binds ~/.aissh/run/aisshd.sock, or \\.\pipe\aissh-<hash> on Windows
```

Configure an MCP client with the stable executable path:

```json
{
  "mcpServers": {
    "ai-ssh": {
      "command": "/usr/local/bin/aissh-mcp"
    }
  }
}
```

`aissh-mcp` and `aisshd` are versioned together: both exchange protocol version 3, and a mismatch is refused with `PROTOCOL_MISMATCH` rather than half-working.

The legacy `scripts/install-local.sh` command installs `aisshd` as a login LaunchAgent on macOS. `scripts/install-local.ps1` is its Windows counterpart.

## Using the tools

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
- `crates/protocol`: versioned MessagePack IPC contract
- `crates/ipc`: the local transport, and the peer-identity check that goes with it
- `crates/config`: versioned TOML and owner-only enforcement (mode bits or a DACL)
- `crates/ssh`: `russh` authentication, exec and PTY channels, SFTP subsystem, and the staged/verified transfer engine
- `crates/session`: concurrency, timeout, cancellation, and idle state
- `crates/storage`: SQLite WAL history, retention, and recording caps

## Tests

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets
```

CI runs in `.github/workflows/ci.yml`: hermetic Rust checks, a job that starts a real `sshd` and runs the SFTP and MCP integration harnesses against it, Windows checks for the named-pipe/DACL paths, and a static musl build producing embeddable linux binaries.
