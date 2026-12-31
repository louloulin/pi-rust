// PTY evidence for the SessionActionOrigin work (plan stage G).
//
// Stage G added an audit trail: every mutating hostcall
// (`appendEntry` / `sendMessage` / `sendUserMessage` / `setSessionName`)
// must be attributed to the extension whose handler was on the stack.
// That attribution is invisible in a screenshot — it lives in the host's
// ledger — so this fixture does two things:
//
//   1. calls all four mutating hostcalls from a *slash command*, and
//   2. calls `appendEntry` from a *session_start handler*,
//
// then writes what it expects to a file in the child's HOME. The host's
// own ledger is dumped to a second file by the runner, so the two can be
// diffed: every line this fixture records must have a matching origin
// naming this extension. A regression that drops the attribution, or
// attributes it to `<unknown>`, breaks the match.
//
// Run with scripts/pty_capture.py, scenario stage-g-origin.json.

module.exports = function (pi) {
  const fs = require("node:fs");
  const os = require("node:os");

  function record(line) {
    fs.appendFileSync(os.homedir() + "/stage-g-origin-calls.txt", line + "\n");
  }

  // A mutation from a lifecycle handler. `session_start` is dispatched by
  // the host before the first turn, so this is the path where the actor
  // has to come from the event's subscriber rather than from the load.
  pi.on("session_start", (event, ctx) => {
    pi.appendEntry("stage-g-from-event", { from: "session_start" });
    record("event:session_start:appendEntry");
  });

  pi.registerCommand("stage-g", {
    description: "exercise every mutating hostcall",
    handler: async function (args, ctx) {
      // All four, in a fixed order, so the ledger has a known sequence
      // to be checked against.
      pi.appendEntry("stage-g-entry", { n: 1 });
      record("command:stage-g:appendEntry");
      pi.sendMessage({ role: "custom", text: "stage-g custom message" });
      record("command:stage-g:sendMessage");
      pi.sendUserMessage("stage-g user message");
      record("command:stage-g:sendUserMessage");
      pi.setSessionName("stage-g-session");
      record("command:stage-g:setSessionName");

      return {
        content: [{ type: "text", text: "stage-g: four mutations issued" }],
        details: null,
      };
    },
  });
};
