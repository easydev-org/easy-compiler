// Basalt & Opal lower DIRECTLY to SSA (no stack->SSA converter): their programs run on the
// canonical SSA interpreter and produce the expected results.
use easy_lang_compiler::{basalt, opal, ssa::Interp};

#[test]
fn basalt_direct_ssa_conforms() {
    let ssa = basalt::to_ssa("func main() { var s = 0\nvar i = 1\nwhile i <= 5 { s = s + i\ni = i + 1 }\nprint(s) }").unwrap();
    assert_eq!(Interp::run_program(&ssa).unwrap(), vec!["15".to_string()]);
}

#[test]
fn opal_direct_ssa_conforms() {
    let ssa = opal::to_ssa("print(6 * 7)").unwrap();
    assert_eq!(Interp::run_program(&ssa).unwrap(), vec!["42".to_string()]);
}
