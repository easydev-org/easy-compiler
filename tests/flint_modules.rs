use easy_lang_compiler::{flint_ssa, ssa::Interp};
#[test]
fn flint_module_link() {
    let main = std::fs::read_to_string("examples/modules.fl").unwrap();
    let geom = std::fs::read_to_string("examples/mods/geometry.fl").unwrap();
    let p = flint_ssa::lower_ssa_with_modules(&main, &[("geometry".to_string(), geom)]).unwrap();
    let (_, r) = Interp::run_program_ret(&p).unwrap();
    assert_eq!(r, 7, "manhattan(|3|+|-4|)=7");
}
