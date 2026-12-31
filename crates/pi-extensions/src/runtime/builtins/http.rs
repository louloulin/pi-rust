//! `node:http` — owned by Rust, with the Node-shaped server surface left in
//! one JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! The socket was always the hard part and is now [`crate::http_server`]:
//! `tiny_http` binds the port on the calling thread, one OS thread per
//! server accepts, and a parsed request crosses into JavaScript as a JSON
//! descriptor with the body base64-encoded. What the prelude owned was the
//! module object and the four Node classes, and that is what this file takes
//! over:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published, so a name that moves in one place and not the other
//!   is a boot failure rather than a runtime `undefined`);
//! * the `node:http` / `http` identity;
//! * the constant tables ([`constants_json`]), which are data rather than
//!   behaviour and so belong next to the object that publishes them.
//!
//! # Why the module object stays a JavaScript fragment
//!
//! Same mechanical reason as `fs` and `child_process`, and here it is also
//! the *only* place the request lifecycle can live. `IncomingMessage` and
//! `ServerResponse` are `EventEmitter` subclasses whose behaviour is
//! inseparable from what the handler writes — chunk order, `data`/`end`
//! timing, `headersSent`. The prototype chain is not what stands in the way.
//! The 0.12.2-era claim — that `rquickjs-core` could not graft one onto a
//! Rust value without first re-implementing `node:events`' listener
//! accounting — is stale; `Class::instance_proto` grafts the real
//! JavaScript chain, accounting included. The obstacle is the
//! `unsafe impl JsLifetime` that `JsClass` asks for against this crate's
//! `#![forbid(unsafe_code)]`.
//!
//! # The client half
//!
//! `http.get` / `http.request` are not implemented. The names are still
//! published, and they throw `ERR_PI_HTTP_CLIENT_UNSUPPORTED` on use, so
//! `import http from "node:http"` works and a handler that reaches for the
//! client gets a named error pointing at the `fetch` global — the same
//! `Capability::Http` axis. See `docs/NODE_BUILTINS.md`.

use super::VirtualModule;

/// `node:http` (and the bare `http` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:http",
    aliases: &["http"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:http` publishes, `default` excluded.
pub(crate) const EXPORTS: &[&str] = &[
    "createServer",
    "Server",
    "IncomingMessage",
    "ServerResponse",
    "Agent",
    "globalAgent",
    "ClientRequest",
    "OutgoingMessage",
    "STATUS_CODES",
    "METHODS",
    "maxHeaderSize",
    "maxIdleHTTPParsers",
    "setMaxIdleHTTPParsers",
    "validateHeaderName",
    "validateHeaderValue",
    "get",
    "request",
];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/http-module.js"),
    "\n})();\n"
);

/// Node's default `maxHeaderSize`, in bytes.
const MAX_HEADER_SIZE: u32 = 16 * 1024;

/// The constant tables the fragment publishes, as JSON.
///
/// This is a pure table, so it is served straight from the op table rather
/// than through a capability gate — there is nothing in it to withhold.
/// Node's `METHODS` list is the one from `lib/_http_server.js`: the
/// methods a request line may carry, not the verbs `http.METHODS` used to
/// mean (which were the ones `http.request` accepted as uppercase strings
/// plus a few aliases).
pub(crate) fn constants_json() -> serde_json::Value {
    serde_json::json!({
        "statusCodes": status_codes(),
        "methods": methods(),
        "maxHeaderSize": MAX_HEADER_SIZE,
    })
}

fn status_codes() -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    for (code, name) in [
        (100, "Continue"),
        (101, "SwitchingProtocols"),
        (102, "Processing"),
        (103, "EarlyHints"),
        (200, "OK"),
        (201, "Created"),
        (202, "Accepted"),
        (203, "NonAuthoritativeInformation"),
        (204, "NoContent"),
        (205, "ResetContent"),
        (206, "PartialContent"),
        (207, "MultiStatus"),
        (208, "AlreadyReported"),
        (226, "IMUsed"),
        (300, "MultipleChoices"),
        (301, "MovedPermanently"),
        (302, "Found"),
        (303, "SeeOther"),
        (304, "NotModified"),
        (305, "UseProxy"),
        (307, "TemporaryRedirect"),
        (308, "PermanentRedirect"),
        (400, "BadRequest"),
        (401, "Unauthorized"),
        (402, "PaymentRequired"),
        (403, "Forbidden"),
        (404, "NotFound"),
        (405, "MethodNotAllowed"),
        (406, "NotAcceptable"),
        (407, "ProxyAuthenticationRequired"),
        (408, "RequestTimeout"),
        (409, "Conflict"),
        (410, "Gone"),
        (411, "LengthRequired"),
        (412, "PreconditionFailed"),
        (413, "PayloadTooLarge"),
        (414, "URITooLong"),
        (415, "UnsupportedMediaType"),
        (416, "RangeNotSatisfiable"),
        (417, "ExpectationFailed"),
        (418, "IMATeapot"),
        (421, "MisdirectedRequest"),
        (422, "UnprocessableEntity"),
        (423, "Locked"),
        (424, "FailedDependency"),
        (425, "TooEarly"),
        (426, "UpgradeRequired"),
        (428, "PreconditionRequired"),
        (429, "TooManyRequests"),
        (431, "RequestHeaderFieldsTooLarge"),
        (451, "UnavailableForLegalReasons"),
        (500, "InternalServerError"),
        (501, "NotImplemented"),
        (502, "BadGateway"),
        (503, "ServiceUnavailable"),
        (504, "GatewayTimeout"),
        (505, "HTTPVersionNotSupported"),
        (506, "VariantAlsoNegotiates"),
        (507, "InsufficientStorage"),
        (508, "LoopDetected"),
        (509, "BandwidthLimitExceeded"),
        (510, "NotExtended"),
        (511, "NetworkAuthenticationRequired"),
    ] {
        map.insert(
            code.to_string(),
            serde_json::Value::String(name.to_string()),
        );
    }
    map
}

/// Node's `http.METHODS` — the methods a request line may carry, as a
/// flat array (it was a lowercase map before Node 12 and the array is what
/// current code sees).
fn methods() -> serde_json::Value {
    serde_json::json!([
        "ACL",
        "BIND",
        "CHECKOUT",
        "CONNECT",
        "COPY",
        "DELETE",
        "GET",
        "HEAD",
        "LINK",
        "LOCK",
        "M-SEARCH",
        "MERGE",
        "MKACTIVITY",
        "MKCALENDAR",
        "MKCOL",
        "MOVE",
        "NOTIFY",
        "OPTIONS",
        "PATCH",
        "POST",
        "PROPFIND",
        "PROPPATCH",
        "PURGE",
        "PUT",
        "QUERY",
        "REBIND",
        "REPORT",
        "SEARCH",
        "SOURCE",
        "SUBSCRIBE",
        "TRACE",
        "UNBIND",
        "UNLINK",
        "UNLOCK",
        "UNSUBSCRIBE"
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:"))
                    || INSTALL_SCRIPT.contains(&format!("{name}(")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 17);
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:http", "http"] {
            assert!(
                INSTALL_SCRIPT
                    .contains(&format!("globalThis.__pi_virtual_modules[\"{specifier}\"]")),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    /// The fragment may only reach the documented globals and the registry.
    /// A dependency on the prelude's lexical scope would be invisible here
    /// and a boot failure there.
    #[test]
    fn the_fragment_depends_only_on_documented_globals() {
        for allowed in [
            "__pi_node_call",
            "__pi_schedule",
            "__pi_virtual_modules",
            "host_http_listen",
            "host_http_respond",
            "host_http_close",
        ] {
            assert!(
                INSTALL_SCRIPT.contains(allowed),
                "the fragment does not use `{allowed}`"
            );
        }
        for forbidden in ["__pi_timer_handle", "makeAbortError", "require(", "import "] {
            assert!(
                !INSTALL_SCRIPT.contains(forbidden),
                "the fragment reaches `{forbidden}`, which it may not"
            );
        }
    }

    #[test]
    fn the_constant_tables_match_node() {
        let parsed = constants_json();
        let statuses = parsed["statusCodes"].as_object().unwrap();
        assert_eq!(statuses["200"], "OK");
        assert_eq!(statuses["404"], "NotFound");
        assert_eq!(statuses["503"], "ServiceUnavailable");
        assert_eq!(statuses.len(), 63);

        let methods = parsed["methods"].as_array().unwrap();
        assert!(methods.contains(&serde_json::json!("GET")));
        assert!(methods.contains(&serde_json::json!("M-SEARCH")));
        assert_eq!(methods.len(), 35);
        assert_eq!(parsed["maxHeaderSize"], MAX_HEADER_SIZE);
    }
}
