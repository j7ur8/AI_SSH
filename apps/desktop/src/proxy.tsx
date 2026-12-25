import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AlertCircle } from "lucide-react";
import { logError } from "./logging";

type Scheme = "http" | "https" | "socks5";

type UpdateProxy = {
  scheme: Scheme;
  host: string;
  port: number;
  username?: string;
  password?: string;
};

const SCHEMES: Scheme[] = ["http", "https", "socks5"];

/**
 * Reads `host:port` or `user:pass@host:port`. The scheme comes from the
 * selector, so a value that repeats it is a mistake worth naming rather than
 * silently stripping.
 */
export function parseProxyValue(value: string, scheme: Scheme): UpdateProxy {
  const text = value.trim();
  if (!text) throw new Error("Enter a proxy address, or leave it empty to connect directly.");
  if (text.includes("://")) throw new Error("Leave out the scheme; pick it on the left instead.");

  const at = text.lastIndexOf("@");
  const authority = at >= 0 ? text.slice(at + 1) : text;
  const userinfo = at >= 0 ? text.slice(0, at) : "";

  const colon = authority.lastIndexOf(":");
  if (colon <= 0 || colon === authority.length - 1) {
    throw new Error("Use host:port, for example 127.0.0.1:7890.");
  }
  const host = authority.slice(0, colon);
  const portText = authority.slice(colon + 1);
  if (!/^\d+$/.test(portText)) throw new Error(`Port must be a number, got "${portText}".`);
  const port = Number(portText);
  if (port < 1 || port > 65535) throw new Error("Port must be between 1 and 65535.");

  if (!userinfo) return { scheme, host, port };

  const split = userinfo.indexOf(":");
  const username = split < 0 ? userinfo : userinfo.slice(0, split);
  const password = split < 0 ? "" : userinfo.slice(split + 1);
  if (!username) throw new Error("A username is required before the password.");
  return { scheme, host, port, username, password };
}

/** The inverse of `parseProxyValue`, for showing the saved setting. */
export function formatProxyValue(proxy: UpdateProxy): string {
  const authority = `${proxy.host}:${proxy.port}`;
  if (proxy.username === undefined) return authority;
  return `${proxy.username}:${proxy.password ?? ""}@${authority}`;
}

export function ProxyWindow() {
  const [scheme, setScheme] = useState<Scheme>("http");
  const [value, setValue] = useState("");
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const [loaded, setLoaded] = useState(false);

  useEffect(() => {
    invoke<UpdateProxy | null>("update_proxy_get")
      .then((proxy) => {
        if (proxy) {
          setScheme(proxy.scheme);
          setValue(formatProxyValue(proxy));
        }
        setLoaded(true);
      })
      .catch((cause) => {
        logError("ProxyWindow.load", cause, { operation: "update_proxy_get" });
        setError(String(cause));
        setLoaded(true);
      });
  }, []);

  const submit = async () => {
    setSaving(true);
    setError("");
    try {
      const trimmed = value.trim();
      if (!trimmed) {
        await invoke("update_proxy_set", { proxy: null });
      } else {
        await invoke("update_proxy_set", { proxy: parseProxyValue(trimmed, scheme) });
      }
      await invoke("close_proxy_window");
    } catch (cause) {
      logError("ProxyWindow.submit", cause, { operation: "update_proxy_set" });
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  };

  return (
    <main className={`proxy-window ${loaded ? "" : "loading"}`}>
      <h2>Update Proxy</h2>
      <p className="proxy-hint">
        Used only by Check for Updates. Leave empty to connect directly.
      </p>
      <div className="proxy-row">
        <div className="segmented" role="radiogroup" aria-label="Proxy scheme">
          {SCHEMES.map((item) => (
            <button
              key={item}
              type="button"
              role="radio"
              aria-checked={scheme === item}
              className={scheme === item ? "active" : ""}
              onClick={() => setScheme(item)}
            >
              {item}
            </button>
          ))}
        </div>
        <input
          className="proxy-input"
          value={value}
          spellCheck={false}
          placeholder="user:pass@host:port"
          aria-label="Proxy address"
          onChange={(event) => setValue(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") void submit();
          }}
        />
      </div>
      {error && (
        <div className="proxy-error" role="alert">
          <AlertCircle size={14} />
          <span>{error}</span>
        </div>
      )}
      <div className="proxy-actions">
        <button type="button" className="primary" disabled={saving || !loaded} onClick={() => void submit()}>
          {saving ? "Saving…" : "Confirm"}
        </button>
      </div>
    </main>
  );
}
