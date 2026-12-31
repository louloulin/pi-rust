//! Frame links — port of `packages/chord/src/link.ts`.
//!
//! A [`Link`] is an ordered (FIFO), bidirectional frame channel between two
//! hosts. [`TransportLink`] holds the shared plumbing (receive queue, close
//! handlers, `bye`); a [`Transport`] implements `transmit` and `shutdown`.
//! Transports here: [`MemoryLink`] (tests), [`IpcLink`] and [`WebSocketLink`].
//! The last two do not own a socket or a pipe: the I/O crate that does feeds
//! their `handle_*` methods and implements [`IpcChannel`] / [`WebSocketLike`]
//! for sending, which keeps this crate free of I/O.
//!
//! Payload packing is a transport optimisation, invisible above the links. A
//! frame payload (call `args`, result or state `value`) whose JSON exceeds
//! [`PACK_THRESHOLD`] characters is deflated (raw deflate, level 1). Object
//! transports carry it as `z: [field, base64]`; WebSockets as a binary message
//! `[envelope length: u32 BE][envelope JSON with z: field][deflated payload]`.
//! The formats are the TypeScript ones, so Rust and TypeScript hosts can talk.
//!
//! Deviations from upstream:
//!
//! * Upstream relays a packed payload unread (`Packed`) and only the host that
//!   uses it inflates. Here every receiver inflates on arrival; a relay then
//!   re-deflates. The bytes on the wire are the same, relays pay CPU.
//! * [`MemoryLink`] delivers through a per-thread task queue ([`defer`])
//!   instead of promise microtasks: delivery is FIFO per direction and never
//!   happens inside the sender's call. Whoever drives the host calls
//!   [`settle`] to run it.
//! * A received frame that fails [`parse_frame`] closes the link with
//!   `protocol error`. Upstream's link only checks `t` and its connection
//!   rejects the rest; one check here covers both.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::rc::{Rc, Weak};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde_json::{Map, Value};

use super::wire::{frame_to_value, parse_frame, Frame};

/// Payloads whose JSON is longer than this many characters are deflated.
pub const PACK_THRESHOLD: usize = 64 * 1024;

type FrameHandler = Rc<dyn Fn(Frame)>;
type CloseHandler = Rc<dyn Fn(&str)>;

/// An ordered (FIFO), bidirectional frame channel between two hosts.
pub trait Link {
    /// Whether the link ended.
    fn closed(&self) -> bool;
    /// Returns the size of the encoded frame as sent (JSON text length, or
    /// bytes of a packed message) when the transport knows it. Flow control
    /// counts these sizes; frames without one count as zero.
    fn send(&self, frame: &Frame) -> Option<usize>;
    /// Sets the single receiver. Frames that arrived earlier are queued.
    fn receive(&self, handler: Rc<dyn Fn(Frame)>);
    /// Called once when the link ends (at once if it already has).
    fn on_close(&self, handler: Rc<dyn Fn(&str)>);
    /// Closes both ends: the peer gets a `bye`.
    fn close(&self, reason: &str);
}

/// What a transport implements; [`TransportLink`] does the rest.
pub trait Transport {
    /// Sends one frame; returns its encoded size when known.
    fn transmit(&self, frame: &Frame) -> Option<usize>;
    /// Releases the underlying channel. Called once.
    fn shutdown(&self);
}

/// Shared plumbing: receive queue, close handlers, `bye`.
pub struct TransportLink<T: Transport> {
    transport: T,
    handler: RefCell<Option<FrameHandler>>,
    queue: RefCell<Vec<Frame>>,
    close_handlers: RefCell<Vec<CloseHandler>>,
    closed: Cell<bool>,
}

impl<T: Transport> TransportLink<T> {
    /// A link over `transport`.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            handler: RefCell::new(None),
            queue: RefCell::new(Vec::new()),
            close_handlers: RefCell::new(Vec::new()),
            closed: Cell::new(false),
        }
    }

    /// The transport.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Delivers a parsed frame from the transport.
    pub fn deliver(&self, frame: Frame) {
        if self.closed.get() {
            return;
        }
        if let Frame::Bye { reason } = &frame {
            self.ended(reason.as_deref().unwrap_or("peer closed"));
            return;
        }
        let handler = self.handler.borrow().clone();
        match handler {
            Some(handler) => handler(frame),
            None => self.queue.borrow_mut().push(frame),
        }
    }

    /// Marks the link closed (the transport ended) and notifies once.
    pub fn ended(&self, reason: &str) {
        if self.closed.replace(true) {
            return;
        }
        self.queue.borrow_mut().clear();
        self.transport.shutdown();
        let handlers: Vec<CloseHandler> = self.close_handlers.borrow_mut().drain(..).collect();
        for handler in handlers {
            handler(reason);
        }
    }
}

impl<T: Transport> Link for TransportLink<T> {
    fn closed(&self) -> bool {
        self.closed.get()
    }

    fn send(&self, frame: &Frame) -> Option<usize> {
        if self.closed.get() {
            return None;
        }
        self.transport.transmit(frame)
    }

    fn receive(&self, handler: Rc<dyn Fn(Frame)>) {
        *self.handler.borrow_mut() = Some(Rc::clone(&handler));
        let queued: Vec<Frame> = self.queue.borrow_mut().drain(..).collect();
        for frame in queued {
            handler(frame);
        }
    }

    fn on_close(&self, handler: Rc<dyn Fn(&str)>) {
        if self.closed.get() {
            handler("closed");
        } else {
            self.close_handlers.borrow_mut().push(handler);
        }
    }

    fn close(&self, reason: &str) {
        if self.closed.get() {
            return;
        }
        // The transport may already be gone: a failed `bye` is not an error.
        self.transport.transmit(&Frame::Bye {
            reason: Some(reason.to_owned()),
        });
        self.ended(reason);
    }
}

// ─── deferred delivery ───────────────────────────────────────────────────────

type Task = Box<dyn FnOnce()>;

thread_local! {
    static DEFERRED: RefCell<VecDeque<Task>> = const { RefCell::new(VecDeque::new()) };
    static DRAINING: Cell<bool> = const { Cell::new(false) };
}

/// Queues `task` for [`settle`]. Delivery never happens inside the sender's
/// call: it waits for the next `settle`, as JavaScript promise microtasks wait
/// for the caller to return.
pub fn defer(task: impl FnOnce() + 'static) {
    DEFERRED.with(|queue| queue.borrow_mut().push_back(Box::new(task)));
}

/// Runs deferred tasks, and those they defer, in FIFO order until none is
/// left. Re-entrant calls return at once: the outer call does the work.
pub fn settle() {
    if DRAINING.with(Cell::get) {
        return;
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            DRAINING.with(|draining| draining.set(false));
        }
    }
    DRAINING.with(|draining| draining.set(true));
    let _done = Done;
    while let Some(next) = DEFERRED.with(|queue| queue.borrow_mut().pop_front()) {
        next();
    }
}

// ─── payload packing ─────────────────────────────────────────────────────────

/// The payload field of a frame (`args` of `call`, `value` of `result` and
/// `state`), when it has one that is present.
fn payload_field(frame: &Map<String, Value>) -> Option<&'static str> {
    let field = match frame.get("t")?.as_str()? {
        "call" => "args",
        "result" | "state" => "value",
        _ => return None,
    };
    frame.contains_key(field).then_some(field)
}

fn deflate(json: &str) -> Vec<u8> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(1));
    // Writing to a Vec cannot fail.
    let _ = encoder.write_all(json.as_bytes());
    encoder.finish().unwrap_or_default()
}

fn inflate(bytes: &[u8]) -> Result<Value, String> {
    let mut text = String::new();
    DeflateDecoder::new(bytes)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    serde_json::from_str(&text).map_err(|error| error.to_string())
}

fn pack_threshold_exceeded(json: &str) -> bool {
    json.encode_utf16().count() > PACK_THRESHOLD
}

/// For object transports (IPC, memory): a packed payload travels as
/// `z: [field, base64]`.
pub fn pack_object(frame: &Frame, compress: bool) -> Value {
    let mut value = frame_to_value(frame);
    let Value::Object(map) = &mut value else {
        return value;
    };
    let Some(field) = payload_field(map) else {
        return value;
    };
    if !compress {
        return value;
    }
    let json = serde_json::to_string(&map[field]).unwrap_or_default();
    if !pack_threshold_exceeded(&json) {
        return value;
    }
    map.remove(field);
    map.insert(
        "z".into(),
        Value::Array(vec![
            Value::String(field.into()),
            Value::String(STANDARD.encode(deflate(&json))),
        ]),
    );
    value
}

/// Why a received message is not a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolError(pub String);

fn payload_name(name: &str) -> Option<&'static str> {
    match name {
        "args" => Some("args"),
        "value" => Some("value"),
        _ => None,
    }
}

/// The frame of a received object message, inflating a packed payload.
pub fn unpack_object(message: &Value) -> Result<Frame, ProtocolError> {
    let mut message = message.clone();
    if let Value::Object(map) = &mut message {
        if let Some(z) = map.remove("z") {
            let (field, data) = match z.as_array().map(Vec::as_slice) {
                Some([Value::String(field), Value::String(data)]) => (field, data),
                _ => return Err(ProtocolError("bad packed payload".into())),
            };
            let field =
                payload_name(field).ok_or_else(|| ProtocolError("bad packed payload".into()))?;
            let bytes = STANDARD
                .decode(data)
                .map_err(|_| ProtocolError("bad packed payload".into()))?;
            map.insert(field.into(), inflate(&bytes).map_err(ProtocolError)?);
        }
    }
    parse_frame(&message).ok_or_else(|| ProtocolError("not a frame".into()))
}

/// A WebSocket message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsMessage {
    /// A JSON frame.
    Text(String),
    /// A frame with a packed payload.
    Binary(Vec<u8>),
}

impl WsMessage {
    /// Encoded size: characters of text, bytes of binary.
    pub fn size(&self) -> usize {
        match self {
            Self::Text(text) => text.encode_utf16().count(),
            Self::Binary(bytes) => bytes.len(),
        }
    }
}

/// For WebSockets: a frame with a packed payload is a binary message, any
/// other frame is text.
pub fn pack_message(frame: &Frame, compress: bool) -> WsMessage {
    let mut value = frame_to_value(frame);
    let Value::Object(map) = &mut value else {
        return WsMessage::Text(value.to_string());
    };
    let Some(field) = payload_field(map) else {
        return WsMessage::Text(value.to_string());
    };
    let json = serde_json::to_string(&map[field]).unwrap_or_default();
    if !compress || !pack_threshold_exceeded(&json) {
        return WsMessage::Text(value.to_string());
    }
    map.remove(field);
    map.insert("z".into(), Value::String(field.into()));
    let head = Value::Object(map.clone()).to_string().into_bytes();
    let payload = deflate(&json);
    let mut message = Vec::with_capacity(4 + head.len() + payload.len());
    message.extend_from_slice(&(head.len() as u32).to_be_bytes());
    message.extend_from_slice(&head);
    message.extend_from_slice(&payload);
    WsMessage::Binary(message)
}

/// A split binary message: envelope, payload field, deflated payload.
type Split<'a> = (Map<String, Value>, &'static str, &'a [u8]);

fn split_message(data: &[u8]) -> Result<Split<'_>, ProtocolError> {
    let bad = |what: &str| ProtocolError(what.into());
    let length = data
        .get(..4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
        .ok_or_else(|| bad("bad envelope"))?;
    let head = data.get(4..4 + length).ok_or_else(|| bad("bad envelope"))?;
    let Value::Object(mut envelope) =
        serde_json::from_slice(head).map_err(|_| bad("bad envelope"))?
    else {
        return Err(bad("bad envelope"));
    };
    let field = envelope
        .remove("z")
        .and_then(|z| z.as_str().and_then(payload_name))
        .ok_or_else(|| bad("bad packed payload"))?;
    Ok((envelope, field, &data[4 + length..]))
}

/// The text frame of a binary (packed) WebSocket message, inflated: for a
/// transport that relays text frames only.
pub fn inflate_message(data: &[u8]) -> Result<String, ProtocolError> {
    let (mut envelope, field, bytes) = split_message(data)?;
    envelope.insert(field.into(), inflate(bytes).map_err(ProtocolError)?);
    Ok(Value::Object(envelope).to_string())
}

fn parse_text(data: &str) -> Result<Frame, ProtocolError> {
    let value: Value =
        serde_json::from_str(data).map_err(|_| ProtocolError("not a frame".into()))?;
    unpack_object(&value)
}

// ─── memory ──────────────────────────────────────────────────────────────────

/// One end of an in-memory link pair.
pub struct MemoryTransport {
    peer: RefCell<Weak<MemoryLink>>,
    severed: Rc<Cell<bool>>,
}

/// An in-memory link end (tests).
pub type MemoryLink = TransportLink<MemoryTransport>;

impl Transport for MemoryTransport {
    fn transmit(&self, frame: &Frame) -> Option<usize> {
        if self.severed.get() {
            return None;
        }
        // A JSON round trip detaches the frame, as a real transport would.
        let data = pack_object(frame, true).to_string();
        let size = data.encode_utf16().count();
        let peer = self.peer.borrow().clone();
        let severed = Rc::clone(&self.severed);
        defer(move || {
            if severed.get() {
                return;
            }
            if let Some(peer) = peer.upgrade() {
                match parse_text(&data) {
                    Ok(frame) => peer.deliver(frame),
                    Err(_) => peer.close("protocol error"),
                }
            }
        });
        Some(size)
    }

    fn shutdown(&self) {
        let peer = self.peer.borrow().clone();
        defer(move || {
            if let Some(peer) = peer.upgrade() {
                peer.ended("peer closed");
            }
        });
    }
}

impl MemoryLink {
    /// Simulates a dead network: frames are dropped silently in both
    /// directions and no close is signalled.
    pub fn sever(&self) {
        self.transport().severed.set(true);
    }
}

/// Two connected in-memory links (tests).
pub fn memory_link_pair() -> (Rc<MemoryLink>, Rc<MemoryLink>) {
    let severed = Rc::new(Cell::new(false));
    let make = || {
        Rc::new(TransportLink::new(MemoryTransport {
            peer: RefCell::new(Weak::new()),
            severed: Rc::clone(&severed),
        }))
    };
    let a = make();
    let b = make();
    *a.transport().peer.borrow_mut() = Rc::downgrade(&b);
    *b.transport().peer.borrow_mut() = Rc::downgrade(&a);
    (a, b)
}

// ─── IPC ─────────────────────────────────────────────────────────────────────

/// A Node-style IPC channel to the peer process. The I/O crate implements it
/// and calls [`IpcLink::handle_message`] / [`IpcLink::handle_disconnect`].
pub trait IpcChannel {
    /// Whether the channel is connected.
    fn connected(&self) -> bool;
    /// Sends a message; `on_sent` gets the failure of a broken pipe (`EPIPE`)
    /// instead of an unhandled error.
    fn send(&self, message: Value, on_sent: Box<dyn FnOnce(Option<String>)>);
}

/// Chord frames on an IPC channel are wrapped as `{ chord2: frame }`; other
/// messages (control) pass by.
pub struct IpcTransport {
    channel: Rc<dyn IpcChannel>,
    link: RefCell<Weak<IpcLink>>,
}

/// A link over an IPC channel. Both ends are processes of one application, so
/// large payloads are packed both ways; no sizes are reported, so the link is
/// not windowed.
pub type IpcLink = TransportLink<IpcTransport>;

impl Transport for IpcTransport {
    fn transmit(&self, frame: &Frame) -> Option<usize> {
        if self.channel.connected() {
            let link = self.link.borrow().clone();
            let message = serde_json::json!({ "chord2": pack_object(frame, true) });
            // A write can fail after the peer exited and before `disconnect`
            // is reported. The peer is gone either way: the link ends.
            self.channel.send(
                message,
                Box::new(move |error| {
                    if let (Some(error), Some(link)) = (error, link.upgrade()) {
                        link.ended(&format!("ipc send failed: {error}"));
                    }
                }),
            );
        }
        None
    }

    fn shutdown(&self) {}
}

/// An IPC link over `channel`.
pub fn ipc_link(channel: Rc<dyn IpcChannel>) -> Rc<IpcLink> {
    let link = Rc::new(TransportLink::new(IpcTransport {
        channel,
        link: RefCell::new(Weak::new()),
    }));
    *link.transport().link.borrow_mut() = Rc::downgrade(&link);
    link
}

impl IpcLink {
    /// Feed a message received on the channel. Messages that are not Chord
    /// frames pass by.
    pub fn handle_message(&self, message: &Value) {
        let Some(frame) = message.get("chord2") else {
            return;
        };
        match unpack_object(frame) {
            Ok(frame) => self.deliver(frame),
            Err(_) => self.close("protocol error"),
        }
    }

    /// The channel disconnected.
    pub fn handle_disconnect(&self) {
        self.ended("ipc disconnected");
    }
}

// ─── WebSocket ───────────────────────────────────────────────────────────────

/// `readyState` values of a WebSocket.
pub const WS_OPEN: u8 = 1;

/// The WHATWG WebSocket surface. The I/O crate implements it and calls
/// [`WebSocketLink::handle_open`], [`handle_message`](WebSocketLink::handle_message)
/// and [`handle_close`](WebSocketLink::handle_close).
pub trait WebSocketLike {
    /// 0 connecting, 1 open, 2 closing, 3 closed.
    fn ready_state(&self) -> u8;
    /// Sends one message.
    fn send(&self, message: WsMessage);
    /// Closes the socket.
    fn close(&self, code: u16);
}

/// Options of a WebSocket link.
#[derive(Clone, Copy, Debug)]
pub struct WebSocketLinkOptions {
    /// Deflate large payloads of outgoing frames (default false; the server's
    /// side of client sockets).
    pub compress: bool,
    /// Accept packed (binary) frames from the peer (default true; false for a
    /// server's untrusted clients).
    pub accept_packed: bool,
}

impl Default for WebSocketLinkOptions {
    fn default() -> Self {
        Self {
            compress: false,
            accept_packed: true,
        }
    }
}

/// WebSocket transport.
pub struct WebSocketTransport {
    socket: Rc<dyn WebSocketLike>,
    compress: bool,
    accept_packed: bool,
    outbox: RefCell<Vec<WsMessage>>,
}

/// A link over a WebSocket.
pub type WebSocketLink = TransportLink<WebSocketTransport>;

impl Transport for WebSocketTransport {
    fn transmit(&self, frame: &Frame) -> Option<usize> {
        let message = pack_message(frame, self.compress);
        let size = message.size();
        if self.socket.ready_state() == WS_OPEN {
            self.socket.send(message);
        } else {
            self.outbox.borrow_mut().push(message);
        }
        Some(size)
    }

    fn shutdown(&self) {
        self.outbox.borrow_mut().clear();
        if self.socket.ready_state() <= WS_OPEN {
            self.socket.close(1000);
        }
    }
}

/// A WebSocket link over `socket`. Frames sent before the socket opens are
/// queued.
pub fn web_socket_link(
    socket: Rc<dyn WebSocketLike>,
    options: WebSocketLinkOptions,
) -> WebSocketLink {
    TransportLink::new(WebSocketTransport {
        socket,
        compress: options.compress,
        accept_packed: options.accept_packed,
        outbox: RefCell::new(Vec::new()),
    })
}

impl WebSocketLink {
    /// The socket opened: flush what was queued.
    pub fn handle_open(&self) {
        let queued: Vec<WsMessage> = self.transport().outbox.borrow_mut().drain(..).collect();
        for message in queued {
            self.transport().socket.send(message);
        }
    }

    /// A message arrived.
    pub fn handle_message(&self, message: &WsMessage) {
        let parsed = match message {
            WsMessage::Text(text) => parse_text(text),
            WsMessage::Binary(bytes) => {
                if !self.transport().accept_packed {
                    Err(ProtocolError("packed frames are not accepted".into()))
                } else {
                    split_message(bytes).and_then(|(mut envelope, field, payload)| {
                        envelope.insert(field.into(), inflate(payload).map_err(ProtocolError)?);
                        parse_frame(&Value::Object(envelope))
                            .ok_or_else(|| ProtocolError("not a frame".into()))
                    })
                }
            }
        };
        match parsed {
            Ok(frame) => self.deliver(frame),
            Err(_) => self.close("protocol error"),
        }
    }

    /// The socket closed.
    pub fn handle_close(&self) {
        self.ended("socket closed");
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ping(n: i64) -> Frame {
        Frame::Ping { n }
    }

    fn collect(link: &Rc<MemoryLink>) -> Rc<RefCell<Vec<Frame>>> {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        link.receive(Rc::new(move |frame| sink.borrow_mut().push(frame)));
        seen
    }

    fn big_result(len: usize) -> Frame {
        Frame::Result {
            id: 1,
            value: Some(Value::String("x".repeat(len))),
            error: None,
        }
    }

    #[test]
    fn memory_links_deliver_in_order_and_after_the_send() {
        let (a, b) = memory_link_pair();
        let seen = collect(&b);
        a.send(&ping(1));
        a.send(&ping(2));
        assert!(seen.borrow().is_empty(), "nothing is delivered inside send");
        settle();
        assert_eq!(*seen.borrow(), [ping(1), ping(2)]);
    }

    #[test]
    fn frames_that_arrive_before_a_receiver_are_queued() {
        let (a, b) = memory_link_pair();
        a.send(&ping(1));
        a.send(&ping(2));
        settle();
        let seen = collect(&b);
        assert_eq!(*seen.borrow(), [ping(1), ping(2)]);
    }

    #[test]
    fn close_tells_the_peer_with_a_bye() {
        let (a, b) = memory_link_pair();
        let reasons = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&reasons);
        b.on_close(Rc::new(move |reason| {
            sink.borrow_mut().push(reason.to_owned())
        }));
        let own = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&own);
        a.on_close(Rc::new(move |reason| {
            sink.borrow_mut().push(reason.to_owned())
        }));
        a.close("done");
        assert!(a.closed() && !b.closed(), "the peer learns after settle");
        settle();
        assert!(b.closed());
        assert_eq!(*reasons.borrow(), ["done"]);
        assert_eq!(*own.borrow(), ["done"]);
        assert_eq!(a.send(&ping(1)), None, "a closed link sends nothing");
        let late = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&late);
        a.on_close(Rc::new(move |reason| {
            sink.borrow_mut().push(reason.to_owned())
        }));
        assert_eq!(*late.borrow(), ["closed"]);
    }

    #[test]
    fn a_severed_link_drops_frames_without_closing() {
        let (a, b) = memory_link_pair();
        let seen = collect(&b);
        a.send(&ping(1));
        a.sever();
        assert_eq!(a.send(&ping(2)), None);
        b.send(&ping(3));
        settle();
        assert!(
            seen.borrow().is_empty(),
            "frames sent before sever are dropped too"
        );
        assert!(!a.closed() && !b.closed());
    }

    #[test]
    fn large_payloads_are_packed_and_round_trip() {
        let frame = big_result(PACK_THRESHOLD + 10);
        let packed = pack_object(&frame, true);
        assert!(packed.get("value").is_none());
        assert_eq!(packed["z"][0], "value");
        assert_eq!(unpack_object(&packed).unwrap(), frame);
        assert!(pack_object(&frame, false).get("value").is_some());
        let small = big_result(10);
        assert!(pack_object(&small, true).get("z").is_none());

        let (a, b) = memory_link_pair();
        let seen = collect(&b);
        let size = a.send(&frame).unwrap();
        settle();
        assert!(size < PACK_THRESHOLD, "deflated: {size}");
        assert_eq!(*seen.borrow(), [frame]);
    }

    #[test]
    fn websocket_messages_pack_as_binary_with_a_length_prefixed_envelope() {
        let frame = Frame::Call {
            id: 1,
            hold: 1,
            member: "m".into(),
            args: Some(Value::String("y".repeat(PACK_THRESHOLD + 1))),
            root: None,
        };
        let message = pack_message(&frame, true);
        let WsMessage::Binary(bytes) = &message else {
            panic!("expected binary");
        };
        let length = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let envelope: Value = serde_json::from_slice(&bytes[4..4 + length]).unwrap();
        assert_eq!(envelope["z"], "args");
        assert!(envelope.get("args").is_none());
        let text = inflate_message(bytes).unwrap();
        assert_eq!(
            parse_frame(&serde_json::from_str(&text).unwrap()).unwrap(),
            frame
        );
        assert!(matches!(pack_message(&frame, false), WsMessage::Text(_)));
        assert!(matches!(pack_message(&ping(1), true), WsMessage::Text(_)));
    }

    struct FakeSocket {
        state: Cell<u8>,
        sent: RefCell<Vec<WsMessage>>,
        closed_with: Cell<Option<u16>>,
    }

    impl WebSocketLike for FakeSocket {
        fn ready_state(&self) -> u8 {
            self.state.get()
        }
        fn send(&self, message: WsMessage) {
            self.sent.borrow_mut().push(message);
        }
        fn close(&self, code: u16) {
            self.closed_with.set(Some(code));
        }
    }

    fn socket(state: u8) -> Rc<FakeSocket> {
        Rc::new(FakeSocket {
            state: Cell::new(state),
            sent: RefCell::new(Vec::new()),
            closed_with: Cell::new(None),
        })
    }

    #[test]
    fn websocket_frames_wait_in_the_outbox_until_open() {
        let socket = socket(0);
        let link = web_socket_link(
            Rc::clone(&socket) as Rc<dyn WebSocketLike>,
            Default::default(),
        );
        link.send(&ping(1));
        assert!(socket.sent.borrow().is_empty());
        socket.state.set(WS_OPEN);
        link.handle_open();
        assert_eq!(socket.sent.borrow().len(), 1);
        let first = socket.sent.borrow()[0].clone();
        let WsMessage::Text(text) = first else {
            panic!("expected text")
        };
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            json!({"t": "ping", "n": 1})
        );
        link.close("bye now");
        assert_eq!(socket.closed_with.get(), Some(1000));
    }

    #[test]
    fn websocket_receives_text_and_binary_and_rejects_packed_when_told_to() {
        let frame = big_result(PACK_THRESHOLD + 1);
        let WsMessage::Binary(bytes) = pack_message(&frame, true) else {
            panic!("expected binary");
        };
        let open = web_socket_link(socket(WS_OPEN), Default::default());
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        open.receive(Rc::new(move |f| sink.borrow_mut().push(f)));
        open.handle_message(&WsMessage::Text(r#"{"t":"ping","n":1}"#.into()));
        open.handle_message(&WsMessage::Binary(bytes.clone()));
        assert_eq!(*seen.borrow(), [ping(1), frame]);

        let strict = web_socket_link(
            socket(WS_OPEN),
            WebSocketLinkOptions {
                compress: true,
                accept_packed: false,
            },
        );
        let reason = Rc::new(RefCell::new(String::new()));
        let sink = Rc::clone(&reason);
        strict.on_close(Rc::new(move |r| *sink.borrow_mut() = r.to_owned()));
        strict.handle_message(&WsMessage::Binary(bytes));
        assert_eq!(*reason.borrow(), "protocol error");
    }

    #[test]
    fn malformed_text_closes_with_a_protocol_error() {
        let link = web_socket_link(socket(WS_OPEN), Default::default());
        let reason = Rc::new(RefCell::new(String::new()));
        let sink = Rc::clone(&reason);
        link.on_close(Rc::new(move |r| *sink.borrow_mut() = r.to_owned()));
        link.handle_message(&WsMessage::Text("not json".into()));
        assert_eq!(*reason.borrow(), "protocol error");
        assert!(link.closed());
    }

    struct FakeIpc {
        connected: Cell<bool>,
        sent: RefCell<Vec<Value>>,
        fail_with: RefCell<Option<String>>,
    }

    impl IpcChannel for FakeIpc {
        fn connected(&self) -> bool {
            self.connected.get()
        }
        fn send(&self, message: Value, on_sent: Box<dyn FnOnce(Option<String>)>) {
            self.sent.borrow_mut().push(message);
            on_sent(self.fail_with.borrow().clone());
        }
    }

    #[test]
    fn ipc_wraps_frames_ignores_control_messages_and_ends_on_a_failed_write() {
        let channel = Rc::new(FakeIpc {
            connected: Cell::new(true),
            sent: RefCell::new(Vec::new()),
            fail_with: RefCell::new(None),
        });
        let link = ipc_link(Rc::clone(&channel) as Rc<dyn IpcChannel>);
        link.send(&ping(7));
        assert_eq!(
            channel.sent.borrow()[0],
            json!({"chord2": {"t": "ping", "n": 7}})
        );

        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        link.receive(Rc::new(move |f| sink.borrow_mut().push(f)));
        link.handle_message(&json!({"control": "restart"}));
        link.handle_message(&json!({"chord2": {"t": "pong", "n": 7}}));
        assert_eq!(*seen.borrow(), [Frame::Pong { n: 7 }]);

        let reason = Rc::new(RefCell::new(String::new()));
        let sink = Rc::clone(&reason);
        link.on_close(Rc::new(move |r| *sink.borrow_mut() = r.to_owned()));
        *channel.fail_with.borrow_mut() = Some("EPIPE".into());
        link.send(&ping(8));
        assert_eq!(*reason.borrow(), "ipc send failed: EPIPE");
    }
}
