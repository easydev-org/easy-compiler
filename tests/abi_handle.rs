// Opaque Handle: a u64 id that crosses the boundary as a plain integer; the object stays module-side.
// This is how closures/async/class instances travel WITHOUT the ABI expressing their layout.
use easy_lang_compiler::marshal::{self, Value};
use easy_lang_compiler::types::{Type, TypeEnv};

#[test]
fn handle_marshal_roundtrip() {
    let env = TypeEnv::new();
    let mut buf = Vec::new();
    marshal::encode(&env, &Type::Handle, &Value::Handle(0x0102_0304_0506_0708), &mut buf).unwrap();
    assert_eq!(buf.len(), 8, "handle on the wire = 8 bytes");
    assert_eq!(buf, vec![0x08,0x07,0x06,0x05,0x04,0x03,0x02,0x01], "little-endian u64");
    assert_eq!(marshal::decode(&env, &Type::Handle, &buf, &mut 0usize).unwrap(),
               Value::Handle(0x0102_0304_0506_0708));
}
