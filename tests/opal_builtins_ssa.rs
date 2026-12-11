// Opal's builtin-heavy programs (sum/min/max/sorted/enumerate/setops/strings/slicing/
// result-helpers) lower to the canonical SSA IR and run on ssa::Interp — no stack IR.
use easy_lang_compiler::{opal, ssa::Interp};

fn run(src: &str) -> Vec<String> {
    Interp::run_program(&opal::to_ssa(src).expect("opal->ssa")).unwrap()
}

#[test]
fn aggregation_builtins() {
    assert_eq!(run("print(sum([1,2,3,4]))\nprint(min([5,2,8]) + max([5,2,8]))\nprint(sorted([3,1,2]))"),
               vec!["10".to_string(), "10".to_string(), "[1, 2, 3]".to_string()]);
}

#[test]
fn string_and_slice() {
    assert_eq!(run("print(\"abc\".len())\nprint(\"Hi\".lower())"), vec!["3".to_string(), "hi".to_string()]);
    assert_eq!(run("let xs=[10,20,30,40,50]\nprint(xs[1:3])"), vec!["[20, 30]".to_string()]);
}

#[test]
fn power_floor_and_sets() {
    assert_eq!(run("print(2 ** 10)\nprint(7 // 2)"), vec!["1024".to_string(), "3".to_string()]);
    assert_eq!(run("let s = set([1,2,2,3,3,3])\nprint(len(s))\nprint(s.contains(2))"), vec!["3".to_string(), "true".to_string()]);
}

#[test]
fn result_helpers() {
    assert_eq!(run("let a = ok(42)\nprint(is_ok(a))\nprint(unwrap_or(err(\"x\"), 99))"), vec!["true".to_string(), "99".to_string()]);
}
