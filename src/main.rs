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
