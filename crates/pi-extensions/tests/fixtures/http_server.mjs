// A `node:http` callback server, driven by the `node_http.rs` tests in two
// steps: `listen` binds and returns the port, `collect` closes and reports
// what the handler saw. Two steps rather than one because the client is on
// the Rust side of the test, and a single tool call would have to be
// awaiting the request it is supposed to have already answered.

import http from "node:http";
import { Buffer } from "node:buffer";

const seen = [];
let server = null;

const answer = (req, res) => {
  const chunks = [];
  req.on("data", (chunk) => chunks.push(chunk));
  req.on("end", () => {
    seen.push({
      method: req.method,
      url: req.url,
      httpVersion: req.httpVersion,
      host: req.headers.host,
      contentType: req.headers["content-type"],
      contentLength: req.headers["content-length"],
      cookie: req.headers.cookie,
      remoteAddress: typeof req.socket.remoteAddress,
      rawHeaders: req.rawHeaders,
      complete: req.complete,
      body: Buffer.concat(chunks).toString("utf8"),
    });

    if (req.url === "/json") {
      res.writeHead(201, { "content-type": "application/json" });
      res.setHeader("x-trace", "one");
      res.appendHeader("x-trace", "two");
      res.appendHeader("set-cookie", "a=1");
      res.appendHeader("set-cookie", "b=2");
      res.end(JSON.stringify({ ok: true, seen: seen.length }));
      return;
    }

    if (req.url === "/write") {
      res.statusCode = 202;
      res.setHeader("x-early", "yes");
      res.write("first ");
      res.write("second");
      res.end("third");
      return;
    }

    if (req.url === "/headers") {
      res.statusCode = 200;
      res.setHeader("Content-Type", "text/plain");
      res.setHeader("x-gone", "temporary");
      res.removeHeader("x-gone");
      // Registered before `end`, because `end` emits `finish` synchronously
      // once the host has the response -- an extension that wants the
      // post-end state has to be listening first, here as in Node.
      res.on("finish", () => {
        seen.push("headers-route-finished=" + res.headersSent + "," + res.finished);
      });
      // The state is read *before* `end`, so `headersSent` is still false
      // here -- the same as Node, where the flag flips inside `end()`.
      res.end(JSON.stringify({
        names: res.getHeaderNames(),
        contentType: res.getHeader("content-type"),
        hasGone: res.hasHeader("x-gone"),
        sent: res.headersSent,
        finished: res.finished,
      }));
      return;
    }

    if (req.url === "/echo") {
      res.statusCode = 200;
      res.end(Buffer.concat(chunks));
      return;
    }

    res.statusCode = 200;
    res.setHeader("content-type", "text/plain");
    res.end("hello " + req.method + " " + req.url);
  });
};

const text = (value) => ({ content: [{ type: "text", text: "ok" }], details: value });

export default function (pi) {
  pi.registerTool({
    name: "listen",
    label: "listen",
    description: "starts the callback server on an ephemeral port",
    parameters: { type: "object", properties: {} },
    execute: () => {
      server = http.createServer(answer);
      return new Promise((resolve) => {
        server.on("error", (error) => resolve({ isError: true, details: { code: error.code, message: error.message } }));
        server.listen(0, "127.0.0.1", () => {
          resolve(text({ port: server.address().port, family: server.address().family }));
        });
      });
    },
  });

  pi.registerTool({
    name: "collect",
    label: "collect",
    description: "closes the server and reports what the handler saw",
    parameters: { type: "object", properties: {} },
    execute: () => {
      if (server === null) return text({ seen: [] });
      return new Promise((resolve) => {
        server.close(() => resolve(text({ seen, closed: true })));
      });
    },
  });

  pi.registerTool({
    name: "inspect",
    label: "inspect",
    description: "reports the published shape of node:http",
    parameters: { type: "object", properties: {} },
    execute: () => {
      const codeOf = (fn) => {
        try {
          fn();
          return null;
        } catch (error) {
          return { code: error.code, message: error.message };
        }
      };
      const bare = http.validateHeaderName("x-ok");
      return text({
        keys: Object.keys(http),
        createServerIsFunction: typeof http.createServer === "function",
        classes: ["Server", "IncomingMessage", "ServerResponse", "Agent", "ClientRequest", "OutgoingMessage"].map(
          (name) => [name, typeof http[name]],
        ),
        notFound: http.STATUS_CODES[404],
        moved: http.STATUS_CODES[301],
        methodsAreArray: Array.isArray(http.METHODS),
        methodCount: http.METHODS.length,
        hasGet: http.METHODS.includes("GET"),
        maxHeaderSize: http.maxHeaderSize,
        maxIdleHTTPParsers: http.maxIdleHTTPParsers,
        validName: bare,
        badName: codeOf(() => http.validateHeaderName("bad name")),
        badValue: codeOf(() => http.validateHeaderValue("x", "a\nb")),
        clientGet: codeOf(() => http.get("http://127.0.0.1/nowhere")),
        clientRequest: codeOf(() => http.request("http://127.0.0.1/nowhere")),
        agent: codeOf(() => new http.Agent()),
        clientRequestCtor: codeOf(() => new http.ClientRequest({})),
        outgoingMessage: codeOf(() => new http.OutgoingMessage()),
        globalAgent: codeOf(() => http.globalAgent.options),
      });
    },
  });

}
