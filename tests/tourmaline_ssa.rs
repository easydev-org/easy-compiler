use easy_lang_compiler::tourmaline;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = tourmaline::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn tourmaline_array_broadcast() {
    let a = "function main()\nlet a = zeros(3)\na[1] = 10\na[2] = 20\na[3] = 30\nlet b = a .+ 1\nprintln(b)\nend";
    assert_eq!(interp(a), tourmaline::run(a).unwrap());
    assert_eq!(interp(a), vec!["[11 21 31]".to_string()]);
}

#[test]
fn tourmaline_matrix_broadcast() {
    let m = "function main()\nlet m = zeros(2, 2)\nm[1,1] = 1\nm[2,2] = 4\nlet n = m .+ 9\nprintln(n)\nend";
    assert_eq!(interp(m), tourmaline::run(m).unwrap());
    assert_eq!(interp(m), vec!["[[10 9], [9 13]]".to_string()]);
}
