//! Callback ABI (docs/abi-v1.md §6): a function pointer + a `user_data` context word, passed as two
//! i64 values `(code_ptr, user_data)`. A callback does NOT need a new `Type` variant — on the wire it
//! is exactly `{ code_ptr: u64, user_data: u64 }` (16 bytes, align 8), the same shape as a `(ptr,len)`
//! pair / two `Handle`s. The ABI never inspects the callee's language: the host calls `code_ptr` with
//! `(user_data, args...)` and the callee casts `user_data` back to its own context.
//!
//! Threading/reentrancy: a callback runs **synchronously on the caller's thread** and MUST NOT
//! re-enter the same export that is currently invoking it (no reentrancy by contract). Callbacks that
//! need async are modeled as a `Handle` + a poll/await export instead.

use crate::abi::{self, Layout};
use crate::types::Type;

/// One callback slot: a code pointer + an opaque user_data word. Canonical layout 16 bytes / align 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Callback {
    pub code_ptr: u64,
    pub user_data: u64,
}

impl Callback {
    pub const fn new(code_ptr: u64, user_data: u64) -> Self { Callback { code_ptr, user_data } }

    /// The canonical layout of a callback value: two u64 words.
    pub fn layout() -> Layout { Layout { size: 16, align: 8 } }

    /// A callback is word-compatible with the `str`/`[T]` `(ptr,len)` shape: `(code_ptr, user_data)`.
    pub fn as_pair(&self) -> (u64, u64) { (self.code_ptr, self.user_data) }
    pub fn from_pair(code_ptr: u64, user_data: u64) -> Self { Callback { code_ptr, user_data } }
}

/// Whether a `Type` is callback-shaped: a two-word value (the same layout as a callback). Callers use
/// this to decide the boundary marshalling (copy two u64 words). Currently `str`/`[T]`/callback all
/// share `(a: u64, b: u64)` — this helper documents the equivalence the ABI relies on.
pub fn is_two_word(ty: &Type) -> bool {
    matches!(abi::layout_of(&crate::types::TypeEnv::new(), ty), Ok(l) if l.size == 16 && l.align == 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_layout_is_two_words() {
        assert_eq!(Callback::layout(), Layout { size: 16, align: 8 });
        // same shape as (ptr,len) / str / [T]
        let env = crate::types::TypeEnv::new();
        assert_eq!(abi::layout_of(&env, &Type::Str).unwrap(), Callback::layout());
    }

    #[test]
    fn callback_roundtrips_pair() {
        let cb = Callback::new(0xDEAD_BEEF, 0x1234_5678);
        assert_eq!(cb.as_pair(), (0xDEAD_BEEF, 0x1234_5678));
        assert_eq!(Callback::from_pair(0xDEAD_BEEF, 0x1234_5678), cb);
    }
}
