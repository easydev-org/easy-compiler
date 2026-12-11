use easy_lang_compiler::{basalt, opal, stack_to_ssa};
use easy_lang_compiler::ssa::Interp;

fn run_ssa(src: &str, lang: &str) -> Vec<String> {
    let stack = match lang {
        "basalt" => basalt::to_ir_program(src).unwrap(),
        "opal" => opal::to_ir_program(src).unwrap(),
        _ => unreachable!(),
    };
    let ssa = stack_to_ssa::convert(&stack).unwrap();
    Interp::run_program(&ssa).unwrap()
}

#[test]
fn basalt_loop_via_ssa() {
    let src = "func main() { var s = 0\nvar i = 1\nwhile i <= 5 { s = s + i\ni = i + 1 }\nprint(s) }";
    assert_eq!(run_ssa(src, "basalt"), vec!["15".to_string()]);
}

#[test]
fn opal_loop_via_ssa() {
    let src = "let s = 0\nlet i = 1\nwhile i <= 5 { s = s + i\ni = i + 1 }\nprint(s)";
    assert_eq!(run_ssa(src, "opal"), vec!["15".to_string()]);
}
