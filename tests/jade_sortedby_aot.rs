// sortedBy / sortedByDescending as compiler builtins (not prelude functions taking a lambda
// *parameter*). Moving them to builtins means the key lambda is an inline lambda that CallInd can
// statically resolve, so they now run on native AOT and wasm (previously "Apply on non-static
// closure"). Also fixed: the sort's `&&` guard must not index arr[-1]/call the key on a Unit, because
// the interpreter's `&&` is not short-circuiting.
use easy_lang_compiler::{jade, ssa_native};

fn nat(src: &str) -> Vec<String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = jade::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/jade_sb_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().map(|s| s.to_string()).collect()
}

#[test]
fn sorted_by_all_backends() {
    let src = "fun main() { val s = [3,1,2].sortedBy { x -> x }\nprint(s[0])\nprint(s[1])\nprint(s[2]) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1","2","3"], "interpreter");
    assert_eq!(nat(src), vec!["1","2","3"], "native AOT");
}

#[test]
fn sorted_by_descending_all_backends() {
    let src = "fun main() { val s = [3,1,2].sortedByDescending { x -> x }\nprint(s[0])\nprint(s[1])\nprint(s[2]) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3","2","1"]);
    assert_eq!(nat(src), vec!["3","2","1"], "native AOT descending");
}

#[test]
fn sorted_by_negated_key() {
    // descending via negated key: [5,2,8] keyed by -x -> 8,5,2
    let src = "fun main() { val s = [5,2,8].sortedBy { x -> 0 - x }\nprint(s[0])\nprint(s[1])\nprint(s[2]) }";
    assert_eq!(jade::run(src).unwrap(), vec!["8","5","2"]);
    assert_eq!(nat(src), vec!["8","5","2"], "native AOT negated key");
}
