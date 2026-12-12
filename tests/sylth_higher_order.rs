// Sylth (Swift-like) higher-order collection methods: map/filter/fold over an inline lambda
// `{ x in ... }` / `{ a, x in ... }` (Swift closure-like), lowered as a loop so the ARC interpreter
// and native AOT agree. Closes the last big gap vs Kael for Sylth.
use easy_lang_compiler::{quartz, ssa_native};

fn interp(src: &str) -> Vec<String> {
    quartz::run(src).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = quartz::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_ho_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn map_doubles() {
    let src = "func main() { let xs: [Int] = [1, 2, 3]; let ys: [Int] = xs.map({ x in x * 2 }); print(ys[0]); print(ys[1]); print(ys[2]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["2", "4", "6"]);
    assert_eq!(native(src), "2\n4\n6");
}

#[test]
fn filter_evens() {
    let src = "func main() { let xs: [Int] = [1, 2, 3, 4, 5, 6]; let ev: [Int] = xs.filter({ x in x % 2 == 0 }); print(ev.len()); print(ev[0]); print(ev[2]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["3", "2", "6"]);
    assert_eq!(native(src), "3\n2\n6");
}

#[test]
fn fold_sums() {
    let src = "func main() { let xs: [Int] = [1, 2, 3, 4]; let s: Int = xs.fold(0, { a, x in a + x }); print(s); }";
    assert_eq!(interp(src)[0], "10");
    assert_eq!(native(src), "10");
}

#[test]
fn map_then_filter_chain() {
    let src = "func main() { let xs: [Int] = [1, 2, 3, 4]; let r: [Int] = xs.map({ x in x * 10 }).filter({ y in y > 20 }); print(r.len()); print(r[0]); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["2", "30"]);
    assert_eq!(native(src), "2\n30");
}
