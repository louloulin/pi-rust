// Differential probe for `node:process`. Runs verbatim in the host and under
// node v24.16.0; the recording is fixtures/process_node.json.
//
// Nothing machine-specific is recorded: every row is a boolean, a type name,
// a key list, or a relation between two live values (uid === euid, argv[0]
// === execPath), so the same file is reproducible on any host and any uid.
// The live numbers themselves (`rss`, `hrtime`, `uptime`) are asserted for
// *shape* only — they differ every run on both runtimes.
import { EventEmitter } from "node:events";

function cap(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return {
      ok: false,
      name: error && error.name,
      code: error && error.code,
      message: error && error.message,
    };
  }
}

const norm = (value) => {
  if (value === undefined) return "undefined";
  if (value === null) return "null";
  return typeof value;
};

const out = {};

// -- published names -------------------------------------------------------
// The subset of Node's own keys this host intends to publish, plus four it
// refuses (`stdin`, `abort`, `umask`, `chdir`). `in` is the prototype-chain
// question, `own` the own-property one; Node's EventEmitter methods answer
// `in: true, own: false`, which is exactly the shape a prototype gives.
const NAMES = [
  "version",
  "versions",
  "arch",
  "platform",
  "release",
  "exitCode",
  "config",
  "uptime",
  "cpuUsage",
  "resourceUsage",
  "memoryUsage",
  "constrainedMemory",
  "availableMemory",
  "kill",
  "exit",
  "hrtime",
  "getuid",
  "geteuid",
  "getgid",
  "getegid",
  "getgroups",
  "allowedNodeEnvironmentFlags",
  "features",
  "emitWarning",
  "nextTick",
  "sourceMapsEnabled",
  "setSourceMapsEnabled",
  "getBuiltinModule",
  "stdout",
  "stderr",
  "stdin",
  "env",
  "title",
  "argv",
  "execArgv",
  "pid",
  "ppid",
  "execPath",
  "debugPort",
  "argv0",
  "cwd",
  "umask",
  "chdir",
  "abort",
  "on",
  "once",
  "off",
  "emit",
  "listeners",
  "removeListener",
  "addListener",
  "prependListener",
  "eventNames",
  "listenerCount",
];

out.present = {};
for (const name of NAMES) {
  out.present[name] = {
    in: name in process,
    own: Object.prototype.hasOwnProperty.call(process, name),
    type: norm(process[name]),
  };
}

// -- identity / data -------------------------------------------------------
out.identity = {
  pidInteger: Number.isInteger(process.pid) && process.pid > 0,
  ppidInteger: Number.isInteger(process.ppid) && process.ppid >= 0,
  pidIsNotPpid: process.pid !== process.ppid,
  platformInSet: ["darwin", "linux", "win32", "freebsd", "openbsd", "aix", "sunos"].includes(
    process.platform,
  ),
  archNonEmpty: typeof process.arch === "string" && process.arch.length > 0,
  versionV: typeof process.version === "string" && process.version.startsWith("v"),
  versionsObject: typeof process.versions === "object" && process.versions !== null,
  releaseName: cap(() => process.release.name),
  releaseNameIsString: typeof process.release.name === "string",
  configKeys: Object.keys(process.config || {}).sort(),
  featuresKeys: Object.keys(process.features || {}).sort(),
  featuresAllBoolean: Object.values(process.features || {}).every((v) => typeof v === "boolean"),
  debugPortType: typeof process.debugPort,
  titleType: typeof process.title,
  titleWritable: (() => {
    const before = process.title;
    process.title = "pi-probe-title";
    const after = process.title;
    process.title = before;
    return after === "pi-probe-title";
  })(),
  exitCodeType: typeof process.exitCode,
  exitCodeWritable: (() => {
    const before = process.exitCode;
    process.exitCode = 7;
    const now = process.exitCode;
    process.exitCode = before;
    return now === 7;
  })(),
  sourceMapsType: typeof process.sourceMapsEnabled,
  setSourceMapsType: typeof process.setSourceMapsEnabled,
  allowedFlagsIsSet: process.allowedNodeEnvironmentFlags instanceof Set,
  allowedFlagsHasNoWarnings: process.allowedNodeEnvironmentFlags.has("--no-warnings"),
};

// -- paths ----------------------------------------------------------------
out.paths = {
  cwdAbsolute: typeof process.cwd() === "string" && process.cwd().startsWith("/"),
  cwdIsFunction: typeof process.cwd === "function",
  execPathString: typeof process.execPath === "string",
  execPathAbsolute: typeof process.execPath === "string" && process.execPath.startsWith("/"),
  execPathNotNodeDir:
    typeof process.execPath === "string" && !process.execPath.includes("/nvm/versions/node/"),
  argvIsArray: Array.isArray(process.argv),
  argvFirstIsExecPath: process.argv[0] === process.execPath,
  argvAllStrings: process.argv.every((v) => typeof v === "string"),
  argv0String: typeof process.argv0 === "string",
  argv0NonEmpty: typeof process.argv0 === "string" && process.argv0.length > 0,
  // `argv0` is the raw `argv[0]`, which is a bare name when the launcher
  // said `node` and a full path when it said `/usr/bin/node`; only "ends
  // with the executable's file name" is a fact on both runtimes.
  argv0EndsWithExecPathBasename: process.argv0.endsWith(process.execPath.split("/").pop()),
  execArgvIsArray: Array.isArray(process.execArgv),
  execArgvAllStrings: process.execArgv.every((v) => typeof v === "string"),
};

// -- clocks ----------------------------------------------------------------
const hr1 = process.hrtime();
const hr2 = process.hrtime(hr1);
const nsec = (pair) => pair[0] * 1e9 + pair[1];
out.clocks = {
  uptimeType: typeof process.uptime(),
  uptimeNonNegative: process.uptime() >= 0,
  uptimeFractionalOrInteger: Number.isFinite(process.uptime()),
  hrtimeIsArray: Array.isArray(hr1),
  hrtimeLengthTwo: hr1.length === 2,
  hrtimeIntegers: Number.isInteger(hr1[0]) && Number.isInteger(hr1[1]),
  hrtimeNanosInRange: hr1[1] >= 0 && hr1[1] < 1e9,
  hrtimeDifferenceNonNegative: nsec(hr2) >= 0,
  hrtimeDifferenceBelowSecond: nsec(hr2) < 1e9,
  hrtimeBigintType: typeof process.hrtime.bigint(),
  hrtimeBigintNonNegative: process.hrtime.bigint() >= 0n,
  hrtimeBigintClose:
    process.hrtime.bigint() - BigInt(nsec(process.hrtime())) > -5_000_000_000n &&
    process.hrtime.bigint() - BigInt(nsec(process.hrtime())) < 5_000_000_000n,
};

// -- counters --------------------------------------------------------------
const mem = process.memoryUsage();
const cpu = process.cpuUsage();
const cpuPrev = process.cpuUsage(cpu);
const res = process.resourceUsage();
out.counters = {
  memoryKeys: Object.keys(mem).sort(),
  memoryAllNumbers: Object.values(mem).every((v) => typeof v === "number" && v >= 0),
  memoryRssPositive: mem.rss > 0,
  memoryHeapTotalPositive: mem.heapTotal > 0,
  memoryHeapUsedPositive: mem.heapUsed > 0,
  memoryHeapUsedNotAboveTotal: mem.heapUsed <= mem.heapTotal,
  cpuKeys: Object.keys(cpu).sort(),
  cpuAllNumbers: Object.values(cpu).every((v) => typeof v === "number" && v >= 0),
  cpuUserPositive: cpu.user > 0,
  cpuSystemPositive: cpu.system > 0,
  cpuDeltaNonNegative: cpuPrev.user >= 0 && cpuPrev.system >= 0,
  resourceKeys: Object.keys(res).sort(),
  resourceAllNumbers: Object.values(res).every((v) => typeof v === "number" && v >= 0),
  resourceMaxRssPositive: res.maxRSS > 0,
  resourceHasCpuSplit: res.userCPUTime > 0 && res.systemCPUTime > 0,
  constrainedMemoryType: typeof process.constrainedMemory(),
  availableMemoryType: typeof process.availableMemory(),
  availableMemoryPositive: process.availableMemory() > 0,
};

// -- credentials -----------------------------------------------------------
out.credentials = {
  uidType: typeof process.getuid,
  euidType: typeof process.geteuid,
  gidType: typeof process.getgid,
  egidType: typeof process.getegid,
  groupsType: typeof process.getgroups,
  uidInteger: Number.isInteger(process.getuid()),
  uidEqualsEuid: process.getuid() === process.geteuid(),
  gidEqualsEgid: process.getgid() === process.getegid(),
  groupsIsArray: Array.isArray(process.getgroups()),
  groupsAllIntegers: process.getgroups().every((g) => Number.isInteger(g)),
  groupsSorted: (() => {
    const groups = process.getgroups();
    return groups.every((g, i) => i === 0 || groups[i - 1] <= g);
  })(),
};

// -- env -------------------------------------------------------------------
process.env.__PI_PROCESS_PROBE__ = "overlay";
out.env = {
  type: norm(process.env),
  pathIsString: typeof process.env.PATH === "string",
  overlayReadable: process.env.__PI_PROCESS_PROBE__ === "overlay",
  overlayKeys: Object.prototype.hasOwnProperty.call(process.env, "__PI_PROCESS_PROBE__"),
  afterDelete: (() => {
    delete process.env.__PI_PROCESS_PROBE__;
    return process.env.__PI_PROCESS_PROBE__ === undefined;
  })(),
  hasNoProtoKeys: !Object.prototype.hasOwnProperty.call(process.env, "hasOwnProperty"),
};

// -- events ----------------------------------------------------------------
const calls = [];
const handler = (value) => calls.push(value);
const onceHandler = () => calls.push("once");
out.events = {
  isEmitter: process instanceof EventEmitter,
  protoIsEmitterProto: Object.getPrototypeOf(process) === EventEmitter.prototype,
  onReturnsProcess: process.on("probe", handler) === process,
  hasListener: process.listeners("probe").includes(handler),
  listenerCount: process.listenerCount("probe"),
  eventNamesIncludeProbe: process.eventNames().includes("probe"),
  emitReturnsTrue: process.emit("probe", 1),
  emitRecorded: calls.join(","),
  emitMissingReturnsFalse: process.emit("probe-missing", 1),
  onceFiresOnce: (() => {
    calls.length = 0;
    process.once("probe-once", onceHandler);
    process.emit("probe-once");
    process.emit("probe-once");
    return calls.join(",");
  })(),
  offRemoves: (() => {
    calls.length = 0;
    process.off("probe", handler);
    process.emit("probe", 2);
    return calls.length === 0 && !process.listeners("probe").includes(handler);
  })(),
  removeListenerAlias: typeof process.removeListener === "function" && typeof process.addListener === "function",
  prependListenerType: typeof process.prependListener,
  removeAllListenersReturnsProcess:
    process.removeAllListeners("probe-once") === process && process.listenerCount("probe-once") === 0,
};

// -- warnings --------------------------------------------------------------
const warnings = [];
const warningHandler = (warning) => warnings.push({ name: warning && warning.name, message: warning && warning.message });
process.on("warning", warningHandler);
const emitWarningReturnsUndefined = process.emitWarning("probe warning", "DeprecationWarning") === undefined;
process.emitWarning("plain warning");
const codeWarning = new Error("coded");
codeWarning.name = "Warning";
process.emitWarning(codeWarning);
out.warnings = {
  returnsUndefined: emitWarningReturnsUndefined,
  captured: warnings,
  listenerCountAfter: process.listenerCount("warning") >= 1,
  offWarning: (() => {
    process.off("warning", warningHandler);
    return process.listenerCount("warning") === 0;
  })(),
};

// -- nextTick --------------------------------------------------------------
out.nextTick = await (async () => {
  const order = [];
  process.nextTick(() => order.push("tick"));
  Promise.resolve().then(() => order.push("promise"));
  // `setTimeout(…, 0)` and not `setImmediate`: this host has no global
  // `setImmediate` (it is `node:timers`' export only), and the probe has to
  // run verbatim on both runtimes.
  await new Promise((resolve) => setTimeout(resolve, 0));
  return {
    type: typeof process.nextTick,
    order: order.join(","),
    acceptsArgs: await new Promise((resolve) => process.nextTick((a, b) => resolve(`${a}${b}`), "x", "y")),
  };
})();

// -- builtin module lookup -------------------------------------------------
out.builtins = {
  getBuiltinModuleType: typeof process.getBuiltinModule,
  pathJoinIsFunction: typeof process.getBuiltinModule("node:path").join === "function",
  bareNameWorks: typeof process.getBuiltinModule("path").join === "function",
  unknownIsUndefined: process.getBuiltinModule("node:definitely-not-a-module") === undefined,
};

// -- stdout / stderr -------------------------------------------------------
out.standardStreams = {
  stdoutIsObject: typeof process.stdout === "object" && process.stdout !== null,
  stdoutWriteType: typeof process.stdout.write,
  stdoutIsTTYFalsy: !process.stdout.isTTY,
  stderrIsObject: typeof process.stderr === "object" && process.stderr !== null,
  stderrWriteType: typeof process.stderr.write,
  stderrIsTTYFalsy: !process.stderr.isTTY,
  stdinIsUndefined: process.stdin === undefined,
};

// -- exit / kill shape (never called: process.exit terminates Node) --------
out.exitShape = {
  exitType: typeof process.exit,
  killType: typeof process.kill,
};

export function __pi_process_differential() {
  return out;
}

console.log(JSON.stringify(__pi_process_differential(), null, 1));
