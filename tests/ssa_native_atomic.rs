use easy_lang_compiler::{flint_ssa, ssa_native};
#[test]
fn flint_atomic_on_ssa_native() {
    let src = std::fs::read_to_string("examples/atomic.fl").unwrap();
    let p = flint_ssa::lower_ssa(&src).unwrap();
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).unwrap();
    std::fs::write("/tmp/at_native.elf", &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg("/tmp/at_native.elf").status().unwrap();
    let st = std::process::Command::new("/tmp/at_native.elf").status().unwrap();
    assert_eq!(st.code(), Some(4), "atomic store/add/load/cas on SSA native = 4");
}
