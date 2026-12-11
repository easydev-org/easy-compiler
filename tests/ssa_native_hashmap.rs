use easy_lang_compiler::{flint_ssa, ssa_native};
#[test]
fn hashmap_real_nested_index_on_ssa_native() {
    let src = std::fs::read_to_string("examples/hashmap_real.fl").unwrap();
    let p = flint_ssa::lower_ssa(&src).unwrap();
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).unwrap();
    std::fs::write("/tmp/hmr.elf", &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg("/tmp/hmr.elf").status().unwrap();
    let st = std::process::Command::new("/tmp/hmr.elf").status().unwrap();
    assert_eq!(st.code(), Some(149), "struct with fixed-array fields + nested index = 149");
}
