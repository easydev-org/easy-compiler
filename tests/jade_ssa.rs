use easy_lang_compiler::jade;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = jade::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn jade_ssa_scalars() {
    let src = "fun main() { val x: i64 = 6 * 7\nprint(x) }";
    assert_eq!(interp(src), jade::run(src).unwrap());
    assert_eq!(interp(src), vec!["42".to_string()]);
}

#[test]
fn jade_ssa_if_else() {
    let src = "fun f(x: i64) -> i64 { if x > 0 { return 1 }\nreturn 0 }\nfun main() { print(f(5)) }";
    assert_eq!(interp(src), vec!["1".to_string()]);
}

#[test]
fn jade_ssa_result_ok() {
    let ok = "fun parse(s: i64) -> Result<i64, str> { if s < 0 { return Err(\"neg\") }\nreturn Ok(s) }\nfun run2(s: i64) -> Result<i64, str> { val v: i64 = parse(s)?\nreturn Ok(v + 1) }\nfun main() { print(run2(41)) }";
    assert_eq!(interp(ok), vec!["Ok(42)".to_string()]);
    assert_eq!(interp(ok), jade::run(ok).unwrap());
}

#[test]
fn jade_ssa_result_err_propagates() {
    let err = "fun parse(s: i64) -> Result<i64, str> { if s < 0 { return Err(\"neg\") }\nreturn Ok(s) }\nfun run2(s: i64) -> Result<i64, str> { val v: i64 = parse(s)?\nreturn Ok(v + 1) }\nfun main() { print(run2(0 - 5)) }";
    assert_eq!(interp(err), vec!["Err(neg)".to_string()]);
    assert_eq!(interp(err), jade::run(err).unwrap());
}
