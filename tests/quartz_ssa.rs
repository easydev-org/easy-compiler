use easy_lang_compiler::quartz;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = quartz::lower_ssa(src).unwrap();
    let it = Interp::run_program_full(&p).unwrap();
    let mut out = it.output.clone();
    out.push(format!("live={}", it.live_objects()));
    out
}

#[test]
fn quartz_arc_deinit_scope() {
    let src = "class Box { var v: Int\n}\nfunc main() { var a: Box = Box(); a.v = 5; print(a.v); }";
    assert_eq!(interp(src), vec!["5".to_string(), "live=0".to_string()]);
    assert_eq!(interp(src), quartz::run(src).unwrap());
}

#[test]
fn quartz_struct_value_copy() {
    let src = "struct P { var x: Int\n}\nfunc main() { var a: P = P(); a.x = 3; var b: P = a; b.x = 9; print(a.x); print(b.x); }";
    // NOTE: struct field-set on a struct value needs copy-on-write; validate vs evaluator
    let got = interp(src);
    let want = quartz::run(src).unwrap();
    assert_eq!(got, want, "struct copy semantics");
}
