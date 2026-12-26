//! Automatic update checks.
//!
//! The updater downloads a release manifest from the endpoint in
//! `tauri.conf.json` and only accepts the archive it names if a minisign
//! signature over that archive matches the public key in the same config. Apple
//! code signing is a separate concern and is not required for this path, so an
//! unsigned build can still update itself as long as the signing key pair is the
//! one this repository publishes.
//!
//! The check is automatic; installing is not. Restarting under someone is worse
//! than being one version behind.

use std::time::Duration;
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::{Error as UpdateError, Update, UpdaterExt};
use tokio::sync::oneshot;
use tracing::{error, info};

use crate::proxy;

/// Delay before the automatic check, so a cold start is not competing with a
/// network request and the menu bar appears immediately.
const STARTUP_DELAY: Duration = Duration::from_secs(8);

/// Which path asked for the check, which decides how the outcome is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// The automatic check at launch.
    Startup,
    /// An explicit request from the menu bar.
    Manual,
}

/// Starts the automatic check. Returns immediately.
pub fn spawn_startup_check(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        check(app, Origin::Startup).await;
    });
}

/// Runs a check because the user asked for one.
pub fn spawn_manual_check(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        check(app, Origin::Manual).await;
    });
}

/// Whether an outcome other than "an update is available" should be shown to the
/// user.
///
/// An automatic check stays quiet about being up to date and about failing,
/// otherwise every offline launch would open an error dialog nobody asked for.
/// Both are written to the log instead. An update being available is handled
/// before this point and always prompts.
fn should_report(origin: Origin) -> bool {
    match origin {
        Origin::Startup => false,
        Origin::Manual => true,
    }
}

async fn check(app: AppHandle, origin: Origin) {
    let updater = match build_updater(&app) {
        Ok(updater) => updater,
        Err(error) => {
            report(&app, origin, format!("无法初始化更新检查：{error}"), true);
            return;
        }
    };

    match updater.check().await {
        Ok(Some(update)) => confirm(app, update).await,
        Ok(None) => report(
            &app,
            origin,
            format!("已是最新版本（{}）。", app.package_info().version),
            false,
        ),
        Err(error) => report(&app, origin, format!("检查更新失败：{error}"), true),
    }
}

/// The updater as the user configured it: through the saved proxy, or with
/// every proxy disabled when none is saved.
///
/// `no_proxy` is set explicitly in the second case rather than left at the
/// plugin default, which follows the system proxy and the environment. An
/// empty setting therefore always means a direct connection. A broken setting
/// is reported as-is, so the user sees which address was rejected.
fn build_updater(app: &AppHandle) -> anyhow::Result<tauri_plugin_updater::Updater> {
    let builder = app.updater_builder();
    let builder = match proxy::load(&app.state::<crate::AppState>().paths)? {
        Some(proxy) => builder.proxy(proxy.to_url()?),
        None => builder.no_proxy(),
    };
    Ok(builder.build()?)
}

/// Asks before downloading anything.
///
/// The decision arrives over a channel rather than being handled in the dialog
/// callback, so the `Update` stays owned by this task instead of crossing a
/// thread boundary. Re-checking after the prompt would also reopen the window
/// where the announced version changes between the question and the install.
async fn confirm(app: AppHandle, update: Update) {
    let version = update.version.clone();
    let current = update.current_version.clone();
    let notes = update
        .body
        .as_deref()
        .map(str::trim)
        .filter(|notes| !notes.is_empty())
        .map(|notes| format!("\n\n更新说明：\n{notes}"))
        .unwrap_or_default();

    let (sender, receiver) = oneshot::channel();
    app.dialog()
        .message(format!(
            "AI SSH {version} 已发布，当前版本为 {current}。\n\n现在下载并安装吗？安装完成后应用会重新启动。后台服务 aisshd 是独立进程，正在进行的 SSH 会话不会中断。{notes}"
        ))
        .title("发现新版本")
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "安装".into(),
            "稍后".into(),
        ))
        .show(move |approved| {
            let _ = sender.send(approved);
        });

    if receiver.await.unwrap_or(false) {
        install(app, update, version).await;
    }
}

async fn install(app: AppHandle, update: Update, version: String) {
    // The app has no window open at this point, so there is nowhere to draw
    // progress; the confirmation dialog below is the only feedback.
    //
    // Download and install are separate steps so a failure names the step it
    // happened in. On Windows `install` launches the NSIS installer and exits
    // the process itself, so the success arm below only runs on macOS.
    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => bytes,
        Err(error) => {
            report_failure(&app, "download", &version, &error);
            return;
        }
    };
    match update.install(&bytes) {
        // `restart` replaces this process, which is what applies the new bundle.
        Ok(()) => app.restart(),
        Err(error) => report_failure(&app, "install", &version, &error),
    }
}

/// Logs a failed install step with its phase and a stable classification, and
/// tells the user without exposing the raw error chain.
fn report_failure(app: &AppHandle, phase: &'static str, version: &str, error: &UpdateError) {
    let category = update_error_category(error);
    let message = format!("更新 {version} 安装失败：{error}");
    error!(
        origin = "manual",
        phase,
        version,
        category,
        error = %aissh_logging::sanitize_error_text(&message),
        "update check or install failed"
    );
    app.dialog()
        .message(message)
        .title("检查更新失败")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::Ok)
        .show(|_| {});
}

/// A stable label for an updater error, without the request URL or response
/// body that a full debug rendering could carry.
fn update_error_category(error: &UpdateError) -> &'static str {
    match error {
        UpdateError::Reqwest(_) => "network",
        UpdateError::Network(_) => "http_status",
        UpdateError::Io(_) => "io",
        UpdateError::Serialization(_) | UpdateError::ReleaseNotFound => "release_manifest",
        UpdateError::Minisign(_) | UpdateError::Base64(_) | UpdateError::SignatureUtf8(_) => {
            "signature"
        }
        UpdateError::BinaryNotFoundInArchive => "archive",
        UpdateError::TempDirNotFound | UpdateError::TempDirNotOnSameMountPoint => "temp_dir",
        UpdateError::Semver(_) | UpdateError::UrlParse(_) => "configuration",
        _ => "other",
    }
}

/// Writes the outcome to the log, and to a dialog only when the user asked.
fn report(app: &AppHandle, origin: Origin, message: String, failed: bool) {
    if failed {
        error!(
            origin = match origin {
                Origin::Startup => "startup",
                Origin::Manual => "manual",
            },
            error = %aissh_logging::redact_text(&message),
            "update check or install failed"
        );
    } else {
        info!(
            origin = match origin {
                Origin::Startup => "startup",
                Origin::Manual => "manual",
            },
            "{message}"
        );
    }
    if !should_report(origin) {
        return;
    }
    app.dialog()
        .message(message)
        .title(if failed {
            "检查更新失败"
        } else {
            "检查更新"
        })
        .kind(if failed {
            MessageDialogKind::Error
        } else {
            MessageDialogKind::Info
        })
        .buttons(MessageDialogButtons::Ok)
        .show(|_| {});
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_checks_never_interrupt() {
        assert!(
            !should_report(Origin::Startup),
            "an automatic check must not open a dialog for an up-to-date result or a failure"
        );
    }

    #[test]
    fn requested_checks_always_answer() {
        assert!(
            should_report(Origin::Manual),
            "a check the user asked for has to report what happened"
        );
    }

    #[test]
    fn error_categories_tell_network_failures_from_local_ones() {
        assert_eq!(
            update_error_category(&UpdateError::Network("Download request failed".into())),
            "http_status"
        );
        assert_eq!(
            update_error_category(&UpdateError::ReleaseNotFound),
            "release_manifest"
        );
        assert_eq!(
            update_error_category(&UpdateError::TempDirNotFound),
            "temp_dir"
        );
    }
}
