//! `easyc` — the easy compiler driver (host binary).
//!
//! Modes:
//!   easyc <input.easy> [-o out.elf]                 compile to easyos ELF
//!   easyc <input.easy> --check-schema <schema>      type-check against a schema
//!                                                    (multi-language interop demo:
//!                                                     types defined once in the
//!                                                     schema, imported here)

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        eprintln!("usage: easyc <input.easy> [-o out.elf | --check-schema <schema>]");
        std::process::exit(2);
    }
    // --gen-stubs <schema> <interface>: print the generated stub surface.
    if argv[0] == "--gen-stubs" {
        let (sp, iname) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(b)) => (a, b),
            _ => { eprintln!("usage: easyc --gen-stubs <schema> <interface>"); std::process::exit(2); }
        };
        let schema_src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = easy_compiler::schema::parse(&schema_src).unwrap_or_else(|e| { eprintln!("schema: {}", e); std::process::exit(1) });
        match easy_compiler::stub::Interface::new(&env, iname) {
            Ok(i) => {
                println!("// generated client+server stubs for interface `{}` ({} methods)", iname, i.methods.len());
                for (id, m) in i.methods.iter().enumerate() {
                    let params: Vec<String> = m.params.iter().map(|(n,t)| format!("{}: {:?}", n, t)).collect();
                    let ret = m.ret.as_ref().map(|t| format!("{:?}", t)).unwrap_or_else(|| "()".into());
                    println!("//   {id}: {}({}) -> {}", m.name, params.join(", "), ret);
                }
                println!("// client: iface.client_encode(method_id, args) -> bytes; send over transport");
                println!("// server: serve_one(&iface, &mut handler, req) -> reply bytes");
            }
            Err(e) => { eprintln!("stub error: {:?}", e); std::process::exit(1); }
        }
        return;
    }

    let input = &argv[0];
    let mut output: Option<String> = None;
    let mut schema_path: Option<String> = None;
    let mut i = 1;
    while i < argv.len() {
        match argv[i].as_str() {
            "-o" => { output = argv.get(i + 1).cloned(); i += 2; }
            "--check-schema" => { schema_path = argv.get(i + 1).cloned(); i += 2; }
            other => { eprintln!("unknown arg: {}", other); std::process::exit(2); }
        }
    }

    let src = match std::fs::read_to_string(input) {
        Ok(s) => s,
        Err(e) => { eprintln!("read error: {}", e); std::process::exit(1); }
    };

    // Multi-language interop: import a schema's shared types and type-check.
    if let Some(sp) = schema_path {
        let schema_src = match std::fs::read_to_string(&sp) {
            Ok(s) => s,
            Err(e) => { eprintln!("schema read error: {}", e); std::process::exit(1); }
        };
        let env = match easy_compiler::schema::parse(&schema_src) {
            Ok(env) => env,
            Err(e) => { eprintln!("schema error: {}", e); std::process::exit(1); }
        };
        match easy_compiler::interop::check_program(&src, &env) {
            Ok(lets) => {
                println!("OK: {} annotation(s) type-check against {} ({} schema type(s)):",
                         lets.len(), sp, env.names().count());
                for l in &lets {
                    println!("  let {}: {:?}", l.name, l.ty);
                }
            }
            Err(e) => { eprintln!("type error: {}", e); std::process::exit(1); }
        }
        return;
    }

    // Normal compile.
    let output = output.unwrap_or_else(|| {
        let stem = input.strip_suffix(".easy").unwrap_or(input);
        format!("{}.elf", stem)
    });
    match easy_compiler::compile_source(&src) {
        Ok(elf) => {
            if let Err(e) = std::fs::write(&output, &elf) {
                eprintln!("write error: {}", e);
                std::process::exit(1);
            }
            println!("compiled {} -> {} ({} bytes)", input, output, elf.len());
        }
        Err(e) => { eprintln!("compile error: {}", e); std::process::exit(1); }
    }
}
