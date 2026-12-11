use easy_lang_compiler::{flint_ssa, ssa::Interp};
fn ret(src: &str) -> i64 {
    let p = flint_ssa::lower_ssa(src).unwrap();
    Interp::run_program_ret(&p).unwrap().1
}
#[test]
fn flint_struct_accum() {
    let src = std::fs::read_to_string("examples/accum.fl").unwrap();
    assert_eq!(ret(&src), 105);
}
#[test]
fn flint_array() {
    let src = std::fs::read_to_string("examples/array.fl").unwrap();
    assert_eq!(ret(&src), 30);
}

#[test]
fn flint_measure_switch_for() {
    // classify (switch) + for sum, without break/continue
    let src = "fn classify(x: i64) -> i64 { switch x { case 0 { return 100; } case 1..=3 { return 200; } case 4..5 { return 300; } default { return 400; } } return 0; }\nfn main() -> i64 { let s = 0; for i in 1..=4 { s = s + i; } return classify(0) + s; }";
    assert_eq!(ret(src), 100 + 10);
}

#[test]
fn flint_full_switch_example() {
    let src = std::fs::read_to_string("examples/switch.fl").unwrap();
    assert_eq!(ret(&src), 36);
}

