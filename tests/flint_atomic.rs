use easy_lang_compiler::{flint_ssa, ssa::Interp};
fn ret(src:&str)->i64{ let p=flint_ssa::lower_ssa(src).unwrap(); Interp::run_program_ret(&p).unwrap().1 }
#[test]
fn flint_atomic() {
    let src = std::fs::read_to_string("examples/atomic.fl").unwrap();
    assert_eq!(ret(&src), 4, "atomic store/add/load/cas -> 4");
}
#[test]
fn flint_structs_still_work() {
    assert_eq!(ret(&std::fs::read_to_string("examples/accum.fl").unwrap()), 105);
    assert_eq!(ret(&std::fs::read_to_string("examples/array.fl").unwrap()), 30);
    assert_eq!(ret(&std::fs::read_to_string("examples/switch.fl").unwrap()), 36);
}
