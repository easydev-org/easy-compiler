use easy_lang_compiler::{flint_ssa, ssa::Interp};
fn ret(src:&str)->i64{ let p=flint_ssa::lower_ssa(src).unwrap(); Interp::run_program_ret(&p).unwrap().1 }
#[test]
fn flint_syscall_mmap() {
    let src = std::fs::read_to_string("examples/syscall.fl").unwrap();
    assert_eq!(ret(&src), 0, "mmap+munmap -> 0");
}
#[test]
fn flint_strings_bitmask() {
    // flint_strings.fl: len/eq/cat/get bitmask = 31
    let src = "fn main() -> i64 {\nlet a = \"hello\";\nlet b = \" world\";\nlet c = str_cat(a, b);\nlet ok = 0;\nif str_len(a) == 5 { ok = ok + 1; }\nif str_len(c) == 11 { ok = ok + 2; }\nif str_eq(a, \"hello\") == 1 { ok = ok + 4; }\nif str_eq(a, b) == 0 { ok = ok + 8; }\nif str_get(c, 6) == 119 { ok = ok + 16; }\nreturn ok; }";
    assert_eq!(ret(src), 31);
}
