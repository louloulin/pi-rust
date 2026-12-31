// PTY evidence fixture: an extension that logs while the TUI owns the screen.
//
// `console.error` in an extension is shimmed to `host_log("error", …)`,
// which the host turns into `tracing::error!`. The tracing subscriber
// writes to stderr, and while the interactive TUI is up stderr is the
// same tty the frame writer is using, so the line interleaves with the
// frame flush: escape sequences get split (their tails print literally)
// and the cells the line lands on are never repainted, because ratatui
// diffs each frame against its own buffer of the screen.
//
// `session_start` fires before the TUI takes the screen, so it is the
// `turn_end` line that is the evidence. Run with
// `pi-rust/scripts/pty_capture.py` (see
// `scripts/pty_scenarios/diagnostics-during-frame.json`).

module.exports = function (pi) {
  let n = 0;

  function noisy(where) {
    n += 1;
    console.error(
      "MCP initialization failed: Error resolving module './init.ts' " +
        "from '/Users/louloulin/.pi/agent/npm/node_modules/pi-mcp-adapter/index.ts': " +
        "import \"./init.ts\": no extension is in scope to resolve it against [" +
        where +
        " #" +
        n +
        "]",
    );
  }

  pi.on("session_start", function () {
    noisy("session_start");
  });
  pi.on("turn_end", function () {
    noisy("turn_end");
  });
};
