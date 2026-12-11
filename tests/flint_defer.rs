use easy_lang_compiler::{flint_ssa, ssa::Interp};
#[test]
fn flint_defer_order_matches_native() {
    let src = std::fs::read_to_string("examples/defer.fl").unwrap();
    let p = flint_ssa::lower_ssa(&src).unwrap();
    let (_, r) = Interp::run_program_ret(&p).unwrap();
    // native returns 5111 (exit code low byte = 247)
    assert_eq!(r, 5111, "defer LIFO + block-exit + early-return must match native");
}
