// Float (f32/f64) in the canonical ABI + IPC marshal codec: additive v1 types. Layout is pinned in
// tests/abi_v1.rs; here we verify the IPC byte encoding is little-endian and round-trips.
use easy_lang_compiler::marshal::{self, Value};
use easy_lang_compiler::types::{Type, TypeEnv};

#[test]
fn f64_roundtrips_little_endian() {
    let env = TypeEnv::new();
    let ty = Type::Float { bits: 64 };
    let mut buf = Vec::new();
    marshal::encode(&env, &ty, &Value::Float(3.5), &mut buf).unwrap();
    // 3.5f64 LE = 00 00 00 00 00 00 0c 40
    assert_eq!(buf, vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x40]);
    assert_eq!(marshal::decode(&env, &ty, &buf, &mut 0usize).unwrap(), Value::Float(3.5));
}

#[test]
fn f32_roundtrips_4_bytes() {
    let env = TypeEnv::new();
    let ty = Type::Float { bits: 32 };
    let mut buf = Vec::new();
    marshal::encode(&env, &ty, &Value::Float(1.5), &mut buf).unwrap();
    assert_eq!(buf.len(), 4, "f32 = 4 bytes on the wire");
    // 1.5f32 LE = 00 00 c0 3f
    assert_eq!(buf, vec![0x00, 0x00, 0xc0, 0x3f]);
    assert_eq!(marshal::decode(&env, &ty, &buf, &mut 0usize).unwrap(), Value::Float(1.5));
}
