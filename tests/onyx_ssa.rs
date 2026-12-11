use easy_lang_compiler::onyx;
use easy_lang_compiler::ssa::Interp;

fn interp(src: &str) -> Vec<String> {
    let p = onyx::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn onyx_selective_receive() {
    let sel = "def main do\nsend(self, (\"hello\", 1))\nsend(self, (\"bye\", 2))\nprint(recv {bye})\nprint(recv {hello})\nprint(recv {missing})\nend";
    assert_eq!(interp(sel), onyx::run(sel).unwrap());
    assert_eq!(interp(sel), vec!["bye=2","hello=1","none"].iter().map(|s|s.to_string()).collect::<Vec<_>>());
}

#[test]
fn onyx_healthy_supervision() {
    let ok = "actor Worker do\nprint(1)\nend\nsupervisor S { child = Worker, max = 3 }\ndef main do\nprint(0)\nend";
    assert_eq!(interp(ok), onyx::run(ok).unwrap());
}

#[test]
fn onyx_crashing_supervision() {
    let flaky = "actor Flaky do\ncrash()\nend\nsupervisor S { child = Flaky, max = 2 }\ndef main do\nprint(9)\nend";
    let got = interp(flaky);
    let want = onyx::run(flaky).unwrap();
    assert_eq!(got, want, "crashing supervision log");
    assert!(got.iter().any(|l| l.contains("restart 1/2")));
    assert!(got.iter().any(|l| l.contains("escalated")));
}
