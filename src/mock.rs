//! Test doubles across the language boundary.
//!
//! A test written in one language (e.g. a python-like, dynamic, GC runtime) can
//! verify code in another (e.g. a go-like runtime) WITHOUT sharing an address
//! space — because they are separate processes talking over the schema boundary.
//! Two capabilities make this work:
//!
//!   * **Recording mock**: a `Handler` that records every call it receives and
//!     returns scripted replies. A test in language A stands up a mock server for
//!     a dependency that code in language B uses, then asserts the recorded
//!     interactions (call order, arguments, counts).
//!
//!   * **Contract testing**: drive B's server through its interface and check
//!     outputs — black-box, over the same marshalled boundary production uses.
//!
//! What is NOT possible (and this is fine): white-box peeking at B's private
//! memory/objects — that would need a shared address space, which the differing
//! runtimes forbid. Tests verify *behavior and contracts*, which is what unit
//! tests mostly assert anyway — and doing it across the boundary also proves the
//! interop path itself.

use crate::marshal::Value;
use crate::stub::Handler;
use alloc::string::String;
use alloc::vec::Vec;

/// One recorded call: method id + the arguments it received.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedCall {
    pub method: u32,
    pub args: Vec<Value>,
}

/// A `Handler` that records calls and returns scripted replies — usable as a test
/// double for any interface, set up from the *other* language's test process.
pub struct RecordingMock {
    calls: Vec<RecordedCall>,
    /// Scripted replies keyed by method id. If absent, returns `default` value.
    replies: Vec<(u32, Vec<Value>)>, // (method, queued replies popped in order)
    /// Fallback reply for methods without a scripted response.
    default_reply: Option<Value>,
}

impl RecordingMock {
    pub fn new() -> Self {
        RecordingMock { calls: Vec::new(), replies: Vec::new(), default_reply: None }
    }

    /// Queue one reply for `method` (consumed in FIFO order by successive calls).
    pub fn on(&mut self, method: u32, reply: Value) -> &mut Self {
        if let Some(slot) = self.replies.iter_mut().find(|(m, _)| *m == method) {
            slot.1.push(reply);
        } else {
            self.replies.push((method, alloc::vec![reply]));
        }
        self
    }

    /// Reply used when a method has no queued scripted reply.
    pub fn default_reply(&mut self, v: Value) -> &mut Self {
        self.default_reply = Some(v);
        self
    }

    /// All calls recorded so far (for assertions).
    pub fn calls(&self) -> &[RecordedCall] {
        &self.calls
    }

    /// How many times a method was called.
    pub fn count(&self, method: u32) -> usize {
        self.calls.iter().filter(|c| c.method == method).count()
    }

    /// Assert the exact sequence of method ids called (for call-order tests).
    pub fn called_methods(&self) -> Vec<u32> {
        self.calls.iter().map(|c| c.method).collect()
    }
}

impl Default for RecordingMock {
    fn default() -> Self { Self::new() }
}

impl Handler for RecordingMock {
    fn invoke(&mut self, method: u32, args: &[Value]) -> Option<Value> {
        self.calls.push(RecordedCall { method, args: args.to_vec() });
        // pop the next scripted reply for this method, if any
        if let Some(slot) = self.replies.iter_mut().find(|(m, _)| *m == method) {
            if !slot.1.is_empty() {
                return Some(slot.1.remove(0));
            }
        }
        self.default_reply.clone()
    }
}

/// Helper for a test process to build an interface and run a mock through it,
/// demonstrating the "language A tests language B" flow.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;
    use crate::stub::{serve_one, Interface};
    use alloc::boxed::Box;
    use alloc::string::ToString;
    use alloc::vec;

    const SCHEMA: &str = "interface Store { get(k: str) -> str?; put(k: str, v: str) -> bool; }";

    // Simulate: a python-like TEST process uses a RecordingMock as a stand-in for a
    // dependency that go-like production code calls. We drive the boundary exactly
    // as production would (encode -> serve_one(mock) -> decode).
    #[test]
    fn mock_records_calls_and_returns_scripted_replies() {
        let env = schema::parse(SCHEMA).unwrap();
        let iface = Interface::new(&env, "Store").unwrap();
        let mut m = RecordingMock::new();
        m.on(0, Value::Some(Box::new(Value::Str("v".into())))); // get -> Some("v")
        m.on(1, Value::Bool(true)); // put -> true

        // "production" (go-like) calls: put("k","v") then get("k")
        let req = iface.client_encode(1, &[Value::Str("k".into()), Value::Str("v".into())]).unwrap();
        let reply = serve_one(&iface, &mut m, &req).unwrap();
        assert_eq!(iface.client_decode_reply(1, &reply).unwrap(), Some(Value::Bool(true)));

        let req = iface.client_encode(0, &[Value::Str("k".into())]).unwrap();
        let reply = serve_one(&iface, &mut m, &req).unwrap();
        assert_eq!(
            iface.client_decode_reply(0, &reply).unwrap(),
            Some(Value::Some(Box::new(Value::Str("v".into()))))
        );

        // The test asserts the interactions observed by the mock.
        assert_eq!(m.called_methods(), vec![1, 0]); // put before get
        assert_eq!(m.count(1), 1);
        assert_eq!(m.count(0), 1);
        // and the exact args seen by put
        assert_eq!(m.calls()[0].args, vec![Value::Str("k".into()), Value::Str("v".into())]);
    }

    #[test]
    fn mock_can_inject_failure() {
        // The test uses the mock to make a dependency "fail", verifying the
        // caller's error handling — a classic test-double use.
        let env = schema::parse(SCHEMA).unwrap();
        let iface = Interface::new(&env, "Store").unwrap();
        let mut m = RecordingMock::new();
        m.on(1, Value::Bool(false)); // put -> false (simulated failure)

        let req = iface.client_encode(1, &[Value::Str("k".into()), Value::Str("v".into())]).unwrap();
        let reply = serve_one(&iface, &mut m, &req).unwrap();
        assert_eq!(iface.client_decode_reply(1, &reply).unwrap(), Some(Value::Bool(false)));

        // default reply kicks in when nothing scripted
        let mut m2 = RecordingMock::new();
        m2.default_reply(Value::None);
        let req = iface.client_encode(0, &[Value::Str("x".into())]).unwrap();
        let reply = serve_one(&iface, &mut m2, &req).unwrap();
        assert_eq!(iface.client_decode_reply(0, &reply).unwrap(), Some(Value::None));
    }

    #[test]
    fn mock_default_reply_when_unscripted() {
        let env = schema::parse(SCHEMA).unwrap();
        let iface = Interface::new(&env, "Store").unwrap();
        let mut m = RecordingMock::new();
        m.default_reply(Value::Bool(true));
        let req = iface.client_encode(1, &[Value::Str("a".into()), Value::Str("b".into())]).unwrap();
        let reply = serve_one(&iface, &mut m, &req).unwrap();
        assert_eq!(iface.client_decode_reply(1, &reply).unwrap(), Some(Value::Bool(true)));
        let _ = "test".to_string();
    }
}
