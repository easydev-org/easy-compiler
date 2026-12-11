use easy_lang_compiler::{flint_ssa, ssa_native};
#[test]
fn flint_array_on_ssa_native() {
    let src = std::fs::read_to_string("examples/array.fl").unwrap();
    let p = flint_ssa::lower_ssa(&src).unwrap();
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).unwrap();
    std::fs::write("/tmp/arr_native.elf", &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg("/tmp/arr_native.elf").status().unwrap();
    let st = std::process::Command::new("/tmp/arr_native.elf").status().unwrap();
    assert_eq!(st.code(), Some(30), "fixed array [i64;5] loop on SSA native = 30");
}
