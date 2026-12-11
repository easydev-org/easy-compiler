use easy_lang_compiler::amber;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = amber::lower_ssa(src).unwrap();
    let it = Interp::run_event_loop(&p).unwrap();
    let mut out = it.output.clone();
    out.push(format!("young={} old={}", it.young_live(), it.old_live()));
    out
}

#[test]
fn amber_microtask_order() {
    let src = "func main() { print(1); scheduleMicrotask { print(2) }; print(3); }";
    assert_eq!(interp(src), vec!["1", "3", "2", "young=0 old=0"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(interp(src), amber::run(src).unwrap());
}

#[test]
fn amber_generational_gc() {
    let src = "func main() { var a = new Obj(); var b = new Obj(); print(0); }";
    assert_eq!(interp(src), vec!["0", "young=0 old=2"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(interp(src), amber::run(src).unwrap());
}
