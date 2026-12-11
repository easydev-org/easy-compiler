use easy_lang_compiler::diamond;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = diamond::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn diamond_show() {
    let src = "class Show a where show : a -> Str\ninstance Show Int where show = 5\nfn main() { print(show 42) }";
    assert_eq!(interp(src), diamond::run(src).unwrap());
    assert_eq!(interp(src), vec!["42".to_string()]);
}

#[test]
fn diamond_lazy_const() {
    // const 7 (1/0): the second arg is never forced/evaluated.
    let src = "fn main() { print(const 7 (1 / 0)) }";
    assert_eq!(interp(src), vec!["7".to_string()]);
    assert_eq!(interp(src), diamond::run(src).unwrap());
}

#[test]
fn diamond_arith() {
    let src = "fn main() { print(2 + 3 * 4) }";
    assert_eq!(interp(src), vec!["14".to_string()]);
}
