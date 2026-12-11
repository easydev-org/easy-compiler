use easy_lang_compiler::{flint_ssa, ssa_native};
fn run_linux(src: &str) -> i32 {
    let p = flint_ssa::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ssalinux_{}.elf", elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new(&path).status().unwrap();
    st.code().unwrap_or(-1)
}
#[test]
fn ssa_linux_syscall() {
    assert_eq!(run_linux(&std::fs::read_to_string("examples/syscall.fl").unwrap()), 0);
}
