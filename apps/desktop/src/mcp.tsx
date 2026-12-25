import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { logError } from "./logging";

// The JSON an MCP client is configured with, built around the path of the
// adapter the app installed on this machine. Read-only: the text is selectable
// for copying, and there is no further interaction.
export function McpView() {
  const [path, setPath] = useState<string | null>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    let cancelled = false;
    invoke<string>("mcp_helper_path").then(
      (value) => {
        if (cancelled) return;
        setPath(value);
        setError("");
      },
      (cause) => {
        if (cancelled) return;
        logError("McpView.load", cause, { operation: "mcp_helper_path" });
        setError(String(cause));
      },
    );
    return () => {
      cancelled = true;
    };
  }, []);

  const json = path
    ? JSON.stringify({ mcpServers: { "ai-ssh": { command: path } } }, null, 2)
    : null;

  return (
    <section className="mcp-view">
      {error ? (
        <div className="mcp-error">{error}</div>
      ) : json ? (
        <>
          <p className="mcp-hint">
            Configure your MCP client with this JSON to use AI SSH sessions:
          </p>
          <pre className="mcp-json">
            <code>{json}</code>
          </pre>
        </>
      ) : (
        <div className="loading">Loading MCP configuration...</div>
      )}
    </section>
  );
}
