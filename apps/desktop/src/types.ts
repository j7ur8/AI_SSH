export type SessionStatus =
  | "connecting"
  | "ready"
  | "exec_running"
  | "pty_open"
  | "idle"
  | "disconnected"
  | "interrupted"
  | "closed"
  | "failed";

export type Session = {
  id: string;
  target_id: string;
  target_name: string;
  purpose: string;
  client_name: string;
  status: SessionStatus;
  current_command: string | null;
  last_exit_code: number | null;
  recording_truncated: boolean;
  host_fingerprint: string | null;
  created_at: string;
  updated_at: string;
  closed_at: string | null;
};

export type TerminalEvent = {
  command_id: string | null;
  sequence: number;
  stream: "stdout" | "stderr" | "pty" | "system";
  timestamp: string;
  payload: number[];
};

export type CommandStatus =
  | "running"
  | "completed"
  | "failed"
  | "timed_out"
  | "cancelled"
  /** The transport dropped before an exit status arrived. */
  | "interrupted";

export type SessionCommand = {
  id: string;
  session_id: string;
  command: string;
  status: CommandStatus;
  exit_code: number | null;
  started_at: string;
  finished_at: string | null;
  last_sequence: number;
  recording_truncated: boolean;
  output_bytes: number;
};

export type Auth =
  | { type: "password"; password: string }
  | { type: "private_key"; path: string; passphrase: string | null };

export type TargetConfig = {
  id: string;
  name: string;
  host: string;
  port: number;
  username: string;
  auth: Auth;
};

export type AppConfig = {
  version: number;
  retention_days: number;
  idle_timeout_seconds: number;
  connect_timeout_seconds: number;
  keepalive_seconds: number;
  recording_limit_mib: number;
  quit_daemon_on_app_exit: boolean;
  launch_at_login: boolean;
  targets: TargetConfig[];
};

export type ResponseData =
  | { kind: "sessions"; data: Session[] }
  | { kind: "session"; data: Session }
  | {
      kind: "events";
      data: {
        command?: SessionCommand | null;
        commands?: SessionCommand[];
        events: TerminalEvent[];
        next_sequence: number;
        has_more: boolean;
        progress?: {
          seconds_since_last_output: number | null;
          timed_out: boolean;
          waited_seconds: number;
        };
      };
    };

/** One open CLI shell: a tab is exactly one daemon session. */
export type CliTab = {
  /** The daemon session id. */
  id: string;
  targetId: string;
  label: string;
};
