// 乙 (first step): EarthVm hosts language domains through the CANONICAL SSA pipeline and
// runs them on the SSA interpreter into its shared Nodule — no legacy stack VM involved.
use easy_lang_compiler::earthvm::default_earthvm;

#[test]
fn earthvm_hosts_languages_on_ssa() {
    let mut g = default_earthvm(1_000_000);
    let a = g.submit_ssa("golike", "go", "print(6 * 7)").unwrap();
    let b = g.submit_ssa("spinel", "sp", "fn main() {\nval x = 20 + 22\nprintln(x)\n}").unwrap();
    let c = g.submit_ssa("flint", "fl", "fn main() -> i64 { print(3 * 14); return 0; }").unwrap();
    assert_eq!(g.output(a), vec!["42".to_string()]);
    assert_eq!(g.output(b), vec!["42".to_string()]);
    assert_eq!(g.output(c), vec!["42".to_string()], "three languages, one SSA runtime");
}
