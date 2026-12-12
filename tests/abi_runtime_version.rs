// Runtime self-description: `easyc --emit-abi-version` appends a canonical `abi_version() -> i64`
// returning the packed data-layout version (major<<16|minor). A compiled binary can therefore expose
// its own ABI version (a host calls it) without parsing any text descriptor.
use easy_lang_compiler::{flint_ssa, library, ssa_native};

fn run_native(src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    // Simulate what --emit-abi-version does: append the generated function to the source.
    let full = format!("{}\n{}", src, library::abi_version_fn_src());
    let p = flint_ssa::lower_ssa(&full).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/abi_rtver_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

#[test]
fn emitted_abi_version_is_callable_and_correct() {
    // abi_version() returns 1.1 packed = 65537. main returns version - 65536 = 1.
    let src = "fn main() -> i64 { return abi_version() - 65536; }";
    assert_eq!(run_native(src), 1, "abi_version() = 65537; 65537-65536 = 1 (exit)");
}

#[test]
fn packed_version_matches_constants() {
    assert_eq!(library::packed_version(), 65537, "1.1 -> 0x00010001");
}
