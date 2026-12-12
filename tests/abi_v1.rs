// ABI v1 layout snapshots — pins the EXACT byte size/align/offset of every shape documented in
// docs/abi-v1.md. If any of these change, the canonical cross-language layout changed and every
// family language's boundary agreement breaks. Do NOT edit these numbers to make a change pass:
// fix the layout, or bump to ABI v2 with a migration story. This is the "frozen v1" contract.
use easy_lang_compiler::abi;
use easy_lang_compiler::types::{Type, TypeEnv};

fn i(bits: u8, signed: bool) -> Type { Type::Int { bits, signed } }

#[test]
fn primitive_scalars() {
    let env = TypeEnv::new();
    for (t, size, align) in [
        (i(8, true), 1, 1), (i(8, false), 1, 1),
        (i(16, true), 2, 2), (i(16, false), 2, 2),
        (i(32, true), 4, 4), (i(32, false), 4, 4),
        (i(64, true), 8, 8), (i(64, false), 8, 8),
    ] {
        let l = abi::layout_of(&env, &t).unwrap();
        assert_eq!((l.size, l.align), (size, align), "scalar {:?}", t);
    }
    // bool: 1 byte, align 1
    assert_eq!((abi::layout_of(&env, &Type::Bool).unwrap().size, 1), (1, 1));
}

#[test]
fn str_and_list_are_ptr_len_16_8() {
    let env = TypeEnv::new();
    let s = abi::layout_of(&env, &Type::Str).unwrap();
    assert_eq!((s.size, s.align), (16, 8), "str = (ptr,len)");
    let l = abi::layout_of(&env, &Type::List(Box::new(Type::I64))).unwrap();
    assert_eq!((l.size, l.align), (16, 8), "[T] = (ptr,len)");
    let lb = abi::layout_of(&env, &Type::List(Box::new(Type::Bool))).unwrap();
    assert_eq!((lb.size, lb.align), (16, 8), "[bool]");
}

#[test]
fn optional_layouts() {
    let env = TypeEnv::new();
    // i64? -> tag(1) pad to 8 + payload(8) = 16, align 8
    let a = abi::layout_of(&env, &Type::Optional(Box::new(Type::I64))).unwrap();
    assert_eq!((a.size, a.align), (16, 8));
    // bool? -> tag(1)+payload(1) = 2, align 1
    let b = abi::layout_of(&env, &Type::Optional(Box::new(Type::Bool))).unwrap();
    assert_eq!((b.size, b.align), (2, 1));
    // str? -> tag(1) pad to 8 + 16 = 24, align 8
    let c = abi::layout_of(&env, &Type::Optional(Box::new(Type::Str))).unwrap();
    assert_eq!((c.size, c.align), (24, 8));
}

#[test]
fn result_layouts() {
    let env = TypeEnv::new();
    // Result<i64,str> : tag(1) pad to 8 + max(8,16)=16 -> 24, align 8
    let r = abi::layout_of(&env, &Type::Result(Box::new(Type::I64), Box::new(Type::Str))).unwrap();
    assert_eq!((r.size, r.align), (24, 8));
    // Result<i64,i64> : tag(1) pad 8 + 8 -> 16, align 8
    let r2 = abi::layout_of(&env, &Type::Result(Box::new(Type::I64), Box::new(Type::I64))).unwrap();
    assert_eq!((r2.size, r2.align), (16, 8));
}

#[test]
fn enum_is_u32_tag() {
    let env = easy_lang_compiler::schema::parse("enum E { A, B, C }").unwrap();
    let l = abi::layout_of(&env, &Type::Named("E".into())).unwrap();
    assert_eq!((l.size, l.align), (4, 4));
}

#[test]
fn struct_field_offsets_and_total() {
    // id@0(8), flag@8(1), name aligned to 8 @16(16) -> end 32, align 8
    let env = easy_lang_compiler::schema::parse("struct U { id: i64, flag: bool, name: str }").unwrap();
    let u = abi::struct_layout(&env, "U", &mut Vec::new()).unwrap();
    assert_eq!(u.fields[0], ("id".to_string(), 0, Type::I64));
    assert_eq!(u.fields[1].1, 8, "flag @8");
    assert_eq!(u.fields[2].1, 16, "name @16 (aligned 8)");
    assert_eq!((u.layout.size, u.layout.align), (32, 8));
}

#[test]
fn nested_struct_aligns_and_strides() {
    // Inner: a@0(8), b@8(1) -> size 16 align 8. Outer: x@0(1), inner aligned 8 @8 -> size 24 align 8.
    let env = easy_lang_compiler::schema::parse(
        "struct Inner { a: i64, b: bool } struct Outer { x: bool, inner: Inner }").unwrap();
    let outer = abi::struct_layout(&env, "Outer", &mut Vec::new()).unwrap();
    assert_eq!(outer.fields[0].1, 0);
    assert_eq!(outer.fields[1].1, 8);
    assert_eq!((outer.layout.size, outer.layout.align), (24, 8));
}

#[test]
fn size_is_multiple_of_align_everywhere() {
    // Invariant (§3): every layout's size is a multiple of its align (enables tight array strides).
    let env = easy_lang_compiler::schema::parse(
        "struct A { a: i64, b: u8, c: u16 } struct B { x: bool, y: A, z: [i64] } enum E { P, Q }").unwrap();
    let mut tys = vec![
        Type::Bool, Type::Str, Type::I64, Type::U64,
        Type::List(Box::new(Type::Bool)),
        Type::Optional(Box::new(Type::I64)),
        Type::Result(Box::new(Type::Str), Box::new(Type::I64)),
        Type::Named("A".into()), Type::Named("B".into()), Type::Named("E".into()),
    ];
    tys.push(Type::List(Box::new(Type::Named("A".into()))));
    for t in &tys {
        let l = abi::layout_of(&env, t).unwrap();
        assert_eq!(l.size % l.align, 0, "size%align for {:?} ({} % {})", t, l.size, l.align);
    }
}

#[test]
fn float_layouts_f32_f64() {
    let env = TypeEnv::new();
    // f32 = 4 bytes/align 4; f64 = 8 bytes/align 8 (additive v1: new type, no existing bytes change)
    let f32l = abi::layout_of(&env, &Type::Float { bits: 32 }).unwrap();
    assert_eq!((f32l.size, f32l.align), (4, 4), "f32");
    let f64l = abi::layout_of(&env, &Type::Float { bits: 64 }).unwrap();
    assert_eq!((f64l.size, f64l.align), (8, 8), "f64");
}

#[test]
fn struct_with_floats_fields_offsets() {
    // struct F { a: f32, b: f64, c: i32 } -> a@0(4), b aligned 8 @8(8), c @16(4) -> size 24 align 8
    let env = easy_lang_compiler::schema::parse("struct F { a: f32, b: f64, c: i32 }").unwrap();
    let f = abi::struct_layout(&env, "F", &mut Vec::new()).unwrap();
    assert_eq!(f.fields[0].1, 0);
    assert_eq!(f.fields[1].1, 8);
    assert_eq!(f.fields[2].1, 16);
    assert_eq!((f.layout.size, f.layout.align), (24, 8));
}

#[test]
fn handle_is_opaque_u64_8_8() {
    // Handle = opaque module-scoped id (u64): 8 bytes / align 8. ABI never sees the object layout.
    let env = TypeEnv::new();
    let l = abi::layout_of(&env, &Type::Handle).unwrap();
    assert_eq!((l.size, l.align), (8, 8), "handle = u64 id");
}

#[test]
fn struct_with_handle_field() {
    // struct H { id: i64, res: handle } -> id@0(8), res@8(8) -> size 16 align 8
    let env = easy_lang_compiler::schema::parse("struct H { id: i64, res: handle }").unwrap();
    let h = abi::struct_layout(&env, "H", &mut Vec::new()).unwrap();
    assert_eq!(h.fields[0].1, 0);
    assert_eq!(h.fields[1].1, 8);
    assert_eq!((h.layout.size, h.layout.align), (16, 8));
}
