// The plain `easyc <file> [--import lib] [-o out] --target linux` form dispatches by extension, so any
// core language compiles + links against a Faleth export with the same command shape (no per-language
// flag). This is the ergonomic surface of the cross-language static-link matrix.
use std::process::Command;

fn easyc_bin() -> std::path::PathBuf {
    // The test binary is under target/<profile>/deps; easyc is at target/<profile>/easyc.
    let mut p = std::env::current_exe().unwrap();
    p.pop(); // deps
    if p.ends_with("deps") { p.pop(); }
    p.push("easyc");
    p
}

fn compile_and_run(app: &str, ext: &str, lib: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = "/tmp/cli_dispatch";
    let _ = std::fs::create_dir_all(dir);
    let appf = format!("{}/app_{}.{}", dir, n, ext);
    let libf = format!("{}/lib.faleth", dir);
    let outf = format!("{}/out_{}.elf", dir, n);
    std::fs::write(&appf, app).unwrap();
    std::fs::write(&libf, lib).unwrap();
    let st = Command::new(easyc_bin())
        .args([appf.as_str(), "--import", libf.as_str(), "-o", outf.as_str(), "--target", "linux"])
        .status().expect("run easyc");
    assert!(st.success(), "easyc compile failed for .{}", ext);
    std::process::Command::new("chmod").arg("+x").arg(&outf).status().unwrap();
    let run = Command::new(&outf).status().unwrap();
    let _ = std::fs::remove_file(&appf); let _ = std::fs::remove_file(&libf); let _ = std::fs::remove_file(&outf);
    run.code().unwrap_or(-1)
}

const LIB: &str = "export fn twice(x: i64) -> i64 { return x * 2; }\n";

#[test]
fn plain_easyc_dispatches_app_languages_by_extension() {
    // Skip if the easyc binary isn't built next to the test binary.
    if !easyc_bin().exists() { eprintln!("easyc not built; skipping"); return; }
    // Faleth (systems) also uses the unified unprefixed convention now, alongside the qualified one.
    assert_eq!(compile_and_run("fn main() -> i64 { return twice(21); }", "faleth", LIB), 42, ".faleth");
    assert_eq!(compile_and_run("fun main() -> i64 { return twice(21) }", "kael", LIB), 42, ".kael");
    assert_eq!(compile_and_run("fn main() -> i64 { return twice(21); }", "ruven", LIB), 42, ".ruven");
    assert_eq!(compile_and_run("func main() -> Int { return twice(21); }", "sylth", LIB), 42, ".sylth");
    // All four app languages now use the SAME unprefixed external-call convention.
    assert_eq!(compile_and_run("func main() -> i64 { return twice(21) }", "gorn", LIB), 42, ".gorn");
}
