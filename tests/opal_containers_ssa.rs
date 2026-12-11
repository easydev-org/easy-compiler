// Opal container programs (list/dict/len/index/index-set) lower to the canonical SSA IR and
// run on the SSA interpreter — no legacy ir::Interp path.
use easy_lang_compiler::{opal, stack_to_ssa, ssa::Interp};

fn run(src: &str) -> Vec<String> {
    let stack = opal::to_ir_program(src).unwrap();
    let ssa = stack_to_ssa::convert(&stack).expect("convert to SSA");
    Interp::run_program(&ssa).unwrap()
}

#[test]
fn opal_list_len_index() {
    assert_eq!(run("let xs = [1,2,3]\nprint(len(xs))\nprint(xs[0])"), vec!["3".to_string(), "1".to_string()]);
}

#[test]
fn opal_dict_get() {
    assert_eq!(run("let d = {\"a\": 1}\nprint(d[\"a\"])"), vec!["1".to_string()]);
}

#[test]
fn opal_list_set_dict_and_logic() {
    let src = "let xs = [1, 2, 3]\nxs[0] = 10\nlet d = {\"k\": 5}\nlet b = 0\nif xs[0] > 3 and not b { print(xs[0] + d[\"k\"]) }\nprint(len(xs))";
    assert_eq!(run(src), vec!["15".to_string(), "3".to_string()]);
}
