use easy_lang_compiler::graphite;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = graphite::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn graphite_move_and_borrow() {
    // move: b = a, print(b)
    assert_eq!(interp("fn main() { let a: str = \"hi\"; let b: str = a; print(b); }"), graphite::run("fn main() { let a: str = \"hi\"; let b: str = a; print(b); }").unwrap());
    // copy int
    assert_eq!(interp("fn main() { let a: i64 = 40; let b: i64 = a; print(a + b); }"), vec!["80".to_string()]);
    // borrow + deref
    assert_eq!(interp("fn main() { let a: str = \"hi\"; let r: &str = &a; let r2: &str = &a; print(*r); }"), vec!["hi".to_string()]);
}
