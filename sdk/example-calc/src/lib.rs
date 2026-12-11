//! Example language plugin (alloc-free): always accepts, lowers to a fixed IR program.
#![cfg_attr(target_arch = "wasm32", no_std)]
use easy_lang_sdk::{easy_lang_plugin, Plugin};
struct Calc;
const IR: &str = "func main() { print(42) }";
impl Plugin for Calc {
    fn check(&self, _src: &str) -> Result<(), &'static str> { Ok(()) }
    fn lower(&self, _src: &str) -> Result<&'static str, &'static str> { Ok(IR) }
}
easy_lang_plugin!(Calc);
