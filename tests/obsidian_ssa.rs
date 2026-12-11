use easy_lang_compiler::obsidian;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = obsidian::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn obsidian_module_field() {
    let src = "module M = struct let base = 40 end\nlet main u = print_int (M.base + 2)";
    assert_eq!(interp(src), obsidian::run(src).unwrap());
    assert_eq!(interp(src), vec!["42".to_string()]);
}

#[test]
fn obsidian_functor() {
    let src = "module M = struct let base = 40 end\nfunctor F(X) = struct let inc = X.base end\nmodule N = F(M)\nlet main u = print_int N.inc";
    assert_eq!(interp(src), obsidian::run(src).unwrap(), "ssa == evaluator");
    assert_eq!(interp(src), vec!["40".to_string()]);
}

#[test]
fn obsidian_lambda_app() {
    // first-class lambda: apply identity to 42
    let src = "let id = fun x -> x\nlet main u = print_int (id 42)";
    assert_eq!(interp(src), obsidian::run(src).unwrap());
    assert_eq!(interp(src), vec!["42".to_string()]);
}
