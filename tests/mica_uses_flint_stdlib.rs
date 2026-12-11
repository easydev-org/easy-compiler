// A across-language reuse proof (甲): a **Mica** program calls a function from a **Flint**
// standard-library module, linked at the SSA level (no shared parser, no shared AST).
use easy_lang_compiler::{flint_ssa, mica, ssa::Interp};

#[test]
fn mica_links_flint_result_module() {
    // Flint-written library: the family's Result word codec.
    let lib = flint_ssa::lower_ssa(include_str!("../std/result.fl")).unwrap();
    // Mica program: builds an Ok(21) word via the Flint helper, then decodes it back.
    let src = "function main() {\n  let w = result_ok(21);\n  let v = result_ok_val(w);\n  console.log(v);\n}\n";
    let host = mica::lower_ssa(src).unwrap();
    let linked = host.linked_with("result_", lib).expect("link");
    let out = Interp::run_program(&linked).unwrap();
    assert_eq!(out, vec!["21".to_string()], "Mica reused Flint's Result codec");
}
