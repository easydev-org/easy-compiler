//! `easy-lang-sdk` — write an easy-lang-compiler **language plugin** in Rust, compile to `wasm32`.
//!
//! A plugin implements [`Plugin`]; the SDK exports the C-free WASM plugin ABI the core calls
//! (see `src/wasm.rs` in the compiler): `easy_abi`, `easy_check`, `easy_lower`. **All data is
//! our own format** (source bytes in, shared mini-IR text out) over the module's linear memory
//! — no C structs, no host imports.
//!
//! ```ignore
//! use easy_lang_sdk::*;
//! struct MyLang;
//! impl Plugin for MyLang {
//!     fn check(&self, src: &str) -> Result<(), &'static str> {
//!         if src.trim().is_empty() { Err("empty") } else { Ok(()) }
//!     }
//!     fn lower(&self, src: &str) -> Result<String, &'static str> {
//!         // produce the shared mini-IR text (func main() { ... })
//!         Ok(format!("func main() {{ print({}) }}", src.trim()))
//!     }
//! }
//! easy_lang_plugin!(MyLang);   // exports easy_abi/easy_check/easy_lower
//! ```

#![cfg_attr(target_arch = "wasm32", no_std)]
#[cfg(target_arch = "wasm32")]
extern crate alloc;
#[cfg(target_arch = "wasm32")]
use alloc::string::String;
#[cfg(target_arch = "wasm32")]
#[panic_handler]
fn ph(_: &core::panic::PanicInfo) -> ! { loop {} }

// Minimal bump allocator for wasm plugins (no_std + alloc). Plugins live briefly (check/lower
// per compile), so a monotonic bump allocator is adequate; memory is reclaimed when the
// instance is dropped. 64 KiB arena after the reserved SRC/OUT regions.
#[cfg(target_arch = "wasm32")]
mod bump_alloc {
    use core::alloc::{GlobalAlloc, Layout};
    use core::cell::UnsafeCell;
    const HEAP_START: usize = 64 * 1024;      // after SRC(0)/OUT(4096) reserves
    const HEAP_END: usize = 16 * 1024 * 1024; // 16 MiB ceiling
    struct Bump { next: UnsafeCell<usize> }
    unsafe impl Sync for Bump {}
    #[global_allocator]
    static A: Bump = Bump { next: UnsafeCell::new(HEAP_START) };
    unsafe impl GlobalAlloc for Bump {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let n = *self.next.get();
            let align = layout.align().max(1);
            let start = (n + align - 1) & !(align - 1);
            let end = start + layout.size();
            if end > HEAP_END { return core::ptr::null_mut(); }
            *self.next.get() = end;
            start as *mut u8
        }
        unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) { /* bump: no free */ }
    }
}

pub const PLUGIN_ABI: i32 = 1;
pub const SRC_BASE: usize = 0;
pub const OUT_BASE: usize = 4096;

/// What a language plugin provides. `check` rejects invalid programs; `lower` produces the
/// shared mini-IR text (the same format the core compiles to `ir::Program`).
pub trait Plugin {
    fn check(&self, src: &str) -> Result<(), &'static str>;
    fn lower(&self, src: &str) -> Result<&'static str, &'static str>;
}

/// The generated ABI helpers need a `String`-like buffer; in `no_std`/wasm we keep a fixed
/// output arena in linear memory at `OUT_BASE` and copy the lowered text there.
pub mod abi {
    /// Read `len` bytes of source from linear memory at SRC_BASE as `&str` (borrowed).
    #[cfg(target_arch = "wasm32")]
    pub fn source(len: usize) -> &'static str {
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(super::SRC_BASE as *const u8, len)) }
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn source(_len: usize) -> &'static str { "" }
    /// Copy `text` into the output arena at OUT_BASE and return its length.
    #[cfg(target_arch = "wasm32")]
    pub fn emit(text: &str) -> i32 {
        let bytes = text.as_bytes();
        unsafe { let dst = super::OUT_BASE as *mut u8; core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()); }
        bytes.len() as i32
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn emit(text: &str) -> i32 { text.len() as i32 }
    pub fn reject() -> i32 { 1 }
}

/// Export the WASM plugin ABI for `$plugin`.
#[macro_export]
macro_rules! easy_lang_plugin {
    ($plugin:expr) => {
        #[no_mangle]
        pub extern "C" fn easy_abi() -> i32 { $crate::PLUGIN_ABI }
        #[no_mangle]
        pub extern "C" fn easy_check(len: i32) -> i32 {
            let p = $plugin;
            let src = $crate::abi::source(len.max(0) as usize);
            match $crate::Plugin::check(&p, src) { Ok(()) => 0, Err(_) => $crate::abi::reject() }
        }
        #[no_mangle]
        pub extern "C" fn easy_lower(len: i32) -> i32 {
            let p = $plugin;
            let src = $crate::abi::source(len.max(0) as usize);
            match $crate::Plugin::lower(&p, src) { Ok(text) => $crate::abi::emit(text), Err(_) => -1 }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CalcLike;
    impl Plugin for CalcLike {
        fn check(&self, src: &str) -> Result<(), &'static str> {
            if src.trim().is_empty() { Err("empty program") } else { Ok(()) }
        }
        fn lower(&self, _src: &str) -> Result<&'static str, &'static str> {
            Ok("func main() { print(40 + 2) }")
        }
    }

    #[test]
    fn plugin_trait_works() {
        let p = CalcLike;
        assert!(p.check("").is_err());
        assert!(p.check("40 + 2").is_ok());
        assert_eq!(p.lower("40 + 2").unwrap(), "func main() { print(40 + 2) }");
    }

    #[test]
    fn abi_constants() {
        assert_eq!(PLUGIN_ABI, 1);
        assert!(OUT_BASE > SRC_BASE);
    }
}
