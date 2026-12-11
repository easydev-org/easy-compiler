//! Example language plugin: "Calc" — accepts a bare arithmetic expression and lowers it to
//! `func main() { print(<expr>) }`. Build for wasm32 and drop `example_calc.wasm` next to a
//! manifest with `entry = example_calc.wasm` to install it.
#![cfg_attr(target_arch = "wasm32", no_std)]
#[cfg(target_arch = "wasm32")]
extern crate alloc;

use easy_lang_sdk::{easy_lang_plugin, Plugin};
#[cfg(target_arch = "wasm32")]
use alloc::string::{String, ToString};
#[cfg(not(target_arch = "wasm32"))]
use std::string::String;

struct Calc;

impl Plugin for Calc {
    fn check(&self, src: &str) -> Result<(), &'static str> {
        let s = src.trim();
        if s.is_empty() { return Err("empty program"); }
        // a Calc program is a single arithmetic expression: no braces/keywords
        if s.contains('{') || s.contains('}') { return Err("calc programs are bare expressions"); }
        Ok(())
    }
    fn lower(&self, src: &str) -> Result<String, &'static str> {
        Ok(format!("func main() {{ print({}) }}", src.trim()))
    }
}

easy_lang_plugin!(Calc);
