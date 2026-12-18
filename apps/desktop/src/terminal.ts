import { Terminal } from "@xterm/xterm";

/// Shared xterm setup so the read-only transcript and the interactive CLI
/// panes render identically. A stdin-disabled terminal hides its cursor by
/// painting it in the background color; an interactive one gets a light cursor.
export function createTerminal(options: {
  disableStdin: boolean;
  cursorBlink: boolean;
}): Terminal {
  return new Terminal({
    disableStdin: options.disableStdin,
    convertEol: false,
    cursorBlink: options.cursorBlink,
    fontFamily: "SFMono-Regular, Menlo, monospace",
    fontSize: 13,
    theme: {
      background: "#111416",
      foreground: "#e7ebed",
      cursor: options.disableStdin ? "#111416" : "#e7ebed",
      red: "#ff6b5f",
      green: "#80c995",
      yellow: "#e5c07b",
      blue: "#75a7ff",
      magenta: "#c792ea",
      cyan: "#64d8cb",
      white: "#e7ebed",
    },
    scrollback: 10000,
  });
}
