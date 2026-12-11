// Opal lowers its bytecode DIRECTLY to the canonical SSA IR (no stack IR / stack_to_ssa)
// for the scalar / control-flow / container subset, and runs on ssa::Interp.
use easy_lang_compiler::{opal, ssa::Interp};

fn run(src: &str) -> Vec<String> {
    Interp::run_program(&opal::to_ssa(src).expect("opal->ssa")).unwrap()
}

#[test]
fn opal_ssa_scalars_and_control_flow() {
    assert_eq!(run("print(6 * 7)"), vec!["42".to_string()]);
    assert_eq!(run("let s = 0\nlet i = 1\nwhile i <= 10 { s = s + i\ni = i + 1 }\nprint(s)"), vec!["55".to_string()]);
}

#[test]
fn opal_ssa_functions_and_recursion() {
    assert_eq!(run("fn sq(x) { return x * x }\nprint(sq(7) + sq(3))"), vec!["58".to_string()]);
    assert_eq!(run("fn fib(n) { if n < 2 { return n }\nreturn fib(n-1) + fib(n-2) }\nprint(fib(10))"), vec!["55".to_string()]);
}

#[test]
fn opal_ssa_containers() {
    assert_eq!(run("let xs = [1,2,3]\nprint(len(xs))\nprint(xs[0])"), vec!["3".to_string(), "1".to_string()]);
    assert_eq!(run("let d = {\"a\": 1}\nprint(d[\"a\"])"), vec!["1".to_string()]);
    let src = "let xs = [1, 2, 3]\nxs[0] = 10\nlet d = {\"k\": 5}\nlet b = 0\nif xs[0] > 3 and not b { print(xs[0] + d[\"k\"]) }\nprint(len(xs))";
    assert_eq!(run(src), vec!["15".to_string(), "3".to_string()]);
}

#[test]
fn opal_ssa_matches_old_stack_path() {
    // Parity with the former Opal -> stack IR -> SSA pipeline, for the shared subset.
    for src in [
        "let x = 6 * 7\nprint(x)",
        "fn add(a, b) { return a + b }\nfn mul(a, b) { return a * b }\nprint(add(mul(2,3), 4))",
        "let a = [1,2]\nlet b = a\nb[0] = 99\nprint(a[0])",
    ] {
        let direct = run(src);
        let old = {
            let st = opal::to_ir_program(src).unwrap();
            let ssa = easy_lang_compiler::stack_to_ssa::convert(&st).unwrap();
            Interp::run_program(&ssa).unwrap()
        };
        assert_eq!(direct, old, "parity for {:?}", src);
    }
}
