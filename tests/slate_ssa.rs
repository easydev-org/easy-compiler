use easy_lang_compiler::slate;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = slate::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn slate_persistent_map() {
    let p = "(def m (hash-map 1 10))\n(def m2 (assoc m 2 20))\n(println (count m))\n(println (count m2))";
    assert_eq!(interp(p), slate::run(p).unwrap());
    assert_eq!(interp(p), vec!["1".to_string(), "2".to_string()]);
}

#[test]
fn slate_stm_accumulate() {
    let inc = "(def r (ref 0))\n(dosync (alter r inc 10))\n(dosync (alter r inc 5))\n(println (deref r))";
    assert_eq!(interp(inc), slate::run(inc).unwrap(), "ssa == evaluator");
    assert_eq!(interp(inc)[0], "15");
}

#[test]
fn slate_stm_abort_rollback() {
    let abort = "(def r (ref 0))\n(dosync (alter r inc 10) (assert-invariant (> (deref r) 100)))\n(println (deref r))";
    assert_eq!(interp(abort), slate::run(abort).unwrap(), "ssa == evaluator");
    assert_eq!(interp(abort)[0], "0");
}

#[test]
fn slate_stm_ok_commit() {
    let ok = "(def r (ref 0))\n(dosync (alter r inc 10) (assert-invariant (> (deref r) 0)))\n(println (deref r))";
    assert_eq!(interp(ok), slate::run(ok).unwrap());
    assert_eq!(interp(ok)[0], "10");
}
