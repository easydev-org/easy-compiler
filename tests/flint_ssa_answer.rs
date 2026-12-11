use easy_lang_compiler::{flint_ssa, ssa::Interp};
#[test]
fn flint_answer_lowers() {
    let p = flint_ssa::lower_ssa("fn main() -> i64 { return 42; }").unwrap();
    // entry block ends in Ret(42)
    let f = &p.funcs[0];
    let last = &f.blocks[0];
    assert!(matches!(last.term, easy_lang_compiler::ssa::Term::Ret(_)), "main returns");
    // and a print-based scalar program runs
    let p2 = flint_ssa::lower_ssa("fn main() -> i64 { print(6 * 7); return 0; }").unwrap();
    assert_eq!(Interp::run_program(&p2).unwrap(), vec!["42".to_string()]);
}
