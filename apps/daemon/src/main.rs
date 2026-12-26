use aissh_config::{Config, Paths};
use aissh_ipc::{Listener, Stream};
use aissh_logging::LOG_RETENTION_DAYS;
use aissh_protocol::{
    ErrorPayload, PROTOCOL_VERSION, Request, RequestFrame, Response, ResponseData, read_frame,
    write_frame,
};
use aissh_session::{SessionManager, events_response};
use aissh_storage::Storage;
use anyhow::{Context, Result};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use tracing::{error, info, warn};

/// Printed when the configuration cannot be read, which is nearly always because
/// it is readable by more accounts than the one that owns it.
const CONFIG_HINT: &str = if cfg!(windows) {
    "copy config.example.toml and grant access only to your account"
} else {
    "copy config.example.toml and chmod 600"
};

/// Hides the console window Windows opens for a console program that is started
/// outside a terminal, which is how a shortcut, a logon entry or a double-click
/// starts this daemon.
///
/// Only a console this process is alone on was created for it and is therefore
/// its to hide. A console shared with a shell is the window whoever ran the
/// daemon from a terminal is reading, and hiding that would take their terminal
/// away with it.
#[cfg(windows)]
fn hide_own_console() {
    use windows_sys::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};

    let mut attached = [0u32; 4];
    let processes = unsafe { GetConsoleProcessList(attached.as_mut_ptr(), attached.len() as u32) };
    if processes != 1 {
        return;
    }
    let window = unsafe { GetConsoleWindow() };
    if !window.is_null() {
        unsafe { ShowWindow(window, SW_HIDE) };
    }
}

#[cfg(not(windows))]
fn hide_own_console() {}

const USAGE: &str = "Usage: aisshd [--help] [--version]\n\nRuns the AI SSH local daemon.\n";

/// Returns informational text when an argument asks for help or the version,
/// so probing the binary does not start a daemon that then runs forever.
fn informational_output(args: impl Iterator<Item = String>) -> Option<String> {
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Some(USAGE.to_owned()),
            "-V" | "--version" => {
                return Some(format!("aisshd {}", env!("CARGO_PKG_VERSION")));
            }
            _ => {}
        }
    }
    None
}

#[tokio::main]
async fn main() -> Result<()> {
    if let Some(output) = informational_output(std::env::args().skip(1)) {
        println!("{output}");
        return Ok(());
    }
    hide_own_console();
    let _logging_guard = aissh_logging::init("aisshd", true, LOG_RETENTION_DAYS);
    if let Err(error) = run().await {
        error!(%error, "aisshd terminated with error");
        return Err(error);
    }
    Ok(())
}

async fn run() -> Result<()> {
    let paths = Paths::discover()?;
    Config::ensure_exists(&paths)?;
    let config = Config::load(&paths)
        .with_context(|| format!("cannot load {} ({CONFIG_HINT})", paths.config.display()))?;
    let mut listener = Listener::bind(&paths.endpoint()).await?;
    listener.harden()?;
    let storage = Arc::new(Storage::open(&paths.database, config.recording_limit_mib)?);
    storage.interrupt_unfinished()?;
    storage.cleanup(config.retention_days)?;
    let manager = SessionManager::new(config, paths.clone(), storage);
    info!(
        endpoint = %listener.endpoint().display(),
        version = env!("CARGO_PKG_VERSION"),
        pid = std::process::id(),
        "aisshd is ready"
    );
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let reaper = Arc::clone(&manager);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            reaper.reap_idle().await;
        }
    });
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_ok() && *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let stream = accepted?;
                match stream.same_user() {
                    Ok(true) => {
                        let manager = Arc::clone(&manager);
                        let shutdown = shutdown_tx.clone();
                        tokio::spawn(async move {
                            if let Err(error) = serve_client(stream, manager, shutdown).await {
                                warn!(%error,"IPC client disconnected");
                            }
                        });
                    }
                    Ok(false) => warn!("rejected IPC connection from another user"),
                    Err(error) => error!(%error,"cannot inspect IPC peer"),
                }
            }
        }
    }
    listener.cleanup();
    info!("aisshd stopped by local request");
    Ok(())
}

fn request_name(request: &Request) -> &'static str {
    match request {
        Request::Handshake { .. } => "handshake",
        Request::TargetsList => "targets_list",
        Request::SessionsList { .. } => "sessions_list",
        Request::SessionCreate { .. } => "session_create",
        Request::SessionStatus { .. } => "session_status",
        Request::SessionClose { .. } => "session_close",
        Request::ExecStart { .. } => "exec_start",
        Request::ExecBackground { .. } => "exec_background",
        Request::CommandPoll { .. } => "command_poll",
        Request::CommandCancel { .. } => "command_cancel",
        Request::CommandsList { .. } => "commands_list",
        Request::ShellOpen { .. } => "shell_open",
        Request::ShellWrite { .. } => "shell_write",
        Request::ShellRead { .. } => "shell_read",
        Request::ShellResize { .. } => "shell_resize",
        Request::ShellClose { .. } => "shell_close",
        Request::FileStat { .. } => "file_stat",
        Request::FileRead { .. } => "file_read",
        Request::FileWrite { .. } => "file_write",
        Request::FileUpload { .. } => "file_upload",
        Request::FileDownload { .. } => "file_download",
        Request::FileMkdir { .. } => "file_mkdir",
        Request::ReloadConfig => "reload_config",
        Request::DaemonShutdown => "daemon_shutdown",
    }
}

async fn serve_client(
    mut stream: Stream,
    manager: Arc<SessionManager>,
    shutdown: watch::Sender<bool>,
) -> Result<()> {
    let mut client_name = String::from("unknown");
    loop {
        let frame: RequestFrame = match read_frame(&mut stream).await {
            Ok(v) => v,
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => {
                warn!(%error, client = %client_name, "cannot read IPC frame");
                return Err(error.into());
            }
        };
        let operation = request_name(&frame.request);
        let request_id = frame.request_id;
        let mut shutdown_requested = false;
        let result = match frame.request {
            Request::Handshake {
                protocol_version,
                client_name: name,
            } => {
                if protocol_version != PROTOCOL_VERSION {
                    Err(ErrorPayload::new(
                        "PROTOCOL_MISMATCH",
                        format!(
                            "daemon uses protocol {PROTOCOL_VERSION}, client requested {protocol_version}"
                        ),
                    ))
                } else {
                    client_name = name;
                    Ok(ResponseData::Handshake {
                        protocol_version: PROTOCOL_VERSION,
                        daemon_version: env!("CARGO_PKG_VERSION").into(),
                    })
                }
            }
            Request::TargetsList => Ok(ResponseData::Targets(manager.targets().await)),
            Request::SessionsList { include_history } => manager
                .sessions(include_history)
                .await
                .map(ResponseData::Sessions),
            Request::SessionCreate { target_id, purpose } => manager
                .create(&target_id, &purpose, &client_name)
                .await
                .map(ResponseData::Session),
            Request::SessionStatus { session_id } => {
                manager.status(&session_id).await.map(ResponseData::Session)
            }
            Request::SessionClose { session_id } => {
                manager.close(&session_id).await.map(|_| ResponseData::Ack)
            }
            Request::ExecStart {
                session_id,
                command,
                cwd,
                env,
                timeout_seconds,
            } => manager
                .exec_start(&session_id, &command, cwd.as_deref(), env, timeout_seconds)
                .await
                .map(ResponseData::Command),
            Request::ExecBackground {
                session_id,
                command,
                cwd,
                env,
                timeout_seconds,
            } => manager
                .exec_background(&session_id, &command, cwd.as_deref(), env, timeout_seconds)
                .await
                .map(ResponseData::Command),
            Request::CommandPoll {
                command_id,
                after_sequence,
                max_bytes,
                wait_seconds,
            } => manager
                .command_poll(&command_id, after_sequence, max_bytes, wait_seconds)
                .await
                .map(|page| {
                    // `command` already carries the primary entry in full; a
                    // second copy in `commands` would re-send the same object
                    // (including the command text) on every single poll.
                    events_response(
                        Some(page.command),
                        Vec::new(),
                        page.events,
                        after_sequence,
                        page.more,
                        page.warnings,
                        page.progress,
                    )
                }),
            Request::CommandCancel { command_id } => manager
                .command_cancel(&command_id)
                .await
                .map(|_| ResponseData::Ack),
            Request::CommandsList {
                session_id,
                include_finished,
                limit,
            } => manager
                .commands(session_id.as_deref(), include_finished, limit)
                .await
                .map(ResponseData::Commands),
            Request::ShellOpen {
                session_id,
                cols,
                rows,
                term,
            } => manager
                .shell_open(&session_id, cols, rows, &term)
                .await
                .map(ResponseData::Session),
            Request::ShellWrite { session_id, data } => manager
                .shell_write(&session_id, &data)
                .await
                .map(|_| ResponseData::Ack),
            Request::ShellRead {
                session_id,
                after_sequence,
                max_bytes,
                wait_seconds,
            } => manager
                .shell_read(&session_id, after_sequence, max_bytes, wait_seconds)
                .await
                .map(|page| {
                    events_response(
                        None,
                        page.commands,
                        page.events,
                        after_sequence,
                        page.more,
                        Vec::new(),
                        page.progress,
                    )
                }),
            Request::ShellResize {
                session_id,
                cols,
                rows,
            } => manager
                .shell_resize(&session_id, cols, rows)
                .await
                .map(|_| ResponseData::Ack),
            Request::ShellClose { session_id } => manager
                .shell_close(&session_id)
                .await
                .map(|_| ResponseData::Ack),
            Request::FileStat {
                session_id,
                remote_path,
                hash,
            } => manager
                .file_stat(&session_id, &remote_path, hash)
                .await
                .map(ResponseData::FileStat),
            Request::FileRead {
                session_id,
                remote_path,
                max_bytes,
                sudo,
            } => manager
                .file_read(&session_id, &remote_path, max_bytes, sudo)
                .await
                .map(ResponseData::FileContent),
            Request::FileWrite {
                session_id,
                remote_path,
                data,
                append,
                create_dirs,
                mode,
                sudo,
                if_changed,
            } => manager
                .file_write(
                    &session_id,
                    &remote_path,
                    &data,
                    append,
                    create_dirs,
                    mode,
                    sudo,
                    if_changed,
                )
                .await
                .map(ResponseData::FileOutcome),
            Request::FileUpload {
                session_id,
                local_path,
                remote_path,
                create_dirs,
                mode,
                verify,
            } => manager
                .file_upload(
                    &session_id,
                    &local_path,
                    &remote_path,
                    create_dirs,
                    mode,
                    verify,
                )
                .await
                .map(ResponseData::FileOutcome),
            Request::FileDownload {
                session_id,
                remote_path,
                local_path,
                overwrite,
                create_dirs,
                verify,
            } => manager
                .file_download(
                    &session_id,
                    &remote_path,
                    &local_path,
                    overwrite,
                    create_dirs,
                    verify,
                )
                .await
                .map(ResponseData::FileOutcome),
            Request::FileMkdir {
                session_id,
                remote_path,
                parents,
                mode,
            } => manager
                .file_mkdir(&session_id, &remote_path, parents, mode)
                .await
                .map(|_| ResponseData::Ack),
            Request::ReloadConfig => manager.reload_config().await.map(|_| ResponseData::Ack),
            Request::DaemonShutdown => {
                shutdown_requested = true;
                Ok(ResponseData::Ack)
            }
        };
        if let Err(error) = &result {
            // Busy or missing sessions and rejected arguments are how a client
            // behaves, not a daemon fault, so they are warnings; anything else
            // stays an error.
            if aissh_logging::is_client_error(&error.code) {
                warn!(
                    request_id,
                    operation,
                    client = %client_name,
                    error_code = %error.code,
                    retryable = error.retryable,
                    error_message = %aissh_logging::redact_text(&error.message),
                    "IPC request failed"
                );
            } else {
                error!(
                    request_id,
                    operation,
                    client = %client_name,
                    error_code = %error.code,
                    retryable = error.retryable,
                    error_message = %aissh_logging::redact_text(&error.message),
                    "IPC request failed"
                );
            }
        }
        write_frame(
            &mut stream,
            &Response {
                request_id: frame.request_id,
                result,
            },
        )
        .await?;
        if shutdown_requested {
            let _ = shutdown.send(true);
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::informational_output;
    use aissh_protocol::{Request, RequestFrame};

    /// Every request name in the log must map to the protocol variant it came
    /// from, so an error log can be traced back without printing the request
    /// body (which can contain command text or file bytes).
    #[test]
    fn request_names_cover_every_variant_without_leaking_bodies() {
        let requests = [
            Request::Handshake {
                protocol_version: 3,
                client_name: "test".into(),
            },
            Request::TargetsList,
            Request::SessionsList {
                include_history: false,
            },
            Request::SessionCreate {
                target_id: "t".into(),
                purpose: "p".into(),
            },
            Request::SessionStatus {
                session_id: "s".into(),
            },
            Request::SessionClose {
                session_id: "s".into(),
            },
            Request::ExecStart {
                session_id: "s".into(),
                command: "secret-command".into(),
                cwd: None,
                env: Default::default(),
                timeout_seconds: None,
            },
            Request::ExecBackground {
                session_id: "s".into(),
                command: "secret-command".into(),
                cwd: None,
                env: Default::default(),
                timeout_seconds: None,
            },
            Request::CommandPoll {
                command_id: "c".into(),
                after_sequence: 0,
                max_bytes: 1024,
                wait_seconds: 0,
            },
            Request::CommandCancel {
                command_id: "c".into(),
            },
            Request::CommandsList {
                session_id: None,
                include_finished: false,
                limit: 50,
            },
            Request::ShellOpen {
                session_id: "s".into(),
                cols: 80,
                rows: 24,
                term: "xterm".into(),
            },
            Request::ShellWrite {
                session_id: "s".into(),
                data: b"payload".to_vec(),
            },
            Request::ShellRead {
                session_id: "s".into(),
                after_sequence: 0,
                max_bytes: 1024,
                wait_seconds: 0,
            },
            Request::ShellResize {
                session_id: "s".into(),
                cols: 80,
                rows: 24,
            },
            Request::ShellClose {
                session_id: "s".into(),
            },
            Request::FileStat {
                session_id: "s".into(),
                remote_path: "/tmp/a".into(),
                hash: false,
            },
            Request::FileRead {
                session_id: "s".into(),
                remote_path: "/tmp/a".into(),
                max_bytes: 1024,
                sudo: false,
            },
            Request::FileWrite {
                session_id: "s".into(),
                remote_path: "/tmp/a".into(),
                data: b"payload".to_vec(),
                append: false,
                create_dirs: false,
                mode: None,
                sudo: false,
                if_changed: false,
            },
            Request::FileUpload {
                session_id: "s".into(),
                local_path: "/tmp/a".into(),
                remote_path: "/tmp/b".into(),
                create_dirs: false,
                mode: None,
                verify: true,
            },
            Request::FileDownload {
                session_id: "s".into(),
                remote_path: "/tmp/b".into(),
                local_path: "/tmp/a".into(),
                overwrite: false,
                create_dirs: false,
                verify: true,
            },
            Request::FileMkdir {
                session_id: "s".into(),
                remote_path: "/tmp/a".into(),
                parents: true,
                mode: None,
            },
            Request::ReloadConfig,
            Request::DaemonShutdown,
        ];
        for request in &requests {
            let name = super::request_name(request);
            assert!(!name.is_empty());
            assert!(!name.contains("secret"));
            assert!(!name.contains("payload"));
        }
        // A frame is only referenced here so the unused import stays meaningful
        // when more request variants are added later.
        let _ = std::mem::size_of::<RequestFrame>();
    }

    #[test]
    fn help_and_version_answer_without_starting_the_daemon() {
        let help = informational_output(["--help".into()].into_iter()).unwrap();
        assert!(help.contains("Usage: aisshd"));
        let version = informational_output(["--version".into()].into_iter()).unwrap();
        assert!(version.starts_with("aisshd "));
        assert!(informational_output(std::iter::empty()).is_none());
        assert!(informational_output(["other".into()].into_iter()).is_none());
    }
}
