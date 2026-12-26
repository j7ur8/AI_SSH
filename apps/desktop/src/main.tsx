import React, { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import {
  Activity,
  Eye,
  EyeOff,
  FolderKey,
  FolderOpen,
  History,
  KeyRound,
  Plug,
  Plus,
  RefreshCw,
  Save,
  Settings,
  ShieldAlert,
  TerminalSquare,
  Trash2,
} from "lucide-react";
import { CliView } from "./cli";
import { POLL_DEDUPE_WINDOW_MS, installGlobalErrorHandlers, logError, logResolved } from "./logging";
import { McpView } from "./mcp";
import { ProxyWindow } from "./proxy";
import { createTerminal } from "./terminal";
import type {
  AppConfig,
  Auth,
  CliTab,
  CommandStatus,
  ResponseData,
  Session,
  SessionCommand,
  SessionStatus,
  TargetConfig,
  TerminalEvent,
} from "./types";
import "@xterm/xterm/css/xterm.css";
import "./styles.css";

// Every window loads this bundle; the query string picks what it shows. The
// Tauri asset handler strips the query before resolving the file, so the same
// index.html serves both the main window and the small proxy window.
const windowKind = new URLSearchParams(window.location.search).get("window");
if (windowKind === "proxy") document.body.classList.add("proxy-body");

class ErrorBoundary extends React.Component<
  { children: React.ReactNode },
  { error: Error | null }
> {
  state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  componentDidCatch(error: Error, info: React.ErrorInfo) {
    logError("ErrorBoundary.render", error, { componentStack: info.componentStack });
  }

  render() {
    if (!this.state.error) return this.props.children;
    return (
      <main className="page">
        <div className="error-banner" role="alert">
          UI error: {this.state.error.message || this.state.error.name}
        </div>
        <button className="primary" onClick={() => window.location.reload()}>
          Reload window
        </button>
      </main>
    );
  }
}

function App() {
  if (windowKind === "proxy") return <ProxyWindow />;
  return <Dashboard />;
}

function Dashboard() {
  const [view, setView] = useState<"sessions" | "cli" | "configuration" | "mcp">("sessions");
  const [sessions, setSessions] = useState<Session[]>([]);
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [connectionError, setConnectionError] = useState("");
  const [busy, setBusy] = useState(false);
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  const [cliTabs, setCliTabs] = useState<CliTab[]>([]);
  const [cliSelectedTargetId, setCliSelectedTargetId] = useState<string | null>(null);
  const [cliActiveTabId, setCliActiveTabId] = useState<string | null>(null);
  // CLI shells recorded by the daemon only become tabs once, on the first
  // session list after launch; later polls just keep the list fresh.
  const seededCliSessions = useRef(false);
  const connectionErrorRef = useRef(false);

  const loadSessions = async () => {
    try {
      const value = await invoke<ResponseData>("sessions", { includeHistory: true });
      if (value.kind === "sessions") {
        setSessions(value.data);
        setSelectedSessionId((current) => current && value.data.some((item) => item.id === current)
          ? current
          : value.data[0]?.id ?? null);
        if (!seededCliSessions.current) {
          seededCliSessions.current = true;
          const live = value.data
            .filter((item) => item.client_name === "AI SSH CLI" && item.status === "pty_open")
            .sort((left, right) => (left.created_at < right.created_at ? -1 : 1));
          if (live.length) {
            const counts = new Map<string, number>();
            const reattached = live.map((item) => {
              const index = (counts.get(item.target_id) ?? 0) + 1;
              counts.set(item.target_id, index);
              return {
                id: item.id,
                targetId: item.target_id,
                label: index === 1 ? item.target_name : `${item.target_name} ${index}`,
              };
            });
            setCliTabs(reattached);
            setCliActiveTabId(reattached[0].id);
            setCliSelectedTargetId((current) => current ?? reattached[0].targetId);
          }
        }
        setConnectionError("");
        if (connectionErrorRef.current) {
          connectionErrorRef.current = false;
          logResolved("Dashboard.loadSessions", "sessions");
        }
      }
    } catch (cause) {
      connectionErrorRef.current = true;
      logError("Dashboard.loadSessions", cause, { operation: "sessions" }, "error", POLL_DEDUPE_WINDOW_MS);
      setConnectionError(String(cause));
    }
  };

  const loadConfig = async () => {
    try {
      const value = await invoke<AppConfig>("config_get");
      setConfig(value);
      setCliSelectedTargetId((current) => current ?? value.targets[0]?.id ?? null);
      setNotice("");
      if (value.targets.length === 0) setView("configuration");
    } catch (cause) {
      logError("Dashboard.loadConfig", cause, { operation: "config_get" });
      setError(String(cause));
    }
  };

  // The editor keeps a draft, so it must load the file afresh when the view is
  // opened; otherwise a target added by another instance or by hand is invisible
  // and Save would write the stale list back over it.
  useEffect(() => {
    if (view === "configuration") void loadConfig();
  }, [view]);

  useEffect(() => {
    void loadSessions();
    void loadConfig();
    const timer = window.setInterval(loadSessions, 2000);
    let unlisten: (() => void) | undefined;
    void listen<string>("select-session", (event) => {
      setView("sessions");
      setSelectedSessionId(event.payload);
      void loadSessions();
    }).then((stop) => { unlisten = stop; });
    return () => {
      window.clearInterval(timer);
      unlisten?.();
    };
  }, []);

  // A tab whose server was removed from the configuration has nothing left to
  // attach to, so it disappears with the target.
  useEffect(() => {
    if (!config) return;
    setCliTabs((current) => {
      const valid = current.filter((tab) => config.targets.some((item) => item.id === tab.targetId));
      return valid.length === current.length ? current : valid;
    });
  }, [config]);

  useEffect(() => {
    setCliActiveTabId((current) => (current && cliTabs.some((tab) => tab.id === current) ? current : null));
  }, [cliTabs]);

  const selectCliTarget = (targetId: string) => {
    setCliSelectedTargetId(targetId);
    setCliActiveTabId((current) => {
      const siblings = cliTabs.filter((tab) => tab.targetId === targetId);
      return siblings.some((tab) => tab.id === current) ? current : siblings[0]?.id ?? null;
    });
  };

  const openCliSession = async (target: TargetConfig) => {
    setBusy(true);
    try {
      const value = await invoke<ResponseData>("session_create", {
        targetId: target.id,
        purpose: "Interactive shell",
      });
      if (value.kind !== "session") throw new Error("unexpected daemon response");
      const index = cliTabs.filter((tab) => tab.targetId === target.id).length + 1;
      const tab: CliTab = {
        id: value.data.id,
        targetId: target.id,
        label: index === 1 ? target.name : `${target.name} ${index}`,
      };
      setCliTabs((current) => [...current, tab]);
      setCliSelectedTargetId(target.id);
      setCliActiveTabId(tab.id);
      setError("");
      await loadSessions();
    } catch (cause) {
      logError("Dashboard.openCliSession", cause, { operation: "session_create", targetId: target.id });
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  const closeCliTab = (tab: CliTab) => {
    const remaining = cliTabs.filter((item) => item.id !== tab.id);
    setCliTabs(remaining);
    if (cliActiveTabId === tab.id) {
      const sibling = remaining.find((item) => item.targetId === tab.targetId);
      setCliActiveTabId(sibling?.id ?? null);
    }
    void (async () => {
      try {
        await invoke("session_close", { sessionId: tab.id });
      } catch (cause) {
        // Best effort: the remote shell also dies once the connection drops.
        logError("Dashboard.closeCliTab", cause, { operation: "session_close" }, "warn");
      }
      await loadSessions();
    })();
  };

  const testTarget = async (targetId: string) => {
    setBusy(true);
    try {
      const result = await invoke<ResponseData>("test_target", { targetId });
      setError("");
      const name = result.kind === "session" ? result.data.target_name : targetId;
      setNotice(`Connection to ${name} succeeded.`);
      await loadSessions();
    } catch (cause) {
      logError("Dashboard.testTarget", cause, { operation: "test_target", targetId });
      setNotice("");
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <main className={`page page-${view}`}>
      <Header>
        <nav className="tabs" aria-label="Views">
          <button className={view === "sessions" ? "active" : ""} onClick={() => setView("sessions")}>
            <History size={16} /> Sessions
          </button>
          <button className={view === "cli" ? "active" : ""} onClick={() => setView("cli")}>
            <TerminalSquare size={16} /> CLI
          </button>
          <button
            className={view === "configuration" ? "active" : ""}
            onClick={() => setView("configuration")}
          >
            <Settings size={16} /> Configuration
          </button>
          <button className={view === "mcp" ? "active" : ""} onClick={() => setView("mcp")}>
            <Plug size={16} /> MCP
          </button>
        </nav>
      </Header>
      {(error || connectionError) && <div className="error-banner">{error || connectionError}</div>}
      {notice && <div className="notice-banner">{notice}</div>}
      {view === "sessions" ? (
        <SessionsView
          sessions={sessions}
          selectedSessionId={selectedSessionId}
          busy={busy}
          onSelect={setSelectedSessionId}
          onRefresh={loadSessions}
        />
      ) : view === "cli" ? (
        config ? (
          <CliView
            targets={config.targets}
            sessions={sessions}
            tabs={cliTabs}
            selectedTargetId={cliSelectedTargetId}
            activeTabId={cliActiveTabId}
            busy={busy}
            onSelectTarget={selectCliTarget}
            onSelectTab={setCliActiveTabId}
            onOpenSession={(target) => void openCliSession(target)}
            onCloseTab={closeCliTab}
            onRefresh={loadSessions}
            onError={(message) => {
              logError("CliView.onError", message, { operation: "cli" });
              setError(message);
            }}
          />
        ) : (
          <div className="loading">Loading configuration...</div>
        )
      ) : view === "mcp" ? (
        <McpView />
      ) : config ? (
        <ConfigEditor
          initial={config}
          busy={busy}
          onSaved={(saved) => {
            setConfig(saved);
            setError("");
            setNotice("");
          }}
          onError={(message) => {
            logError("ConfigEditor.onError", message, { operation: "configuration" });
            setError(message);
            setNotice("");
          }}
          onReload={loadConfig}
          onTest={testTarget}
        />
      ) : (
        <div className="loading">Loading configuration...</div>
      )}
    </main>
  );
}

function SessionsView({
  sessions,
  selectedSessionId,
  busy,
  onSelect,
  onRefresh,
}: {
  sessions: Session[];
  selectedSessionId: string | null;
  busy: boolean;
  onSelect: (sessionId: string) => void;
  onRefresh: () => Promise<void>;
}) {
  const selected = sessions.find((item) => item.id === selectedSessionId) ?? null;
  return (
    <section className="sessions-workspace">
      <aside className="sessions-pane">
        <div className="sessions-pane-header">
          <div>
            <h2>Sessions</h2>
            <span>{sessions.length} recorded</span>
          </div>
          <button className="icon" title="Refresh sessions" onClick={() => void onRefresh()}>
            <RefreshCw size={17} />
          </button>
        </div>
        <div className="session-list-scroll">
          {sessions.map((item) => (
            <button
              key={item.id}
              className={`session-row ${item.id === selectedSessionId ? "active" : ""}`}
              aria-pressed={item.id === selectedSessionId}
              onClick={() => onSelect(item.id)}
            >
              <span className="session-row-heading">
                <strong>{item.target_name}</strong>
                <Status value={item.status} />
              </span>
              <code>{item.current_command || item.purpose || "No command"}</code>
              <span className="session-row-meta">
                <span>{item.client_name}</span>
                <time>{new Date(item.created_at).toLocaleString()}</time>
              </span>
            </button>
          ))}
          {!sessions.length && !busy && <div className="session-list-empty">No sessions recorded</div>}
        </div>
      </aside>
      {selected ? (
        <SessionDetail key={selected.id} id={selected.id} />
      ) : (
        <section className="session-detail-empty">
          <TerminalSquare size={24} />
          <span>No session selected</span>
        </section>
      )}
    </section>
  );
}

function ConfigEditor({
  initial,
  busy,
  onSaved,
  onError,
  onReload,
  onTest,
}: {
  initial: AppConfig;
  busy: boolean;
  onSaved: (config: AppConfig) => void;
  onError: (message: string) => void;
  onReload: () => Promise<void>;
  onTest: (targetId: string) => Promise<void>;
}) {
  const [draft, setDraft] = useState<AppConfig>(() => structuredClone(initial));
  const [selected, setSelected] = useState(initial.targets[0]?.id ?? "");
  const [saving, setSaving] = useState(false);
  const [showSecret, setShowSecret] = useState(false);
  // IDs reserved by an Add click that React has not rendered yet. Without this,
  // a double click computes the same target-N twice and Save then rejects the
  // duplicate.
  const reservedIds = useRef(new Set<string>());
  const selfSaved = useRef<AppConfig | null>(null);
  const targetIndex = draft.targets.findIndex((target) => target.id === selected);
  const target = targetIndex >= 0 ? draft.targets[targetIndex] : null;

  useEffect(() => {
    // A save produced this config; resetting the draft would also reset the
    // selection and can make a follow-up test target the wrong row.
    if (selfSaved.current === initial) {
      selfSaved.current = null;
      return;
    }
    reservedIds.current.clear();
    setDraft(structuredClone(initial));
    setSelected((current) => initial.targets.some((target) => target.id === current)
      ? current
      : initial.targets[0]?.id ?? "");
  }, [initial]);

  const updateGlobal = (field: keyof AppConfig, value: number) => {
    setDraft((current) => ({ ...current, [field]: value }));
  };

  const updateTarget = (patch: Partial<TargetConfig>) => {
    if (targetIndex < 0) return;
    setDraft((current) => ({
      ...current,
      targets: current.targets.map((item, index) => index === targetIndex ? { ...item, ...patch } : item),
    }));
    if (patch.id) setSelected(patch.id);
  };

  const updateAuth = (patch: Partial<Auth>) => {
    if (!target) return;
    updateTarget({ auth: { ...target.auth, ...patch } as Auth });
  };

  const nextTargetId = (targets: TargetConfig[]) => {
    let suffix = targets.length + 1;
    const taken = (id: string) =>
      targets.some((target) => target.id === id) || reservedIds.current.has(id);
    while (taken(`target-${suffix}`)) suffix += 1;
    const id = `target-${suffix}`;
    reservedIds.current.add(id);
    return id;
  };

  const addTarget = () => {
    const id = nextTargetId(draft.targets);
    const label = id.startsWith("target-") ? id.slice("target-".length) : id;
    const next: TargetConfig = {
      id,
      name: `Target ${label}`,
      host: "",
      port: 22,
      username: "",
      auth: { type: "password", password: "" },
    };
    setDraft((current) => ({ ...current, targets: [...current.targets, next] }));
    setSelected(next.id);
  };

  const removeTarget = (id: string) => {
    const remaining = draft.targets.filter((target) => target.id !== id);
    setDraft((current) => ({ ...current, targets: remaining }));
    if (selected === id) setSelected(remaining[0]?.id ?? "");
  };

  const normalizedDraft = (): { config: AppConfig } | { error: string } => {
    const ids = new Set<string>();
    const targets = draft.targets.map((item) => ({
      ...item,
      id: item.id.trim(),
      name: item.name.trim(),
      host: item.host.trim(),
      username: item.username.trim(),
    }));
    for (const item of targets) {
      if (!item.id || !item.name || !item.host || !item.username || item.port < 1 || item.port > 65535) {
        return {
          error: `Target ${item.name || item.id || "(unnamed)"} needs a non-empty ID, name, host, username, and a port from 1 to 65535.`,
        };
      }
      if (ids.has(item.id)) {
        return { error: `Target ID ${item.id} is used more than once; target IDs must be unique.` };
      }
      ids.add(item.id);
    }
    return { config: { ...draft, targets } };
  };

  const save = async (): Promise<AppConfig | null> => {
    setSaving(true);
    try {
      const candidate = normalizedDraft();
      if ("error" in candidate) {
        onError(candidate.error);
        return null;
      }
      // Another instance or an editor may have changed the file since this view
      // loaded it. Writing the draft then would silently drop those changes.
      const latest = await invoke<AppConfig>("config_get");
      if (JSON.stringify(latest) !== JSON.stringify(initial)) {
        onError("config.toml changed on disk since it was loaded. Use Reload from disk before saving.");
        return null;
      }
      await invoke("config_save", { config: candidate.config });
      selfSaved.current = candidate.config;
      setDraft(candidate.config);
      const selectedId = target?.id.trim();
      if (selectedId) setSelected(selectedId);
      onSaved(candidate.config);
      return candidate.config;
    } catch (cause) {
      logError("ConfigEditor.save", cause, { operation: "config_save" });
      onError(String(cause));
      return null;
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="config-view">
      <div className="config-toolbar">
        <div>
          <h2>Configuration</h2>
          <span>{draft.targets.length} targets</span>
        </div>
        <div className="toolbar-actions">
          <button
            className="secondary"
            onClick={async () => {
              if (JSON.stringify(draft) !== JSON.stringify(initial) &&
                  !window.confirm("Discard unsaved changes and reload config.toml?")) {
                return;
              }
              await onReload();
            }}
          >
            <RefreshCw size={16} /> Reload
          </button>
          <button className="secondary" onClick={() => invoke("open_config")}>
            <FolderOpen size={16} /> Config directory
          </button>
          <button className="primary" disabled={saving} onClick={() => void save()}>
            <Save size={16} /> {saving ? "Saving" : "Save"}
          </button>
        </div>
      </div>

      <div className="app-settings">
        <label className="check-setting">
          <input
            type="checkbox"
            checked={draft.launch_at_login}
            onChange={(event) => setDraft((current) => ({
              ...current,
              launch_at_login: event.target.checked,
            }))}
          />
          <span>Launch at login</span>
        </label>
        <label className="check-setting">
          <input
            type="checkbox"
            checked={draft.quit_daemon_on_app_exit}
            onChange={(event) => setDraft((current) => ({
              ...current,
              quit_daemon_on_app_exit: event.target.checked,
            }))}
          />
          <span>Stop daemon when quitting</span>
        </label>
      </div>

      <div className="runtime-settings">
        <NumberField label="Retention (days)" min={1} max={3650} value={draft.retention_days} onChange={(v) => updateGlobal("retention_days", v)} />
        <NumberField label="Idle timeout (sec)" min={1} value={draft.idle_timeout_seconds} onChange={(v) => updateGlobal("idle_timeout_seconds", v)} />
        <NumberField label="Connect timeout (sec)" min={1} value={draft.connect_timeout_seconds} onChange={(v) => updateGlobal("connect_timeout_seconds", v)} />
        <NumberField label="Keepalive (sec)" min={1} value={draft.keepalive_seconds} onChange={(v) => updateGlobal("keepalive_seconds", v)} />
        <NumberField label="Recording limit (MiB)" min={1} value={draft.recording_limit_mib} onChange={(v) => updateGlobal("recording_limit_mib", v)} />
      </div>

      <div className="target-editor">
        <aside className="target-list">
          <div className="target-list-header">
            <span>Targets</span>
            <button className="icon" title="Add target" onClick={addTarget}><Plus size={16} /></button>
          </div>
          <div className="target-list-scroll">
            {draft.targets.map((item) => (
              <button
                key={item.id}
                className={`target-row ${selected === item.id ? "active" : ""}`}
                onClick={() => setSelected(item.id)}
              >
                <span><strong>{item.name || "Unnamed"}</strong><small>{item.host || item.id}</small></span>
                <Trash2
                  size={15}
                  role="button"
                  aria-label={`Delete ${item.name}`}
                  onClick={(event) => { event.stopPropagation(); removeTarget(item.id); }}
                />
              </button>
            ))}
            {!draft.targets.length && <div className="target-empty">No targets</div>}
          </div>
        </aside>

        <div className="target-form">
          {target ? (
            <>
              <div className="form-grid">
                <TextField label="Display name" value={target.name} onChange={(name) => updateTarget({ name })} />
                <TextField label="Target ID" value={target.id} onChange={(id) => updateTarget({ id })} />
                <TextField label="Host" value={target.host} onChange={(host) => updateTarget({ host })} />
                <NumberField label="Port" min={1} max={65535} value={target.port} onChange={(port) => updateTarget({ port })} />
                <TextField label="Username" value={target.username} onChange={(username) => updateTarget({ username })} />
              </div>

              <div className="auth-section">
                <div className="auth-heading"><KeyRound size={16} /><span>Authentication</span></div>
                <div className="segmented">
                  <button
                    className={target.auth.type === "password" ? "active" : ""}
                    onClick={() => updateTarget({ auth: { type: "password", password: "" } })}
                  >Password</button>
                  <button
                    className={target.auth.type === "private_key" ? "active" : ""}
                    onClick={() => updateTarget({ auth: { type: "private_key", path: "", passphrase: null } })}
                  >Private key</button>
                </div>
                {target.auth.type === "password" ? (
                  <SecretField label="Password" shown={showSecret} value={target.auth.password} onToggle={() => setShowSecret((value) => !value)} onChange={(password) => updateAuth({ password })} />
                ) : (
                  <div className="form-grid auth-fields">
                    <TextField label="Key filename" value={target.auth.path} onChange={(path) => updateAuth({ path })} />
                    <SecretField label="Passphrase" shown={showSecret} value={target.auth.passphrase ?? ""} onToggle={() => setShowSecret((value) => !value)} onChange={(passphrase) => updateAuth({ passphrase: passphrase || null })} />
                    <button className="secondary key-directory" onClick={() => invoke("open_keys")}>
                      <FolderKey size={16} /> Key directory
                    </button>
                  </div>
                )}
              </div>

              <div className="form-actions">
                <button
                  className="secondary"
                  disabled={busy || saving}
                  onClick={async () => {
                    if (!target) return;
                    const targetId = target.id.trim();
                    const saved = await save();
                    if (!saved) return;
                    // Test the row from the config that was actually written, not
                    // the render this click started from.
                    const savedTarget = saved.targets.find((item) => item.id === targetId)
                      ?? saved.targets[targetIndex];
                    if (savedTarget) await onTest(savedTarget.id);
                  }}
                >
                  <Activity size={16} /> {busy ? "Testing" : "Save and test"}
                </button>
              </div>
            </>
          ) : (
            <div className="target-placeholder"><TerminalSquare size={24} /><span>Add a target to begin</span></div>
          )}
        </div>
      </div>
    </section>
  );
}

function NumberField({ label, value, min, max, onChange }: { label: string; value: number; min?: number; max?: number; onChange: (value: number) => void }) {
  return <label className="field"><span>{label}</span><input type="number" min={min} max={max} value={value} onChange={(event) => onChange(Number(event.target.value))} /></label>;
}

function TextField({ label, value, onChange }: { label: string; value: string; onChange: (value: string) => void }) {
  return <label className="field"><span>{label}</span><input value={value} onChange={(event) => onChange(event.target.value)} /></label>;
}

function SecretField({ label, value, shown, onToggle, onChange }: { label: string; value: string; shown: boolean; onToggle: () => void; onChange: (value: string) => void }) {
  return <label className="field secret-field"><span>{label}</span><div><input type={shown ? "text" : "password"} value={value} onChange={(event) => onChange(event.target.value)} /><button type="button" className="icon" title={shown ? "Hide secret" : "Show secret"} onClick={onToggle}>{shown ? <EyeOff size={16} /> : <Eye size={16} />}</button></div></label>;
}

type TranscriptState = {
  commands: Map<string, SessionCommand>;
  activeCommandId: string | null;
  finishedCommandIds: Set<string>;
  previousExecByteWasCr: boolean;
  atLineStart: boolean;
  wroteOutput: boolean;
};

function compactCommand(value: string): string {
  const clean = value
    .replace(/[\u0000-\u001f\u007f-\u009f]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  return clean.length <= 240 ? clean : `${clean.slice(0, 237)}...`;
}

function execPayloadWithTerminalEol(payload: number[], previousWasCr: boolean) {
  const output: number[] = [];
  let wasCr = previousWasCr;
  let atLineStart = false;
  for (const byte of payload) {
    if (byte === 0x0a && !wasCr) output.push(0x0d);
    output.push(byte);
    wasCr = byte === 0x0d;
    atLineStart = byte === 0x0a;
  }
  return { payload: new Uint8Array(output), previousWasCr: wasCr, atLineStart };
}

function finishTranscriptCommand(term: Terminal, state: TranscriptState, force = false) {
  const id = state.activeCommandId;
  if (!id || state.finishedCommandIds.has(id)) return;
  const command = state.commands.get(id);
  if (!command || command.status === "running") {
    if (!force) return;
    if (!state.atLineStart) term.write("\r\n");
  } else {
    const label = command.status === "completed"
      ? `exit ${command.exit_code ?? 0}`
      : command.exit_code == null
        ? command.status.replace("_", " ")
        : `exit ${command.exit_code}`;
    const color = command.status === "completed" ? "\x1b[90m" : "\x1b[31m";
    if (!state.atLineStart) term.write("\r\n");
    term.write(`${color}[${label}]\x1b[0m\r\n`);
  }
  state.finishedCommandIds.add(id);
  state.activeCommandId = null;
  state.previousExecByteWasCr = false;
  state.atLineStart = true;
  state.wroteOutput = true;
}

function beginTranscriptCommand(term: Terminal, state: TranscriptState, command: SessionCommand) {
  if (state.activeCommandId === command.id || state.finishedCommandIds.has(command.id)) return;
  if (state.activeCommandId) finishTranscriptCommand(term, state, true);
  const prefix = state.wroteOutput ? (state.atLineStart ? "\r\n" : "\r\n\r\n") : "";
  term.write(`${prefix}\x1b[1;32m$\x1b[0m ${compactCommand(command.command)}\r\n`);
  state.activeCommandId = command.id;
  state.previousExecByteWasCr = false;
  state.atLineStart = true;
  state.wroteOutput = true;
}

function appendTranscript(
  term: Terminal,
  state: TranscriptState,
  commands: SessionCommand[],
  events: TerminalEvent[],
  hasMore: boolean,
) {
  for (const command of commands) state.commands.set(command.id, command);

  for (const event of events) {
    if (event.command_id) {
      const command = state.commands.get(event.command_id);
      if (command) beginTranscriptCommand(term, state, command);
      const normalized = execPayloadWithTerminalEol(
        event.payload,
        state.previousExecByteWasCr,
      );
      term.write(normalized.payload);
      state.previousExecByteWasCr = normalized.previousWasCr;
      state.atLineStart = normalized.atLineStart;
      state.wroteOutput = true;
      continue;
    }

    if (state.activeCommandId) finishTranscriptCommand(term, state, true);
    term.write(new Uint8Array(event.payload));
    state.previousExecByteWasCr = false;
    state.atLineStart = event.payload.at(-1) === 0x0a;
    state.wroteOutput = true;
  }

  if (!events.length && commands.length) {
    const latest = commands.reduce((left, right) =>
      left.started_at > right.started_at ? left : right);
    beginTranscriptCommand(term, state, latest);
  }
  if (!hasMore) finishTranscriptCommand(term, state);
}

function SessionDetail({ id }: { id: string }) {
  const [session, setSession] = useState<Session | null>(null);
  const [error, setError] = useState("");
  const host = useRef<HTMLDivElement>(null);
  const terminal = useRef<Terminal | null>(null);
  const sequence = useRef(0);
  const transcript = useRef<TranscriptState>({
    commands: new Map(),
    activeCommandId: null,
    finishedCommandIds: new Set(),
    previousExecByteWasCr: false,
    atLineStart: true,
    wroteOutput: false,
  });

  useEffect(() => {
    if (!host.current) return;
    const term = createTerminal({ disableStdin: true, cursorBlink: false });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host.current);
    fit.fit();
    terminal.current = term;
    const resize = () => fit.fit();
    const observer = new ResizeObserver(resize);
    observer.observe(host.current);
    window.addEventListener("resize", resize);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", resize);
      term.dispose();
    };
  }, []);

  useEffect(() => {
    let active = true;
    const poll = async () => {
      try {
        const status = await invoke<ResponseData>("session_status", { sessionId: id });
        if (status.kind === "session") setSession(status.data);
        let more = true;
        while (active && more) {
          const output = await invoke<ResponseData>("session_events", { sessionId: id, afterSequence: sequence.current, maxBytes: 65536 });
          if (output.kind !== "events") break;
          if (terminal.current) {
            appendTranscript(
              terminal.current,
              transcript.current,
              output.data.commands ?? (output.data.command ? [output.data.command] : []),
              output.data.events,
              output.data.has_more,
            );
          }
          for (const event of output.data.events) {
            sequence.current = Math.max(sequence.current, event.sequence);
          }
          more = output.data.has_more;
        }
        setError("");
      } catch (cause) {
        logError("SessionDetail.poll", cause, { operation: "session_events", sessionId: id });
        setError(String(cause));
      }
    };
    void poll();
    const timer = window.setInterval(poll, 250);
    return () => { active = false; window.clearInterval(timer); };
  }, [id]);

  return (
    <section className="session-detail">
      <div className="session-detail-header">
        <div>
          <span>Session detail</span>
          <h2>{session?.target_name || "Loading session"}</h2>
        </div>
        {session && <Status value={session.status} />}
      </div>
      <section className="session-meta">
        <div><span className="label">Session</span><code>{id}</code></div>
        <div><span className="label">AI client</span><span>{session?.client_name || "-"}</span></div>
        <div><span className="label">Exit</span><span>{session?.last_exit_code == null ? "Pending" : session.last_exit_code}</span></div>
      </section>
      {session?.recording_truncated && (
        <div className="warning">
          <ShieldAlert size={16} />
          <span>Recording limit reached; live output continues</span>
          <code>{session.host_fingerprint || "Fingerprint pending"}</code>
        </div>
      )}
      {error && <div className="error-banner">{error}</div>}
      <section className="terminal-shell">
        <div className="terminal-bar"><span><TerminalSquare size={16} />Read-only terminal</span><code>{session?.current_command || "No foreground command"}</code></div>
        <div className="terminal" ref={host} />
      </section>
    </section>
  );
}

function Header({ children }: { children?: React.ReactNode }) {
  return <header><div className="brand"><div className="brand-mark">AI</div><div><h1>AI SSH</h1><span>Local session manager</span></div></div>{children}</header>;
}

function Status({ value }: { value: SessionStatus }) {
  return <span className={`status status-${value}`}><i />{value.replace("_", " ")}</span>;
}

installGlobalErrorHandlers();
createRoot(document.getElementById("root")!).render(
  <ErrorBoundary>
    <App />
  </ErrorBoundary>,
);
