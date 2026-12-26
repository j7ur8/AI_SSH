// A release build is a Windows GUI application, so launching it from a shortcut
// does not open a console window beside the tray icon. A debug build keeps the
// console, which is where its log output and panics are readable.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

use aissh_config::{Config, Paths};
use aissh_ipc::Stream;
use aissh_logging::LOG_RETENTION_DAYS;
use aissh_protocol::{
    PROTOCOL_VERSION, Request, RequestFrame, Response, ResponseData, read_frame, write_frame,
};
use anyhow::{Context, Result as AnyResult, bail};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};
#[cfg(not(target_os = "macos"))]
use tauri::menu::MenuItem;
#[cfg(target_os = "macos")]
use tauri::menu::{IconMenuItem, NativeIcon};
use tauri::{
    Emitter, Manager, WebviewUrl, WebviewWindowBuilder,
    menu::{Menu, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tracing::{error, info, warn};

#[cfg(any(not(windows), test))]
mod double_click;
mod proxy;
mod updates;

/// Logs a failed Tauri command and returns the message the frontend expects.
///
/// The daemon not being reachable yet is an expected startup and polling
/// condition (the window polls every two seconds while the daemon is starting),
/// so it is recorded at debug level; any other failure stays an error.
fn command_error(command: &'static str, error: impl std::fmt::Display) -> String {
    let message = error.to_string();
    if message.starts_with("aisshd unavailable") {
        tracing::debug!(
            command,
            error = %aissh_logging::redact_text(&message),
            "tauri command failed"
        );
    } else {
        error!(
            command,
            error = %aissh_logging::redact_text(&message),
            "tauri command failed"
        );
    }
    message
}

struct AppState {
    paths: Paths,
    request_id: AtomicU64,
    exit_in_progress: AtomicBool,
}

/// The handshake name the desktop CLI view identifies itself with. The daemon
/// records it on created sessions, so CLI shells stay recognisable in the
/// session list and can be re-attached after an app restart.
const CLIENT_NAME_CLI: &str = "AI SSH CLI";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DaemonPromptAction {
    Start,
    Exit,
}

fn daemon_prompt_action(approved: bool) -> DaemonPromptAction {
    if approved {
        DaemonPromptAction::Start
    } else {
        DaemonPromptAction::Exit
    }
}

fn dispatch_daemon_prompt(approved: bool, start: impl FnOnce(), exit: impl FnOnce()) {
    match daemon_prompt_action(approved) {
        DaemonPromptAction::Start => start(),
        DaemonPromptAction::Exit => exit(),
    }
}

impl AppState {
    async fn call(&self, request: Request) -> Result<ResponseData, String> {
        self.call_as("AI SSH Menubar", request).await
    }

    /// Calls the daemon over a fresh connection, presenting `client_name` in
    /// the handshake so the daemon can attribute sessions this call creates.
    async fn call_as(&self, client_name: &str, request: Request) -> Result<ResponseData, String> {
        let mut stream = Stream::connect(&self.paths.endpoint())
            .await
            .map_err(|e| format!("aisshd unavailable: {e}"))?;
        let handshake = self.request_id.fetch_add(1, Ordering::Relaxed);
        write_frame(
            &mut stream,
            &RequestFrame {
                request_id: handshake,
                request: Request::Handshake {
                    protocol_version: PROTOCOL_VERSION,
                    client_name: client_name.into(),
                },
            },
        )
        .await
        .map_err(|e| e.to_string())?;
        let response: Response = read_frame(&mut stream).await.map_err(|e| e.to_string())?;
        response.result.map_err(|e| e.to_string())?;
        let id = self.request_id.fetch_add(1, Ordering::Relaxed);
        write_frame(
            &mut stream,
            &RequestFrame {
                request_id: id,
                request,
            },
        )
        .await
        .map_err(|e| e.to_string())?;
        let response: Response = read_frame(&mut stream).await.map_err(|e| e.to_string())?;
        response.result.map_err(|e| e.to_string())
    }
}

#[tauri::command]
async fn sessions(
    state: tauri::State<'_, AppState>,
    include_history: bool,
) -> Result<ResponseData, String> {
    state
        .call(Request::SessionsList { include_history })
        .await
        .map_err(|error| command_error("sessions", error))
}
#[tauri::command]
async fn targets(state: tauri::State<'_, AppState>) -> Result<ResponseData, String> {
    state
        .call(Request::TargetsList)
        .await
        .map_err(|error| command_error("targets", error))
}
#[tauri::command]
async fn session_create(
    state: tauri::State<'_, AppState>,
    target_id: String,
    purpose: String,
) -> Result<ResponseData, String> {
    // The CLI handshake name is what marks the session as re-attachable later.
    state
        .call_as(
            CLIENT_NAME_CLI,
            Request::SessionCreate { target_id, purpose },
        )
        .await
        .map_err(|error| command_error("session_create", error))
}
#[tauri::command]
async fn session_close(
    state: tauri::State<'_, AppState>,
    session_id: String,
) -> Result<ResponseData, String> {
    state
        .call(Request::SessionClose { session_id })
        .await
        .map_err(|error| command_error("session_close", error))
}
#[tauri::command]
async fn test_target(
    state: tauri::State<'_, AppState>,
    target_id: String,
) -> Result<ResponseData, String> {
    let created = state
        .call(Request::SessionCreate {
            target_id,
            purpose: "Menubar connection test".into(),
        })
        .await
        .map_err(|error| command_error("test_target", error))?;
    if let ResponseData::Session(info) = &created {
        // Closing is cleanup; a failure here would otherwise report a successful
        // connection test as a failure.
        let _ = state
            .call(Request::SessionClose {
                session_id: info.id.clone(),
            })
            .await;
    }
    Ok(created)
}
#[tauri::command]
async fn session_status(
    state: tauri::State<'_, AppState>,
    session_id: String,
) -> Result<ResponseData, String> {
    state
        .call(Request::SessionStatus { session_id })
        .await
        .map_err(|error| command_error("session_status", error))
}
#[tauri::command]
async fn session_events(
    state: tauri::State<'_, AppState>,
    session_id: String,
    after_sequence: u64,
    max_bytes: usize,
    wait_seconds: Option<u64>,
) -> Result<ResponseData, String> {
    state
        .call(Request::ShellRead {
            session_id,
            after_sequence,
            max_bytes,
            // The observer polls on a timer and never blocks the daemon; the
            // interactive CLI view long-polls so keystroke echo stays tight.
            wait_seconds: wait_seconds.unwrap_or(0),
        })
        .await
        .map_err(|error| command_error("session_events", error))
}
#[tauri::command]
async fn shell_open(
    state: tauri::State<'_, AppState>,
    session_id: String,
    cols: u32,
    rows: u32,
    term: String,
) -> Result<ResponseData, String> {
    state
        .call(Request::ShellOpen {
            session_id,
            cols,
            rows,
            term,
        })
        .await
        .map_err(|error| command_error("shell_open", error))
}
#[tauri::command]
async fn shell_write(
    state: tauri::State<'_, AppState>,
    session_id: String,
    data: Vec<u8>,
) -> Result<ResponseData, String> {
    state
        .call(Request::ShellWrite { session_id, data })
        .await
        .map_err(|error| command_error("shell_write", error))
}
#[tauri::command]
async fn shell_resize(
    state: tauri::State<'_, AppState>,
    session_id: String,
    cols: u32,
    rows: u32,
) -> Result<ResponseData, String> {
    state
        .call(Request::ShellResize {
            session_id,
            cols,
            rows,
        })
        .await
        .map_err(|error| command_error("shell_resize", error))
}
#[tauri::command]
async fn reload_config(state: tauri::State<'_, AppState>) -> Result<ResponseData, String> {
    state
        .call(Request::ReloadConfig)
        .await
        .map_err(|error| command_error("reload_config", error))
}
#[tauri::command]
fn config_get(state: tauri::State<'_, AppState>) -> Result<Config, String> {
    Config::load(&state.paths).map_err(|error| command_error("config_get", error))
}

fn set_autostart(app: &tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let autolaunch = app.autolaunch();
    let is_enabled = autolaunch
        .is_enabled()
        .map_err(|error| command_error("set_autostart", error))?;
    if is_enabled == enabled {
        return Ok(());
    }
    if enabled {
        autolaunch.enable()
    } else {
        autolaunch.disable()
    }
    .map_err(|error| command_error("set_autostart", error))
}

#[tauri::command]
async fn config_save(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    config: Config,
) -> Result<ResponseData, String> {
    let previous =
        Config::load(&state.paths).map_err(|error| command_error("config_save", error))?;
    config
        .save_atomic(&state.paths)
        .map_err(|error| command_error("config_save", error))?;
    if let Err(error) = set_autostart(&app, config.launch_at_login) {
        let _ = previous.save_atomic(&state.paths);
        let _ = set_autostart(&app, previous.launch_at_login);
        let message = format!("cannot update launch at login: {error}");
        error!(command = "config_save", error = %message, "tauri command failed");
        return Err(message);
    }
    state
        .call(Request::ReloadConfig)
        .await
        .map_err(|error| command_error("config_save", error))
}
#[tauri::command]
fn retention_days(state: tauri::State<'_, AppState>) -> Result<u32, String> {
    Config::load(&state.paths)
        .map(|v| v.retention_days)
        .map_err(|error| command_error("retention_days", error))
}
#[tauri::command]
async fn set_retention_days(
    state: tauri::State<'_, AppState>,
    days: u32,
) -> Result<ResponseData, String> {
    if !(1..=3650).contains(&days) {
        return Err(command_error(
            "set_retention_days",
            "retention must be between 1 and 3650 days",
        ));
    }
    let mut config =
        Config::load(&state.paths).map_err(|error| command_error("set_retention_days", error))?;
    config.retention_days = days;
    config
        .save_atomic(&state.paths)
        .map_err(|error| command_error("set_retention_days", error))?;
    state
        .call(Request::ReloadConfig)
        .await
        .map_err(|error| command_error("set_retention_days", error))
}
/// Opens a directory in the platform's file manager.
fn open_in_file_manager(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(not(windows))]
    let program = "open";

    Command::new(program)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| command_error("open_directory", error))
}

#[tauri::command]
fn open_config(state: tauri::State<'_, AppState>) -> Result<(), String> {
    open_in_file_manager(&state.paths.root).map_err(|error| command_error("open_config", error))
}
#[tauri::command]
fn open_keys(state: tauri::State<'_, AppState>) -> Result<(), String> {
    open_in_file_manager(&state.paths.keys).map_err(|error| command_error("open_keys", error))
}

/// The absolute path of the installed MCP adapter, the one an MCP client is
/// configured with. Windows resolves it beside the app executable like the
/// startup check does; macOS and Linux install it into the configuration's
/// `bin` directory.
#[tauri::command]
fn mcp_helper_path(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    #[cfg(windows)]
    {
        let _ = &state;
        // The installer places the adapter beside the executable, which is
        // where the resource directory resolves to on Windows.
        let directory = app
            .path()
            .resource_dir()
            .map_err(|error| command_error("mcp_helper_path", error))?;
        Ok(directory
            .join(installed_helper_name("aissh-mcp"))
            .display()
            .to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Ok(state
            .paths
            .bin
            .join(installed_helper_name("aissh-mcp"))
            .display()
            .to_string())
    }
}

#[tauri::command]
fn update_proxy_get(
    state: tauri::State<'_, AppState>,
) -> Result<Option<proxy::UpdateProxy>, String> {
    proxy::load(&state.paths).map_err(|error| command_error("update_proxy_get", error))
}

#[tauri::command]
fn update_proxy_set(
    state: tauri::State<'_, AppState>,
    proxy: Option<proxy::UpdateProxy>,
) -> Result<(), String> {
    proxy::save(&state.paths, proxy.as_ref())
        .map_err(|error| command_error("update_proxy_set", error))
}

/// Closes the proxy window once the setting is saved. The webview cannot close
/// itself: the capability grants window commands to `main` only, so the close
/// goes through here instead of widening that grant.
#[tauri::command]
fn close_proxy_window(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(PROXY_WINDOW) {
        window
            .close()
            .map_err(|error| command_error("close_proxy_window", error))?;
    }
    Ok(())
}

async fn daemon_ready(paths: &Paths) -> bool {
    let probe = async {
        let mut stream = Stream::connect(&paths.endpoint()).await.ok()?;
        write_frame(
            &mut stream,
            &RequestFrame {
                request_id: 1,
                request: Request::Handshake {
                    protocol_version: PROTOCOL_VERSION,
                    client_name: "AI SSH startup probe".into(),
                },
            },
        )
        .await
        .ok()?;
        let response: Response = read_frame(&mut stream).await.ok()?;
        response.result.ok()?;
        Some(())
    };
    tokio::time::timeout(Duration::from_secs(1), probe)
        .await
        .ok()
        .flatten()
        .is_some()
}

async fn wait_for_daemon(paths: &Paths) -> bool {
    for _ in 0..50 {
        if daemon_ready(paths).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// Directory names a packaged app may keep its helpers in.
///
/// Windows installs them at the install root, which is also the resource
/// directory there. macOS keeps them under the resource directory's `binaries`
/// subdirectory. The crate's own `binaries` directory is the development
/// fallback in both cases.
fn helper_directories(app: &tauri::App) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Ok(resources) = app.path().resource_dir() {
        #[cfg(windows)]
        directories.push(resources);
        #[cfg(not(windows))]
        directories.push(resources.join("binaries"));
    }
    directories.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("binaries"));
    directories
}

/// The suffix a program carries on this platform. Windows resolves an executable
/// by its extension, so both the staged and the installed helper need one.
const EXECUTABLE_SUFFIX: &str = if cfg!(windows) { ".exe" } else { "" };

/// The file name a helper is installed under: at the install root on Windows,
/// and inside the configuration's `bin` directory on macOS.
fn installed_helper_name(name: &str) -> String {
    format!("{name}{EXECUTABLE_SUFFIX}")
}

/// Resolves a helper on Windows, where the installer places it beside the app
/// executable. There is no runtime copy: the install directory is the program
/// directory, and the adapter MCP clients are configured with lives there too.
#[cfg(windows)]
fn bundled_helper(app: &tauri::App, name: &str) -> Result<PathBuf, String> {
    let directories = helper_directories(app);
    let candidate = installed_helper_name(name);
    for directory in &directories {
        let path = directory.join(&candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    Err(format!(
        "helper {candidate} was not found; looked in [{}]",
        directories
            .iter()
            .map(|directory| directory.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// Returns the daemon path and verifies that the MCP adapter is installed too,
/// because an MCP client is configured with that path rather than launched from
/// the app.
#[cfg(windows)]
fn resolve_helpers(app: &tauri::App, _paths: &Paths) -> AnyResult<PathBuf> {
    let daemon = bundled_helper(app, "aisshd").map_err(anyhow::Error::msg)?;
    bundled_helper(app, "aissh-mcp").map_err(anyhow::Error::msg)?;
    Ok(daemon)
}

/// Architectures this process could be running as, native first.
///
/// A universal binary is two slices with independent compilations, so each slice
/// reports its own architecture and can pick the matching helper. Only macOS
/// ships one.
#[cfg(target_os = "macos")]
fn runtime_arches() -> &'static [&'static str] {
    if cfg!(target_arch = "aarch64") {
        &["aarch64", "x86_64"]
    } else {
        &["x86_64", "aarch64"]
    }
}

/// Candidate helper file names, most specific first.
///
/// A single-architecture build stages exactly the triple the Tauri CLI compiles
/// into this binary. A universal macOS build additionally stages one helper per
/// architecture, and a lipo'd helper is accepted too, so the packaged name is
/// matched in that order before falling back to the other architecture.
#[cfg(not(windows))]
fn helper_candidates(name: &str) -> Vec<String> {
    let native = format!(
        "{name}-{}{EXECUTABLE_SUFFIX}",
        env!("TAURI_ENV_TARGET_TRIPLE")
    );
    #[cfg(target_os = "macos")]
    {
        let mut candidates = vec![native, format!("{name}-universal-apple-darwin")];
        for arch in runtime_arches() {
            let candidate = format!("{name}-{arch}-apple-darwin");
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        candidates
    }
    #[cfg(not(target_os = "macos"))]
    {
        vec![native]
    }
}

#[cfg(not(windows))]
fn bundled_helper(app: &tauri::App, name: &str) -> Result<PathBuf, String> {
    let directories = helper_directories(app);
    let candidates = helper_candidates(name);
    for directory in &directories {
        for candidate in &candidates {
            let path = directory.join(candidate);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    Err(format!(
        "bundled helper {name} was not found; looked for [{}] in [{}]",
        candidates.join(", "),
        directories
            .iter()
            .map(|directory| directory.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// Gives an installed helper the mode Unix needs to execute it. The Windows
/// helpers are installed by the NSIS installer rather than copied by the app.
#[cfg(unix)]
fn restrict_helper(path: &Path) -> AnyResult<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(windows))]
fn install_helper(source: &Path, destination: &Path) -> AnyResult<()> {
    if destination.exists() && fs::read(source)? == fs::read(destination)? {
        restrict_helper(destination)?;
        return Ok(());
    }
    let temp = destination.with_extension("installing");
    fs::copy(source, &temp).with_context(|| {
        format!(
            "cannot copy helper {} to {}",
            source.display(),
            temp.display()
        )
    })?;
    restrict_helper(&temp)?;
    // Renaming over the destination is atomic, so a reader never sees a partial
    // helper.
    fs::rename(&temp, destination)?;
    Ok(())
}

#[cfg(not(windows))]
fn install_bundled_helpers(app: &tauri::App, paths: &Paths) -> AnyResult<()> {
    for name in ["aisshd", "aissh-mcp"] {
        let destination = paths.bin.join(installed_helper_name(name));
        match bundled_helper(app, name) {
            Ok(source) => install_helper(&source, &destination)?,
            // An older install keeps working when a build ships without helpers.
            Err(reason) => {
                if !destination.exists() {
                    bail!("{reason}");
                }
            }
        }
    }
    Ok(())
}

/// Windows reads the helpers from the install directory; macOS installs the
/// bundled copies into the configuration's `bin` directory and returns that
/// path.
#[cfg(not(windows))]
fn resolve_helpers(app: &tauri::App, paths: &Paths) -> AnyResult<PathBuf> {
    install_bundled_helpers(app, paths)?;
    Ok(paths.bin.join(installed_helper_name("aisshd")))
}

fn start_daemon(paths: &Paths, executable: &Path) -> AnyResult<()> {
    if !executable.is_file() {
        bail!("daemon executable is missing at {}", executable.display());
    }
    let stdout = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.data.join("aisshd.stdout.log"))?;
    let stderr = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.data.join("aisshd.stderr.log"))?;
    let mut command = Command::new(executable);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    // The app has no console of its own, so Windows would give this
    // console-subsystem child one: a black window on the desktop for a daemon
    // that reports through the log files opened above.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn().context("cannot launch aisshd")?;
    Ok(())
}

fn show_startup_error(app: tauri::AppHandle, message: impl Into<String>) {
    let message = message.into();
    error!(
        context = "startup",
        error = %aissh_logging::redact_text(&message),
        "startup failed"
    );
    let exit_handle = app.clone();
    app.dialog()
        .message(message)
        .title("AI SSH 无法启动")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::Ok)
        .show(move |_| exit_handle.exit(1));
}

/// Records a frontend error through the desktop file logger.
///
/// The frontend supplies only text: levels are limited to the three below,
/// every string is capped at [`MAX_FRONTEND_FIELD_BYTES`], and JSON context is
/// passed through [`aissh_logging::redact_json`] so credentials never reach
/// the file even if a caller attaches a config object by mistake.
#[tauri::command]
fn log_frontend_error(
    level: String,
    source: String,
    message: String,
    stack: Option<String>,
    context: Option<serde_json::Value>,
) -> Result<(), String> {
    let level = match level.as_str() {
        "error" => "error",
        "warn" => "warn",
        "info" => "info",
        _ => "error",
    };
    let source = aissh_logging::truncate_field(&source);
    let message = aissh_logging::truncate_field(&message);
    let stack = stack.map(|value| aissh_logging::truncate_field(&value));
    let context = context.map(|value| aissh_logging::redact_json(&value));
    let context_text = context
        .as_ref()
        .and_then(|value| serde_json::to_string(value).ok())
        .map(|text| aissh_logging::truncate_field(&text));
    match level {
        "warn" => warn!(
            target: "frontend",
            %source,
            stack = stack.as_deref().unwrap_or(""),
            context = context_text.as_deref().unwrap_or(""),
            "{message}"
        ),
        "info" => info!(
            target: "frontend",
            %source,
            stack = stack.as_deref().unwrap_or(""),
            context = context_text.as_deref().unwrap_or(""),
            "{message}"
        ),
        _ => error!(
            target: "frontend",
            %source,
            stack = stack.as_deref().unwrap_or(""),
            context = context_text.as_deref().unwrap_or(""),
            "{message}"
        ),
    }
    Ok(())
}

fn show_main_window(app: &tauri::AppHandle) -> AnyResult<()> {
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Regular)?;

    let window = if let Some(window) = app.get_webview_window("main") {
        window
    } else {
        WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
            .title("AI SSH Sessions")
            .inner_size(1040.0, 720.0)
            .min_inner_size(720.0, 480.0)
            .build()?
    };
    window.unminimize()?;
    window.show()?;
    window.set_focus()?;
    Ok(())
}

fn show_session_in_main(app: &tauri::AppHandle, session_id: &str) -> AnyResult<()> {
    show_main_window(app)?;
    app.emit_to("main", "select-session", session_id)?;
    Ok(())
}

/// The webview window label of the update proxy setting.
const PROXY_WINDOW: &str = "proxy";

/// Opens the update proxy setting, centered on the desktop. The window loads
/// the same bundle as the main window and picks its content from the query
/// string, so there is no second frontend entry to build.
fn show_proxy_window(app: &tauri::AppHandle) -> AnyResult<()> {
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Regular)?;

    if let Some(window) = app.get_webview_window(PROXY_WINDOW) {
        window.unminimize()?;
        window.show()?;
        window.set_focus()?;
        return Ok(());
    }
    WebviewWindowBuilder::new(
        app,
        PROXY_WINDOW,
        WebviewUrl::App("index.html?window=proxy".into()),
    )
    .title("Update Proxy")
    .inner_size(560.0, 220.0)
    .resizable(false)
    .center()
    .build()?;
    Ok(())
}

/// Whether a closing window should return the app to a menu bar only one.
///
/// The app keeps the `Regular` policy while any of its windows is on screen,
/// because that policy is what gives a window its application menu bar. It
/// returns to `Accessory` only once the last window is hidden, otherwise the
/// Dock keeps an icon with nothing behind it.
#[cfg(target_os = "macos")]
fn leave_regular_policy(main_visible: bool, proxy_visible: bool) -> bool {
    !(main_visible || proxy_visible)
}

/// A tray entry that can carry a glyph beside its label.
///
/// macOS draws a native icon next to the item. The Windows tray menu is text
/// only, so the same entry is a plain menu item there and a session's state stays
/// in its label.
#[cfg(target_os = "macos")]
type TrayEntry = IconMenuItem<tauri::Wry>;
#[cfg(not(target_os = "macos"))]
type TrayEntry = MenuItem<tauri::Wry>;

/// macOS names the quit accelerator with Command; other platforms use Control.
const QUIT_ACCELERATOR: &str = if cfg!(target_os = "macos") {
    "Cmd+Q"
} else {
    "Ctrl+Q"
};

/// The icon a fixed action entry carries, or nothing for a session entry, which
/// carries its connection state instead.
#[cfg(target_os = "macos")]
fn action_glyph(id: &str) -> Option<NativeIcon> {
    Some(match id {
        "history" => NativeIcon::Home,
        "check-updates" => NativeIcon::Refresh,
        "proxies" => NativeIcon::Network,
        "quit" => NativeIcon::StopProgress,
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
fn status_glyph(status: Option<&aissh_protocol::SessionStatus>) -> Option<NativeIcon> {
    use aissh_protocol::SessionStatus;
    Some(match status? {
        SessionStatus::Ready | SessionStatus::Idle => NativeIcon::StatusAvailable,
        SessionStatus::Connecting | SessionStatus::ExecRunning | SessionStatus::PtyOpen => {
            NativeIcon::StatusPartiallyAvailable
        }
        SessionStatus::Disconnected
        | SessionStatus::Interrupted
        | SessionStatus::Closed
        | SessionStatus::Failed => NativeIcon::StatusUnavailable,
    })
}

fn tray_entry(
    app: &tauri::AppHandle,
    id: &str,
    text: &str,
    accelerator: Option<&str>,
    status: Option<&aissh_protocol::SessionStatus>,
) -> AnyResult<TrayEntry> {
    #[cfg(target_os = "macos")]
    {
        Ok(IconMenuItem::with_id_and_native_icon(
            app,
            id,
            text,
            true,
            action_glyph(id).or_else(|| status_glyph(status)),
            accelerator,
        )?)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = status;
        Ok(MenuItem::with_id(app, id, text, true, accelerator)?)
    }
}

/// Updates the glyph on an existing entry. Only macOS renders one.
fn set_tray_status(entry: &TrayEntry, status: Option<&aissh_protocol::SessionStatus>) {
    #[cfg(target_os = "macos")]
    {
        let _ = entry.set_native_icon(status_glyph(status));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (entry, status);
    }
}

fn tray_action_menu(app: &tauri::AppHandle) -> AnyResult<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    let show = tray_entry(app, "history", "Open AI SSH", None, None)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let check_updates = tray_entry(app, "check-updates", "Check for Updates…", None, None)?;
    let proxies = tray_entry(app, "proxies", "Proxies…", None, None)?;
    let quit = tray_entry(app, "quit", "Quit AI SSH", Some(QUIT_ACCELERATOR), None)?;
    menu.append(&show)?;
    menu.append(&separator)?;
    menu.append(&check_updates)?;
    menu.append(&proxies)?;
    menu.append(&quit)?;
    Ok(menu)
}

/// Shows the tray menu as a drop-down from the point that was right-clicked.
///
/// tray-icon shows the menu itself with its bottom edge on the cursor, so it
/// opens upward from the click. That is turned off and the menu is popped up
/// here with its top-left corner on the click instead. Windows keeps the menu
/// on screen, so it still opens upward where the click is too close to the
/// bottom of the screen.
#[cfg(windows)]
fn popup_tray_menu(
    app: &tauri::AppHandle,
    menu: &Menu<tauri::Wry>,
    position: tauri::PhysicalPosition<f64>,
) -> AnyResult<()> {
    let window = app
        .get_webview_window("main")
        .context("the main window is missing")?
        .as_ref()
        .window();
    // The tray reports the click in screen pixels; `popup_at` measures from
    // the client area of the window it is shown for.
    let origin = window.inner_position()?;
    let click = tauri::PhysicalPosition::new(
        position.x.round() - f64::from(origin.x),
        position.y.round() - f64::from(origin.y),
    );
    tracing::debug!(?click, ?origin, "showing the tray menu");
    let hwnd = window.hwnd();
    tauri::menu::ContextMenu::popup_at(menu, window, click)?;
    // The menu was shown in the name of the main window. tray-icon posts this
    // message after its own popup so the window can take the foreground again
    // later; muda does not, so it is posted here.
    if let Ok(hwnd) = hwnd {
        let posted = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd.0 as _,
                windows_sys::Win32::UI::WindowsAndMessaging::WM_NULL,
                0,
                0,
            )
        };
        if posted == 0 {
            warn!("cannot post WM_NULL after the tray menu");
        }
    }
    Ok(())
}

fn initialize_ui(app: &tauri::AppHandle, paths: &Paths, created_config: bool) -> AnyResult<()> {
    let menu = tray_action_menu(app)?;
    let mut tray = TrayIconBuilder::with_id("aissh-tray")
        .tooltip("AI SSH - host verification disabled")
        // A single left click does nothing; a double click opens the window.
        .show_menu_on_left_click(false)
        .menu(&menu);
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    #[cfg(windows)]
    let popup_menu = menu.clone();
    tray.on_menu_event(|app, event| {
        let id = event.id().as_ref();
        if let Some(session_id) = id.strip_prefix("session:") {
            let _ = show_session_in_main(app, session_id);
        } else if id == "history" {
            let _ = show_main_window(app);
        } else if id == "check-updates" {
            updates::spawn_manual_check(app.clone());
        } else if id == "proxies" {
            let _ = show_proxy_window(app);
        } else if id == "quit" {
            app.exit(0)
        }
    })
    .on_tray_icon_event(move |tray, event| match event {
        // Windows reports the second click of a double click itself.
        TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        } => {
            let _ = show_main_window(tray.app_handle());
        }
        // macOS reports the two clicks separately. A click of another button
        // in between ends the pair.
        #[cfg(not(windows))]
        TrayIconEvent::Click {
            button,
            button_state,
            ..
        } => {
            if button != MouseButton::Left {
                double_click::other_click();
            } else if button_state == MouseButtonState::Up && double_click::left_click() {
                let _ = show_main_window(tray.app_handle());
            }
        }
        #[cfg(windows)]
        TrayIconEvent::Click {
            button: MouseButton::Right,
            button_state: MouseButtonState::Up,
            position,
            ..
        } => {
            if let Err(error) = popup_tray_menu(tray.app_handle(), &popup_menu, position) {
                error!(
                    error = %aissh_logging::redact_text(&error.to_string()),
                    "cannot show the tray menu"
                );
            }
        }
        _ => {}
    })
    .build(app)?;
    // tray-icon would pop the menu up itself on right click, with its bottom
    // edge on the cursor so that it opens upward. It is shown from the click
    // handler instead.
    #[cfg(windows)]
    app.tray_by_id("aissh-tray")
        .context("the tray icon is missing")?
        .with_inner_tray_icon(|inner| inner.set_show_menu_on_right_click(false))?;

    let handle = app.clone();
    let live_menu = menu.clone();
    tauri::async_runtime::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        let mut displayed_ids = Vec::<String>::new();
        let mut session_items = HashMap::<String, TrayEntry>::new();
        loop {
            ticker.tick().await;
            let Some(state) = handle.try_state::<AppState>() else {
                continue;
            };
            let Ok(ResponseData::Sessions(sessions)) = state
                .call(Request::SessionsList {
                    include_history: false,
                })
                .await
            else {
                continue;
            };
            let active: Vec<_> = sessions
                .iter()
                .filter(|session| {
                    !matches!(
                        session.status,
                        aissh_protocol::SessionStatus::Closed
                            | aissh_protocol::SessionStatus::Failed
                            | aissh_protocol::SessionStatus::Interrupted
                            | aissh_protocol::SessionStatus::Disconnected
                    )
                })
                .collect();
            let active_ids: Vec<_> = active.iter().map(|session| session.id.clone()).collect();

            if active_ids != displayed_ids {
                for item in session_items.values() {
                    let _ = live_menu.remove(item);
                }
                session_items.clear();
                for (index, session) in active.iter().enumerate() {
                    let Ok(item) = tray_entry(
                        &handle,
                        &format!("session:{}", session.id),
                        &session.target_name,
                        None,
                        Some(&session.status),
                    ) else {
                        continue;
                    };
                    if live_menu.insert(&item, index).is_ok() {
                        session_items.insert(session.id.clone(), item);
                    }
                }
                displayed_ids = active_ids;
            }

            for session in active {
                let elapsed = (chrono::Utc::now() - session.created_at)
                    .num_seconds()
                    .max(0);
                let command = session.current_command.as_deref().unwrap_or("Ready");
                let title = format!(
                    "{} - {} - {}s [{:?}]",
                    session.target_name, command, elapsed, session.status
                );
                if let Some(item) = session_items.get(&session.id) {
                    let _ = item.set_text(title);
                    set_tray_status(item, Some(&session.status));
                }
            }
        }
    });

    let has_no_targets = Config::load(paths)
        .map(|config| config.targets.is_empty())
        .unwrap_or(false);
    if created_config || has_no_targets {
        show_main_window(app)?;
    }
    // Spawned from here because this runs once per launch on every path, after
    // the daemon question has been settled, and the check itself is delayed.
    updates::spawn_startup_check(app.clone());
    Ok(())
}

fn finish_startup(app: tauri::AppHandle, paths: Paths, created_config: bool) {
    let ui_handle = app.clone();
    let error_handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        if let Err(error) = initialize_ui(&ui_handle, &paths, created_config) {
            show_startup_error(error_handle, format!("无法创建 Menubar：\n{error}"));
        }
    }) {
        show_startup_error(app, format!("无法进入应用主线程：\n{error}"));
    }
}

fn request_daemon_start(
    app: tauri::AppHandle,
    paths: Paths,
    created_config: bool,
    daemon: PathBuf,
) {
    let decision_handle = app.clone();
    app.dialog()
        .message("AI SSH 后台服务尚未运行。是否授权启动本地 aisshd 服务？")
        .title("启动 AI SSH 后台服务")
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "启动".into(),
            "退出".into(),
        ))
        .show(move |approved| {
            let exit_handle = decision_handle.clone();
            dispatch_daemon_prompt(
                approved,
                move || {
                    let startup_handle = decision_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        if !daemon_ready(&paths).await {
                            if let Err(error) = start_daemon(&paths, &daemon) {
                                show_startup_error(
                                    startup_handle,
                                    format!("后台服务启动失败：\n{error}"),
                                );
                                return;
                            }
                            if !wait_for_daemon(&paths).await {
                                show_startup_error(
                                    startup_handle,
                                    format!(
                                        "后台服务未能在 5 秒内就绪。\n日志：{}",
                                        paths.data.join("aisshd.stderr.log").display()
                                    ),
                                );
                                return;
                            }
                        }
                        finish_startup(startup_handle, paths, created_config);
                    });
                },
                move || {
                    exit_handle.exit(0);
                },
            );
        });
}

fn main() {
    // Held for the whole process lifetime so the background log writer stays
    // alive until the app exits.
    let _logging_guard = aissh_logging::init("desktop", cfg!(debug_assertions), LOG_RETENTION_DAYS);
    info!(
        version = env!("CARGO_PKG_VERSION"),
        pid = std::process::id(),
        "ai-ssh-desktop started"
    );
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                // `hide` only flips Tauri's cached visibility flag. A window
                // made visible outside Tauri — by a diagnostic tool, for
                // example — can therefore stay on screen, so force the native
                // state as well and make the close button always hide it.
                #[cfg(windows)]
                if let Ok(hwnd) = window.hwnd() {
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                            hwnd.0 as _,
                            windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE,
                        );
                    }
                }
                #[cfg(target_os = "macos")]
                if matches!(window.label(), "main" | PROXY_WINDOW) {
                    let app = window.app_handle();
                    let visible = |label: &str| {
                        app.get_webview_window(label)
                            .is_some_and(|window| window.is_visible().unwrap_or(true))
                    };
                    // Whichever window closes last must not leave a Dock icon
                    // behind with nothing to show for it, and a window that is
                    // still open must not lose its menu bar either.
                    if leave_regular_policy(visible("main"), visible(PROXY_WINDOW)) {
                        let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                    }
                }
            }
        })
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let paths = Paths::discover()?;
            let created_config = match Config::ensure_exists(&paths) {
                Ok(created) => created,
                Err(error) => {
                    show_startup_error(
                        app.handle().clone(),
                        format!("无法创建配置文件：\n{error}"),
                    );
                    return Ok(());
                }
            };
            let config = match Config::load(&paths) {
                Ok(config) => config,
                Err(error) => {
                    show_startup_error(
                        app.handle().clone(),
                        format!("无法读取配置文件：\n{error}"),
                    );
                    return Ok(());
                }
            };
            if let Err(error) = set_autostart(app.handle(), config.launch_at_login) {
                show_startup_error(
                    app.handle().clone(),
                    format!("无法更新开机启动设置：\n{error}"),
                );
                return Ok(());
            }
            let daemon = match resolve_helpers(app, &paths) {
                Ok(daemon) => daemon,
                Err(error) => {
                    show_startup_error(
                        app.handle().clone(),
                        format!("无法准备后台组件：\n{error}"),
                    );
                    return Ok(());
                }
            };

            if !tauri::async_runtime::block_on(daemon_ready(&paths)) {
                request_daemon_start(app.handle().clone(), paths, created_config, daemon);
                return Ok(());
            }
            if let Err(error) = initialize_ui(app.handle(), &paths, created_config) {
                show_startup_error(app.handle().clone(), format!("无法初始化界面：\n{error}"));
            }
            Ok(())
        })
        .manage(AppState {
            paths: Paths::discover().expect("home directory"),
            request_id: AtomicU64::new(1),
            exit_in_progress: AtomicBool::new(false),
        })
        .invoke_handler(tauri::generate_handler![
            targets,
            test_target,
            sessions,
            session_status,
            session_events,
            session_create,
            session_close,
            shell_open,
            shell_write,
            shell_resize,
            reload_config,
            config_get,
            config_save,
            retention_days,
            set_retention_days,
            open_config,
            open_keys,
            mcp_helper_path,
            update_proxy_get,
            update_proxy_set,
            close_proxy_window,
            log_frontend_error
        ])
        .build(tauri::generate_context!())
        .expect("error while building AI SSH");

    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            let state = app.state::<AppState>();
            let stop_daemon = Config::load(&state.paths)
                .map(|config| config.quit_daemon_on_app_exit)
                .unwrap_or(false);
            if stop_daemon
                && state
                    .exit_in_progress
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                api.prevent_exit();
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(state) = handle.try_state::<AppState>() {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            state.call(Request::DaemonShutdown),
                        )
                        .await;
                    }
                    handle.exit(0);
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a macOS build stages more than one helper, so only there can the
    /// ordering between them be observed.
    #[cfg(target_os = "macos")]
    #[test]
    fn helper_lookup_prefers_the_native_architecture() {
        let candidates = helper_candidates("aisshd");
        let native = runtime_arches()[0];
        let foreign = runtime_arches()[1];

        assert_eq!(
            candidates[0],
            format!("aisshd-{}", env!("TAURI_ENV_TARGET_TRIPLE")),
            "a single-architecture build stages exactly the compiled triple"
        );
        assert!(
            candidates.contains(&"aisshd-universal-apple-darwin".to_string()),
            "a lipo'd helper must still be found: {candidates:?}"
        );

        let native_candidate = format!("aisshd-{native}-apple-darwin");
        let foreign_candidate = format!("aisshd-{foreign}-apple-darwin");
        let native_index = candidates.iter().position(|item| item == &native_candidate);
        let foreign_index = candidates
            .iter()
            .position(|item| item == &foreign_candidate);
        assert!(
            native_index < foreign_index,
            "a universal app carrying both helpers must pick the one matching this process: {candidates:?}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn helper_candidates_never_repeat_a_name() {
        for name in ["aisshd", "aissh-mcp"] {
            let candidates = helper_candidates(name);
            let mut unique = candidates.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(
                unique.len(),
                candidates.len(),
                "duplicate candidates waste lookups: {candidates:?}"
            );
            assert!(
                candidates.iter().all(|item| item.starts_with(name)),
                "candidates must stay scoped to one helper: {candidates:?}"
            );
        }
    }

    #[test]
    fn daemon_prompt_only_starts_after_approval() {
        assert_eq!(daemon_prompt_action(true), DaemonPromptAction::Start);
        assert_eq!(daemon_prompt_action(false), DaemonPromptAction::Exit);
    }

    #[test]
    fn denied_daemon_prompt_dispatches_exit_only() {
        let started = std::cell::Cell::new(false);
        let exited = std::cell::Cell::new(false);
        dispatch_daemon_prompt(false, || started.set(true), || exited.set(true));
        assert!(!started.get());
        assert!(exited.get());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn session_statuses_map_to_native_menu_icons() {
        use aissh_protocol::SessionStatus;
        assert_eq!(
            status_glyph(Some(&SessionStatus::Ready)),
            Some(NativeIcon::StatusAvailable)
        );
        assert_eq!(
            status_glyph(Some(&SessionStatus::ExecRunning)),
            Some(NativeIcon::StatusPartiallyAvailable)
        );
        assert_eq!(
            status_glyph(Some(&SessionStatus::Failed)),
            Some(NativeIcon::StatusUnavailable)
        );
    }

    /// Windows runs a program by name only when it carries the extension it
    /// resolves executables by, and the installer puts it at the install root.
    #[cfg(windows)]
    #[test]
    fn helpers_are_installed_under_a_name_windows_resolves() {
        for name in ["aisshd", "aissh-mcp"] {
            assert_eq!(installed_helper_name(name), format!("{name}.exe"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn helpers_are_installed_without_an_extension() {
        assert_eq!(installed_helper_name("aisshd"), "aisshd");
        assert_eq!(installed_helper_name("aissh-mcp"), "aissh-mcp");
    }

    /// The main window and the proxy window share one activation policy, so
    /// the app only goes back to the menu bar once both are hidden.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_menu_bar_policy_returns_only_when_every_window_is_hidden() {
        assert!(!leave_regular_policy(true, true));
        assert!(!leave_regular_policy(true, false));
        assert!(!leave_regular_policy(false, true));
        assert!(leave_regular_policy(false, false));
    }
}
