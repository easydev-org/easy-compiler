// Onyx (actor language) signature mechanism: actors + mailbox with selective receive. Native object
// codegen existed for Quartz; here we exercise the actor mailbox (SendMsg/RecvTag/RecvAny) on the
// native backend so message send/receive is observable on a real ELF (stdout).
use easy_lang_compiler::{onyx, ssa_native};

fn run_native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = onyx::lower_ssa(src).expect("onyx lower_ssa");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/onyx_aot_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(0), "native program must exit 0");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn selective_receive_observable_on_aot() {
    // Queue two messages, then selectively receive by tag (out of order) and finally miss.
    let src = "def main do\nsend(self, (\"hello\", 1))\nsend(self, (\"bye\", 2))\nprint(recv {bye})\nprint(recv {hello})\nprint(recv {missing})\nend";
    let want = onyx::run(src).unwrap(); // interpreter: ["bye=2","hello=1","none"]
    let mut want_stdout = want.join("\n"); want_stdout.push('\n');
    assert_eq!(run_native(src), want_stdout, "AOT selective receive must match the interpreter");
}

#[test]
fn fifo_order_preserved_for_duplicate_tags_on_aot() {
    // Three messages, two sharing a tag; selective receive must return the FIRST matching (FIFO).
    let src = "def main do\nsend(self, (\"x\", 1))\nsend(self, (\"y\", 2))\nsend(self, (\"x\", 3))\nprint(recv {x})\nprint(recv {y})\nprint(recv {x})\nprint(recv {x})\nend";
    let want = onyx::run(src).unwrap(); // ["x=1","y=2","x=3","none"]
    let mut want_stdout = want.join("\n"); want_stdout.push('\n');
    assert_eq!(run_native(src), want_stdout, "FIFO order + miss must match the interpreter");
}

#[test]
fn supervisor_log_observable_on_aot() {
    // Healthy supervised child runs, then main; the supervisor outcome line is appended.
    let src = "actor Worker do\nprint(1)\nend\nsupervisor S { child = Worker, max = 3 }\ndef main do\nprint(0)\nend";
    let want = onyx::run(src).unwrap();
    let mut want_stdout = want.join("\n"); want_stdout.push('\n');
    assert_eq!(run_native(src), want_stdout, "supervision output must match the interpreter");
}
