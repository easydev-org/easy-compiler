use easy_lang_compiler::{flint_ssa, ssa_native};
#[test]
fn os_arena_on_ssa_native() {
    let src = std::fs::read_to_string("examples/os_arena.fl").unwrap();
    let p = flint_ssa::lower_ssa(&src).unwrap();
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).unwrap();
    std::fs::write("/tmp/osa.elf", &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg("/tmp/osa.elf").status().unwrap();
    let st = std::process::Command::new("/tmp/osa.elf").status().unwrap();
    assert_eq!(st.code(), Some(1), "mmap arena + defer munmap on SSA native = 1");
}
