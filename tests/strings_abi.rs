// The canonical cross-language string ABI is a (ptr:u64, len:u64) pair = 16 bytes, align 8, defined
// once in src/abi.rs. This pins it so every family language (Flint [len][bytes], Jade/wasm packed
// registers, the interpreter) agrees at any boundary. See docs/strings-abi.md.
use easy_lang_compiler::abi;
use easy_lang_compiler::types::{Type, TypeEnv};

#[test]
fn str_abi_is_ptr_len_16_bytes() {
    let env = TypeEnv::new();
    let l = abi::layout_of(&env, &Type::Str).expect("str layout");
    assert_eq!(l.size, 16, "str = {{ptr:u64, len:u64}} = 16 bytes");
    assert_eq!(l.align, 8, "str align = 8");
}

#[test]
fn list_abi_matches_str_shape() {
    // [T] is also (ptr,len); element layout comes from T.
    let env = TypeEnv::new();
    let l = abi::layout_of(&env, &Type::List(Box::new(Type::Int { bits: 64, signed: true }))).expect("list layout");
    assert_eq!((l.size, l.align), (16, 8));
}
