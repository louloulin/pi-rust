
// The `node:fs` buffer-I/O differential probe (plan P6d).
//
// Recorded on node v24.16.0 and replayed inside the host by
// `tests/fs_buffer_io.rs`. The same body runs in both, so every value in
// `fs_buffer_io_node.json` is something the host is asked the same question
// about.
//
// What is recorded and why:
//
// * the arity of the four names. This is not bookkeeping: node reports
//   **5** for `writeSync` and **6** for `write`, which is not what the
//   parameter list suggests (`writeSync(fd, data, offset, length,
//   position)` reads like four), and `.length` is readable by any
//   extension. Both were measured rather than assumed — the first guess
//   at `writeSync` being 3 was wrong.
// * the bytes each call actually moved, as hex. `readSync` returning 5 is
//   not evidence that it read *the right* 5, and a host that filled the
//   buffer and reported a count would pass a count-only gate.
// * the `position` asymmetry: `null` advances the file's own cursor while
//   a number seeks and does **not**. Reading the same three bytes twice
//   with `position: 0` is the observable form of that, and it is the rule
//   most likely to be "simplified" into a bug.
// * the error *codes* rather than the messages, for the same reason the
//   descriptor probe does it: `ERR_OUT_OF_RANGE` and `ERR_INVALID_ARG_TYPE`
//   are the contract, and node's internal wording is not.
// * the `writeSync` overload on the second argument's **type**, including
//   the case that is easiest to get wrong in either direction: an
//   encoding node does not know falls back to utf8 instead of throwing.
//
// Everything happens inside one scratch directory under the process's own
// cwd and is removed at the end, so the probe leaves nothing behind and
// two runs cannot collide.

import fs from "node:fs";
import path from "node:path";

const scratch = path.join(globalThis._pi_cwd ?? process.cwd(), ".fs-bufio-probe");

/** Run `fn`, folding either the value or the throwable into one shape. */
function attempt(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return {
      ok: false,
      code: error && error.code ? error.code : null,
      name: error && error.name ? error.name : null,
    };
  }
}

function write(name, text) {
  fs.writeFileSync(path.join(scratch, name), text);
  return path.join(scratch, name);
}

function fresh() {
  fs.rmSync(scratch, { recursive: true, force: true });
  fs.mkdirSync(scratch, { recursive: true });
}

export function probe() {
  fresh();
  const out = {};

  // -- arity --------------------------------------------------------------
  out.arity = {
    readSync: fs.readSync.length,
    writeSync: fs.writeSync.length,
    read: fs.read.length,
    write: fs.write.length,
  };

  // -- reading ------------------------------------------------------------
  {
    const file = write("read.txt", "ABCDEFGH");
    const fd = fs.openSync(file, "r");

    const basic = Buffer.alloc(5);
    out.readBasic = {
      count: fs.readSync(fd, basic, 0, 5, 0),
      hex: basic.toString("hex"),
    };

    // `null` uses the file's own cursor and advances it...
    const cursor = Buffer.alloc(3);
    out.readCursor = {
      first: fs.readSync(fd, cursor, 0, 3, null),
      firstHex: cursor.toString("hex"),
    };
    // ...and a number seeks without moving it, so this reads the same
    // three bytes a second time.
    const seeked = Buffer.alloc(3);
    out.readSeeked = {
      count: fs.readSync(fd, seeked, 0, 3, 0),
      hex: seeked.toString("hex"),
    };
    // `-1` is the other spelling of "use the cursor".
    const minusOne = Buffer.alloc(3);
    out.readMinusOne = { count: fs.readSync(fd, minusOne, 0, 3, -1) };

    // Past the end is a short read, not an error.
    const beyond = Buffer.alloc(4);
    out.readBeyondEof = { count: fs.readSync(fd, beyond, 0, 4, 100) };

    // Every view kind node accepts, at the same offset.
    out.readViews = {};
    for (const [label, make] of [
      ["uint8", () => new Uint8Array(4)],
      ["int8", () => new Int8Array(4)],
      ["float64", () => new Float64Array(4)],
      ["dataView", () => new DataView(new ArrayBuffer(4))],
    ]) {
      const view = make();
      fs.readSync(fd, view, 0, 4, 0);
      out.readViews[label] = Buffer.from(view.buffer, view.byteOffset, view.byteLength).toString("hex");
    }
    // A view onto the middle of its backing store: the window, not the
    // whole store, is what gets filled.
    {
      const backing = new Uint8Array(8);
      const window = new Uint8Array(backing.buffer, 4, 2);
      fs.readSync(fd, window, 0, 2, 0);
      out.readWindowedView = Buffer.from(backing).toString("hex");
    }

    // A bare ArrayBuffer is *not* a view, and node says so.
    out.readRejects = {
      string: attempt(() => fs.readSync(fd, "x", 0, 1, 0)),
      arrayBuffer: attempt(() => fs.readSync(fd, new ArrayBuffer(4), 0, 4, 0)),
      plainObject: attempt(() => fs.readSync(fd, {}, 0, 1, 0)),
    };

    // The argument-range rules, as code-or-ok.
    const scratchBuf = Buffer.alloc(16);
    out.readRanges = {
      offsetFractional: attempt(() => fs.readSync(fd, scratchBuf, 2.5, 2, 0)),
      offsetNegative: attempt(() => fs.readSync(fd, scratchBuf, -1, 2, 0)),
      lengthFractional: attempt(() => fs.readSync(fd, scratchBuf, 0, 2.5, 0)),
      lengthNegative: attempt(() => fs.readSync(fd, scratchBuf, 0, -1, 0)),
      positionFractional: attempt(() => fs.readSync(fd, scratchBuf, 0, 1, 1.5)),
      positionNegative: attempt(() => fs.readSync(fd, scratchBuf, 0, 1, -2)),
    };

    // The window rule: a non-empty window past the end throws, an *empty*
    // one does not. This is the asymmetry `storage_window` implements.
    const five = Buffer.alloc(5);
    out.readWindow = {
      zeroAtNine: attempt(() => fs.readSync(fd, five, 9, 0, 0)),
      oneAtNine: attempt(() => fs.readSync(fd, five, 9, 1, 0)),
    };

    // The three-argument form, whose third argument is an options object.
    const options = Buffer.alloc(4);
    out.readOptionsForm = {
      withOptions: fs.readSync(fd, options, { offset: 0, length: 4, position: 0 }),
      hex: options.toString("hex"),
      withNumber: attempt(() => fs.readSync(fd, Buffer.alloc(4), 0)),
    };

    // A descriptor this host never issued. `read`, not `readSync`, is the
    // syscall node names.
    out.readBadFd = attempt(() => fs.readSync(999999, Buffer.alloc(4), 0, 4, 0));

    fs.closeSync(fd);
  }

  // -- writing ------------------------------------------------------------
  {
    // Each case starts from an empty file so the hex below is exactly
    // what this call wrote and nothing else.
    const over = (data, ...rest) => {
      const file = write("write.bin", "");
      const fd = fs.openSync(file, "r+");
      try {
        const count = fs.writeSync(fd, data, ...rest);
        return { count: count, hex: fs.readFileSync(file).toString("hex") };
      } finally {
        fs.closeSync(fd);
      }
    };

    // The overload: a string's third argument is a *position* and its
    // fourth an *encoding*; a buffer's are an *offset* and a *length*.
    out.writeString = over("Z");
    out.writeStringAtZero = over("Z", 0);
    out.writeStringAtThree = over("Z", 3);
    out.writeHex = over("ab", null, "hex");
    out.writeBase64 = over("YWJj", null, "base64");
    // An encoding node does not know is not an error: it falls back to
    // utf8, so this writes `6162` rather than throwing.
    out.writeUnknownEncoding = over("ab", null, "bogus-encoding");
    out.writeUtf16le = over("ab", null, "utf16le");
    out.writeLatin1 = over("é", null, "latin1");
    // Extra arguments past the encoding are ignored.
    out.writeExtraArgs = over("ab", null, "utf8", 5, 99);

    // The buffer half, including the two- and three-argument forms.
    out.writeBuffer = over(Buffer.from("XYZW"), 1, 2);
    out.writeBufferFrom = over(Buffer.from("XY"), 1);
    out.writeBufferWhole = over(Buffer.from("XY"));
    out.writeBufferNullOffset = over(Buffer.from("XY"), null, 1);
    out.writeBufferZeroLength = over(Buffer.alloc(4), 0, 0, null);
    out.writeBufferAt = over(Buffer.from("Q"), 0, 1, 0);

    out.writeRejects = {
      number: attempt(() => over(123)),
      object: attempt(() => over({})),
      offsetNegative: attempt(() => over(Buffer.alloc(4), -1, 1, null)),
      lengthNegative: attempt(() => over(Buffer.alloc(4), 0, -1, null)),
    };

    // Writing to a descriptor opened read-only.
    const file = write("readonly.txt", "abc");
    const ro = fs.openSync(file, "r");
    out.writeReadOnlyFd = attempt(() => fs.writeSync(ro, "x"));
    fs.closeSync(ro);

    out.writeBadFd = attempt(() => fs.writeSync(999999, "x"));
  }

  // -- the callback forms -------------------------------------------------
  //
  // Recorded through a promise so the ordering is deterministic, and the
  // callback's *arity of arguments* is part of the contract: `read`'s
  // third argument is the caller's own buffer object, which a host that
  // returned a fresh one would not satisfy.
  out.callbacks = {};
  return (async () => {
    const file = write("cb.txt", "ABCDEFGH");

    await new Promise((resolve) => {
      const fd = fs.openSync(file, "r");
      const buffer = Buffer.alloc(4);
      const capture = function (...args) {
        out.callbacks.read = {
          arity: args.length,
          error: args[0] ? args[0].code : null,
          bytesRead: args[1],
          sameBuffer: args[2] === buffer,
          hex: Buffer.from(args[2] || []).toString("hex"),
        };
        // The four-argument shorthand node-pty uses.
        fs.write(fd, "ZZ", function (...args) {
          // `...args` rather than named parameters so the *arity* is
          // recorded: node's write callback takes three arguments, and
          // hard-coding that in the probe would make the host's arity
          // untested.
          out.callbacks.writeShorthand = {
            arity: args.length,
            error: args[0] ? args[0].code : null,
            written: args[1] === undefined ? null : args[1],
            sameData: args[2] === "ZZ",
          };
          fs.closeSync(fd);
          resolve();
        });
      };
      fs.read(fd, buffer, 0, 4, 0, capture);
    });

    await new Promise((resolve) => {
      const file2 = write("cb2.bin", "");
      const fd = fs.openSync(file2, "r+");
      const data = Buffer.from("QQQQ");
      fs.write(fd, data, 1, 2, null, function (...args) {
        out.callbacks.writeFull = {
          arity: args.length,
          error: args[0] ? args[0].code : null,
          written: args[1] === undefined ? null : args[1],
          sameData: args[2] === data,
          hex: fs.readFileSync(file2).toString("hex"),
        };
        fs.closeSync(fd);
        resolve();
      });
    });

    fs.rmSync(scratch, { recursive: true, force: true });
    return out;
  })();
}
