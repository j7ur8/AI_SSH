//! The proxy "Check for Updates" goes through.
//!
//! This is deliberately not part of `config.toml`: that file is shared with
//! `aisshd` and `aissh-mcp`, which reject unknown fields, so a desktop-only
//! setting there would break an older daemon that is still running after an
//! app update. The setting lives in its own file under the same profile root
//! and gets the same owner-only protection, because a proxy URL can carry a
//! password in plain text.
//!
//! No file means no proxy. The updater is then put into explicit `no_proxy`
//! mode rather than left on reqwest's default, so "empty" always means a
//! direct connection regardless of system proxy settings or environment.

use aissh_config::{Paths, permissions};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::PathBuf};
use tauri::Url;

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("proxy I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid proxy setting: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("cannot serialize proxy setting: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("invalid proxy address: {0}")]
    InvalidAddress(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    Http,
    Https,
    Socks5,
}

impl Scheme {
    fn as_str(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
            Scheme::Socks5 => "socks5",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateProxy {
    pub scheme: Scheme,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

impl UpdateProxy {
    /// The proxy as the URL reqwest expects. Credentials are assembled through
    /// `Url` so characters such as `@` or `:` in a password are percent-encoded
    /// instead of being read as separators.
    pub fn to_url(&self) -> Result<Url, ProxyError> {
        let host = self.host.trim();
        if host.is_empty() {
            return Err(ProxyError::InvalidAddress("host is empty".into()));
        }
        if host.contains("://") {
            return Err(ProxyError::InvalidAddress(
                "host must not include the scheme".into(),
            ));
        }
        if self.port == 0 {
            return Err(ProxyError::InvalidAddress("port must be 1-65535".into()));
        }
        let mut url = Url::parse(&format!(
            "{}://{}:{}",
            self.scheme.as_str(),
            host,
            self.port
        ))
        .map_err(|error| ProxyError::InvalidAddress(error.to_string()))?;
        if let Some(username) = self.username.as_deref().filter(|value| !value.is_empty()) {
            let _ = url.set_username(username);
            let password = self.password.as_deref().unwrap_or("");
            let _ = url.set_password(Some(password));
        }
        Ok(url)
    }
}

fn file_path(paths: &Paths) -> PathBuf {
    paths.root.join("update-proxy.toml")
}

/// `Ok(None)` when no proxy is configured. A file that exists but cannot be
/// read is an error, so a corrupted setting is surfaced instead of silently
/// falling back to a direct connection the user never asked for.
pub fn load(paths: &Paths) -> Result<Option<UpdateProxy>, ProxyError> {
    let path = file_path(paths);
    if !path.exists() {
        return Ok(None);
    }
    let proxy: UpdateProxy = toml::from_str(&fs::read_to_string(&path)?)?;
    proxy.to_url()?;
    Ok(Some(proxy))
}

/// Writes the setting, or removes the file when `proxy` is `None`.
pub fn save(paths: &Paths, proxy: Option<&UpdateProxy>) -> Result<(), ProxyError> {
    let path = file_path(paths);
    let Some(proxy) = proxy else {
        if path.exists() {
            fs::remove_file(&path)?;
        }
        return Ok(());
    };
    proxy.to_url()?;
    let temp = paths.root.join("update-proxy.toml.tmp");
    // The restriction is applied before the credentials are written, so the
    // plaintext never exists in a file another account could open.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&temp)?;
    permissions::restrict(&temp, 0o600)?;
    file.write_all(toml::to_string_pretty(proxy)?.as_bytes())?;
    file.sync_all()?;
    fs::rename(temp, &path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy(scheme: Scheme, host: &str, port: u16) -> UpdateProxy {
        UpdateProxy {
            scheme,
            host: host.into(),
            port,
            username: None,
            password: None,
        }
    }

    #[test]
    fn a_proxy_without_credentials_is_a_plain_url() {
        let url = proxy(Scheme::Http, "127.0.0.1", 7890).to_url().unwrap();
        assert_eq!(url.as_str(), "http://127.0.0.1:7890/");
        // `socks5` is not a special scheme, so `Url` leaves off the path slash
        // it would add for `http`. reqwest reads only the socket address.
        let url = proxy(Scheme::Socks5, "127.0.0.1", 1080).to_url().unwrap();
        assert_eq!(url.as_str(), "socks5://127.0.0.1:1080");
    }

    #[test]
    fn credentials_are_placed_in_the_userinfo() {
        let url = UpdateProxy {
            username: Some("alice".into()),
            password: Some("s3cret".into()),
            ..proxy(Scheme::Https, "proxy.example.com", 3128)
        }
        .to_url()
        .unwrap();
        assert_eq!(url.as_str(), "https://alice:s3cret@proxy.example.com:3128/");
    }

    #[test]
    fn a_password_with_separator_characters_is_percent_encoded() {
        let url = UpdateProxy {
            username: Some("alice".into()),
            password: Some("p@ss:word/1".into()),
            ..proxy(Scheme::Http, "proxy.example.com", 8080)
        }
        .to_url()
        .unwrap();
        // The raw separators never appear unescaped, so they cannot be read as
        // the end of the userinfo or a change of host. `Url` keeps the encoded
        // form; reqwest decodes it before the proxy handshake.
        let text = url.as_str();
        assert!(text.starts_with("http://alice:p%40ss%3Aword%2F1@proxy.example.com:8080"));
        assert!(!text.contains(":word/1@"));
        assert!(!text.contains("p@ss"));
    }

    #[test]
    fn an_empty_username_drops_the_credentials() {
        let url = UpdateProxy {
            username: Some(String::new()),
            password: Some("ignored".into()),
            ..proxy(Scheme::Http, "proxy.example.com", 8080)
        }
        .to_url()
        .unwrap();
        assert_eq!(url.as_str(), "http://proxy.example.com:8080/");
    }

    #[test]
    fn an_invalid_address_is_rejected_before_it_reaches_the_updater() {
        assert!(proxy(Scheme::Http, "", 8080).to_url().is_err());
        assert!(
            proxy(Scheme::Http, "http://proxy.example.com", 8080)
                .to_url()
                .is_err()
        );
        assert!(
            proxy(Scheme::Http, "proxy.example.com", 0)
                .to_url()
                .is_err()
        );
    }

    #[test]
    fn no_file_means_no_proxy_and_saving_none_removes_it() {
        let root = std::env::temp_dir().join(format!("aissh-proxy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::under(root);
        paths.ensure().unwrap();

        assert_eq!(load(&paths).unwrap(), None);
        save(&paths, Some(&proxy(Scheme::Socks5, "127.0.0.1", 1080))).unwrap();
        assert_eq!(
            load(&paths).unwrap(),
            Some(proxy(Scheme::Socks5, "127.0.0.1", 1080))
        );
        save(&paths, None).unwrap();
        assert_eq!(load(&paths).unwrap(), None);
        assert!(!file_path(&paths).exists());

        fs::remove_dir_all(paths.root).unwrap();
    }

    #[test]
    fn a_corrupted_file_is_an_error_rather_than_a_silent_direct_connection() {
        let root = std::env::temp_dir().join(format!("aissh-proxy-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::under(root);
        paths.ensure().unwrap();
        fs::write(file_path(&paths), "this is not = toml").unwrap();

        assert!(matches!(load(&paths), Err(ProxyError::Parse(_))));

        fs::remove_dir_all(paths.root).unwrap();
    }

    #[test]
    fn the_saved_file_is_readable_only_by_its_owner() {
        let root = std::env::temp_dir().join(format!("aissh-proxy-mode-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::under(root);
        paths.ensure().unwrap();

        let guarded = UpdateProxy {
            username: Some("alice".into()),
            password: Some("s3cret".into()),
            ..proxy(Scheme::Http, "proxy.example.com", 8080)
        };
        save(&paths, Some(&guarded)).unwrap();
        permissions::check(&file_path(&paths), 0o600).unwrap();
        assert_eq!(load(&paths).unwrap(), Some(guarded));

        fs::remove_dir_all(paths.root).unwrap();
    }
}
