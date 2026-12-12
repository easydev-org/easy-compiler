// EarthVM supervision for core languages (OTP-style): a supervised child domain that CRASHES (a
// runtime trap, e.g. division by zero) is restarted up to a limit, then the supervisor escalates.
// This brings supervision — previously only in the frozen actor probe — to the first-class runtime.
use easy_lang_compiler::earthvm::default_earthvm;

#[test]
fn healthy_child_runs_and_reports_ok() {
    let mut g = default_earthvm(1_000_000);
    let d = g.submit_supervised("jade", "worker", "fun main() { print(7) }", 3).unwrap();
    assert_eq!(g.output(d), vec!["7".to_string()]);
    assert_eq!(g.rt.supervisor_log(0), vec!["ok".to_string()]);
}

#[test]
fn crashing_child_restarts_then_escalates() {
    let mut g = default_earthvm(1_000_000);
    // division by zero traps at runtime -> the supervisor restarts, then escalates past the limit.
    let _d = g.submit_supervised("jade", "bad", "fun main() { val z = 0\nprint(10 / z) }", 2).unwrap();
    let log = g.rt.supervisor_log(0);
    assert_eq!(log, vec![
        "restart 1/2".to_string(),
        "restart 2/2".to_string(),
        "supervisor bad escalated after 2 restarts".to_string(),
    ]);
}

#[test]
fn supervision_across_two_core_languages() {
    // A Gorn (Go-like) child is supervised on the same runtime as a Kael neighbour.
    let mut g = default_earthvm(1_000_000);
    let gorn = g.submit_supervised("basalt", "gorn_worker", "func main() { print(42) }", 1).unwrap();
    let kael = g.submit_supervised("jade", "kael_worker", "fun main() { print(9) }", 1).unwrap();
    assert_eq!(g.output(gorn), vec!["42".to_string()]);
    assert_eq!(g.output(kael), vec!["9".to_string()]);
    assert_eq!(g.rt.supervisor_log(0), vec!["ok".to_string()]);
    assert_eq!(g.rt.supervisor_log(1), vec!["ok".to_string()]);
}
