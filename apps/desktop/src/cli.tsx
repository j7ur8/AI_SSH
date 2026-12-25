import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FitAddon } from "@xterm/addon-fit";
import type { Terminal } from "@xterm/xterm";
import { Plus, TerminalSquare, X } from "lucide-react";
import { createTerminal } from "./terminal";
import { logError } from "./logging";
import type { CliTab, ResponseData, Session, SessionStatus, TargetConfig } from "./types";

// Statuses after which a PTY is gone: an intentional shell close ends idle, a
// dropped transport ends disconnected, and the rest are failures.
const ENDED_STATUSES: SessionStatus[] = [
  "idle",
  "disconnected",
  "interrupted",
  "closed",
  "failed",
];

type TerminalPhase = "opening" | "open" | "ended";

export function CliView({
  targets,
  sessions,
  tabs,
  selectedTargetId,
  activeTabId,
  busy,
  onSelectTarget,
  onSelectTab,
  onOpenSession,
  onCloseTab,
  onRefresh,
  onError,
}: {
  targets: TargetConfig[];
  sessions: Session[];
  tabs: CliTab[];
  selectedTargetId: string | null;
  activeTabId: string | null;
  busy: boolean;
  onSelectTarget: (targetId: string) => void;
  onSelectTab: (tabId: string) => void;
  onOpenSession: (target: TargetConfig) => void;
  onCloseTab: (tab: CliTab) => void;
  onRefresh: () => Promise<void>;
  onError: (message: string) => void;
}) {
  const [pendingClose, setPendingClose] = useState<CliTab | null>(null);
  const selectedTarget = targets.find((item) => item.id === selectedTargetId) ?? null;
  const tabsForTarget = selectedTarget
    ? tabs.filter((tab) => tab.targetId === selectedTarget.id)
    : [];

  return (
    <section className="cli-workspace">
      <aside className="cli-servers">
        <div className="target-list-header">
          <span>Servers</span>
        </div>
        <div className="target-list-scroll">
          {targets.map((item) => (
            <button
              key={item.id}
              className={`target-row ${item.id === selectedTargetId ? "active" : ""}`}
              aria-pressed={item.id === selectedTargetId}
              onClick={() => onSelectTarget(item.id)}
            >
              <span>
                <strong>{item.name || "Unnamed"}</strong>
                <small>
                  {item.username}@{item.host}:{item.port}
                </small>
              </span>
            </button>
          ))}
          {!targets.length && <div className="target-empty">No servers configured</div>}
        </div>
      </aside>
      <section className="cli-main">
        {selectedTarget && tabsForTarget.length > 0 && (
          <div className="cli-tabbar" role="tablist" aria-label="CLI sessions">
            {tabsForTarget.map((tab) => (
              <div key={tab.id} className={`cli-tab ${tab.id === activeTabId ? "active" : ""}`}>
                <button
                  className="cli-tab-select"
                  role="tab"
                  aria-selected={tab.id === activeTabId}
                  onClick={() => onSelectTab(tab.id)}
                >
                  <TerminalSquare size={14} />
                  <span>{tab.label}</span>
                </button>
                <button
                  className="cli-tab-close"
                  title="Close session"
                  aria-label={`Close ${tab.label}`}
                  onClick={() => setPendingClose(tab)}
                >
                  <X size={13} />
                </button>
              </div>
            ))}
            <button
              className="cli-tab-add"
              title="New session"
              disabled={busy}
              onClick={() => onOpenSession(selectedTarget)}
            >
              <Plus size={15} />
            </button>
          </div>
        )}
        <div className="cli-stage">
          {tabs.length > 0 && (
            <div className="cli-panes">
              {tabs.map((tab) => (
                <CliTerminal
                  key={tab.id}
                  sessionId={tab.id}
                  active={tab.id === activeTabId}
                  session={sessions.find((item) => item.id === tab.id) ?? null}
                  onRefresh={onRefresh}
                  onClose={() => onCloseTab(tab)}
                  onError={onError}
                />
              ))}
            </div>
          )}
          {selectedTarget && tabsForTarget.length === 0 && (
            <div className="cli-empty">
              <TerminalSquare size={24} />
              <span>Start a shell on {selectedTarget.name || "this server"}</span>
              <button className="primary" disabled={busy} onClick={() => onOpenSession(selectedTarget)}>
                <Plus size={16} /> {busy ? "Connecting…" : "New Session"}
              </button>
            </div>
          )}
          {!selectedTarget && (
            <div className="cli-empty">
              <TerminalSquare size={24} />
              <span>Select a server</span>
            </div>
          )}
        </div>
      </section>
      {pendingClose && (
        <ConfirmDialog
          title="Close this session?"
          body={`The remote shell in “${pendingClose.label}” will be terminated. This cannot be undone.`}
          confirmLabel="Close session"
          onCancel={() => setPendingClose(null)}
          onConfirm={() => {
            const tab = pendingClose;
            setPendingClose(null);
            onCloseTab(tab);
          }}
        />
      )}
    </section>
  );
}

function CliTerminal({
  sessionId,
  active,
  session,
  onRefresh,
  onClose,
  onError,
}: {
  sessionId: string;
  active: boolean;
  session: Session | null;
  onRefresh: () => Promise<void>;
  onClose: () => void;
  onError: (message: string) => void;
}) {
  const host = useRef<HTMLDivElement>(null);
  const terminal = useRef<Terminal | null>(null);
  const sequence = useRef(0);
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  const attach = useRef<(() => Promise<void>) | null>(null);
  const phaseRef = useRef<TerminalPhase>("opening");
  const [phase, setPhase] = useState<TerminalPhase>("opening");

  const goTo = (value: TerminalPhase) => {
    phaseRef.current = value;
    setPhase(value);
  };

  const dimensions = () => ({
    cols: terminal.current?.cols ?? 80,
    rows: terminal.current?.rows ?? 24,
  });

  /** Runs shell writes and resizes one at a time: every invoke opens its own
   * daemon connection, so concurrent requests could reorder keystrokes. */
  const forward = (task: () => Promise<unknown>) => {
    queue.current = queue.current.then(async () => {
      try {
        await task();
      } catch (cause) {
        const message = String(cause);
        if (message.includes("PTY_NOT_OPEN") || message.includes("SESSION_NOT_FOUND")) {
          goTo("ended");
        } else {
          logError("CliTerminal.forward", message, { operation: "shell_write", sessionId });
          onError(message);
        }
      }
    });
  };

  useEffect(() => {
    if (!host.current) return;
    const term = createTerminal({ disableStdin: false, cursorBlink: true });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host.current);
    try {
      fit.fit();
    } catch {
      // A zero-size container cannot be fitted yet; the observer refits later.
    }
    terminal.current = term;

    term.onData((data) => {
      if (phaseRef.current !== "open") return;
      forward(() =>
        invoke("shell_write", {
          sessionId,
          data: Array.from(new TextEncoder().encode(data)),
        }),
      );
    });
    term.onResize(({ cols, rows }) => {
      if (phaseRef.current !== "open") return;
      forward(() => invoke("shell_resize", { sessionId, cols, rows }));
    });

    const resize = () => {
      try {
        fit.fit();
      } catch {
        // A zero-size container cannot be fitted yet.
      }
    };
    const observer = new ResizeObserver(resize);
    observer.observe(host.current);
    window.addEventListener("resize", resize);

    /** Opens the PTY unless one is already running, which is what makes a
     * re-attached session and a reconnect resume the same remote shell. */
    const runAttach = async () => {
      goTo("opening");
      try {
        const status = await invoke<ResponseData>("session_status", { sessionId });
        if (status.kind !== "session") throw new Error("unexpected daemon response");
        if (status.data.status !== "pty_open") {
          const size = dimensions();
          await invoke("shell_open", {
            sessionId,
            cols: size.cols,
            rows: size.rows,
            term: "xterm-256color",
          });
        }
        const size = dimensions();
        await invoke("shell_resize", { sessionId, cols: size.cols, rows: size.rows });
        goTo("open");
        term.focus();
      } catch (cause) {
        logError("CliTerminal.attach", cause, { operation: "shell_open", sessionId });
        onError(String(cause));
        goTo("ended");
      }
    };
    attach.current = runAttach;
    void runAttach();

    return () => {
      attach.current = null;
      observer.disconnect();
      window.removeEventListener("resize", resize);
      term.dispose();
      terminal.current = null;
    };
    // The view mounts one instance per session id via the element key.
  }, [sessionId]);

  useEffect(() => {
    if (phase !== "open") return;
    let cancelled = false;
    const loop = async () => {
      while (!cancelled) {
        try {
          const output = await invoke<ResponseData>("session_events", {
            sessionId,
            afterSequence: sequence.current,
            maxBytes: 262144,
            waitSeconds: 5,
          });
          if (cancelled) return;
          if (output.kind !== "events") return;
          if (terminal.current) {
            for (const event of output.data.events) {
              terminal.current.write(new Uint8Array(event.payload));
            }
          }
          for (const event of output.data.events) {
            sequence.current = Math.max(sequence.current, event.sequence);
          }
        } catch (cause) {
          if (cancelled) return;
          const message = String(cause);
          if (message.includes("SESSION_NOT_FOUND")) {
            goTo("ended");
            return;
          }
          logError("CliTerminal.readLoop", message, { operation: "session_events", sessionId });
          onError(message);
          await new Promise((resolve) => window.setTimeout(resolve, 1000));
        }
      }
    };
    void loop();
    return () => {
      cancelled = true;
    };
  }, [phase, sessionId]);

  useEffect(() => {
    if (phase !== "open" || !session) return;
    if (ENDED_STATUSES.includes(session.status)) {
      terminal.current?.write("\r\n\x1b[90m[session ended]\x1b[0m\r\n");
      goTo("ended");
    }
  }, [session?.status, phase]);

  useEffect(() => {
    if (active && phaseRef.current === "open") terminal.current?.focus();
  }, [active]);

  return (
    <div className={`cli-pane ${active ? "visible" : ""}`}>
      {phase !== "open" && (
        <div className="cli-ended">
          <span>{phase === "opening" ? "Connecting…" : "Session ended"}</span>
          {phase === "ended" && (
            <>
              <button
                className="secondary"
                onClick={() => {
                  void attach.current?.().then(onRefresh);
                }}
              >
                Reconnect
              </button>
              <button className="primary danger" onClick={onClose}>
                Close tab
              </button>
            </>
          )}
        </div>
      )}
      <section className="terminal-shell">
        <div className="terminal-bar">
          <span>
            <TerminalSquare size={16} />
            Interactive shell
          </span>
          <code>{session?.host_fingerprint || "Fingerprint pending"}</code>
        </div>
        <div className="terminal" ref={host} />
      </section>
    </div>
  );
}

function ConfirmDialog({
  title,
  body,
  confirmLabel,
  onCancel,
  onConfirm,
}: {
  title: string;
  body: string;
  confirmLabel: string;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onCancel();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onCancel]);

  return (
    <div className="modal-backdrop" onClick={onCancel}>
      <div
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-label={title}
        onClick={(event) => event.stopPropagation()}
      >
        <h3>{title}</h3>
        <p>{body}</p>
        <div className="modal-actions">
          <button className="secondary" autoFocus onClick={onCancel}>
            Cancel
          </button>
          <button className="primary danger" onClick={onConfirm}>
            {confirmLabel}
          </button>
        </div>
      </div>
    </div>
  );
}
