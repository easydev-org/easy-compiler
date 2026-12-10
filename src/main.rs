//! `easyc` — the easy compiler driver (host binary).
//!
//! Modes:
//!   easyc <input.fl> [-o out.elf]                 compile to easyos ELF
//!   easyc <input.fl> --check-schema <schema>      type-check against a schema
//!                                                    (multi-language interop demo:
//!                                                     types defined once in the
//!                                                     schema, imported here)

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        eprintln!("usage: easyc <input.fl> [-o out.elf | --check-schema <schema>]");
        std::process::exit(2);
    }
    // --surface-layout <ddl|proto|schema> <file> <type>: parse with the given
    // surface language and print the typed ABI layout (proves they share the IR).
    if argv[0] == "--surface-layout" {
        let (kind, file, tn) = match (argv.get(1), argv.get(2), argv.get(3)) {
            (Some(a), Some(b), Some(c)) => (a.clone(), b.clone(), c.clone()),
            _ => { eprintln!("usage: easyc --surface-layout <ddl|proto|schema> <file> <type>"); std::process::exit(2); }
        };
        let src = std::fs::read_to_string(&file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = match kind.as_str() {
            "ddl" => easy_compiler::ddl::parse(&src),
            "proto" => easy_compiler::proto::parse(&src),
            "schema" => easy_compiler::schema::parse(&src),
            other => { eprintln!("unknown surface: {}", other); std::process::exit(2); }
        }.unwrap_or_else(|e| { eprintln!("parse: {}", e); std::process::exit(1) });
        match easy_compiler::abi::struct_layout(&env, &tn, &mut Vec::new()) {
            Ok(sl) => {
                println!("[{}] struct {}  size={} align={}", kind, tn, sl.layout.size, sl.layout.align);
                for (f, off, t) in &sl.fields { println!("  +{:<3} {}: {:?}", off, f, t); }
            }
            Err(e) => { eprintln!("layout error: {:?}", e); std::process::exit(1); }
        }
        return;
    }

    // --lib-abi <file.fl> [name]: print the typed-ABI descriptor of exported fns.
    if argv[0] == "--lib-abi" {
        let file = match argv.get(1) { Some(f) => f, None => { eprintln!("usage: easyc --lib-abi <file.fl> [name]"); std::process::exit(2); } };
        let name = argv.get(2).cloned().unwrap_or_else(|| "lib".to_string());
        let src = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1); });
        let prog = easy_compiler::frontend::parse(&src).unwrap_or_else(|e| { eprintln!("parse: {}", e); std::process::exit(1); });
        let abi = easy_compiler::library::library_abi(&prog);
        print!("{}", abi.render(&name));
        return;
    }

    // --layout <schema> <type>: print the schema-derived typed ABI layout.
    if argv[0] == "--layout" {
        let (sp, tn) = match (argv.get(1), argv.get(2)) {
            (Some(a), Some(b)) => (a, b),
            _ => { eprintln!("usage: easyc --layout <schema> <type>"); std::process::exit(2); }
        };
        let src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = easy_compiler::schema::parse(&src).unwrap_or_else(|e| { eprintln!("schema: {}", e); std::process::exit(1) });
        if let Some(easy_compiler::types::TypeDef::Struct { fields }) = env.get(tn) {
            match easy_compiler::abi::struct_layout(&env, tn, &mut Vec::new()) {
                Ok(sl) => {
                    println!("struct {}  size={} align={}", tn, sl.layout.size, sl.layout.align);
                    for (f, off, t) in &sl.fields {
                        println!("  +{:<3} {}: {:?}", off, f, t);
                    }
                }
                Err(e) => { eprintln!("layout error: {:?}", e); std::process::exit(1); }
            }
            let _ = fields;
        } else {
            // non-struct: just print size/align
            match easy_compiler::abi::layout_of(&env, &easy_compiler::types::Type::Named(tn.to_string())) {
                Ok(l) => println!("{tn}  size={} align={}", l.size, l.align),
                Err(e) => { eprintln!("layout error: {:?}", e); std::process::exit(1); }
            }
        }
        return;
    }

    // --manifest <schema>: emit the language-neutral interface manifest (WIT-style).
    if argv[0] == "--manifest" {
        let sp = match argv.get(1) { Some(a) => a, None => { eprintln!("usage: easyc --manifest <schema>"); std::process::exit(2); } };
        let src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = easy_compiler::schema::parse(&src).unwrap_or_else(|e| { eprintln!("schema: {}", e); std::process::exit(1) });
        print!("{}", easy_compiler::manifest::full_manifest(&env));
        return;
    }

    // --check-calls <schema> <iface>: type-check `recv.method(args)` calls.
    if argv[0] == "--check-calls" {
        let (sp, iname, file) = match (argv.get(1), argv.get(2), argv.get(3)) {
            (Some(a), Some(b), Some(c)) => (a, b, c),
            _ => { eprintln!("usage: easyc --check-calls <schema> <iface> <file.fl>"); std::process::exit(2); }
        };
        let schema_src = std::fs::read_to_string(sp).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        let env = easy_compiler::schema::parse(&schema_src).unwrap_or_else(|e| { eprintln!("schema: {}", e); std::process::exit(1) });
        let prog = std::fs::read_to_string(file).unwrap_or_else(|e| { eprintln!("read: {}", e); std::process::exit(1) });
        // derive bindings from `let <name>: <Iface>` let-annotations matching iface
        let binds: Vec<(String, String)> = easy_compiler::interop::scan_lets(&prog)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|l| match l.ty { easy_compiler::types::Type::Named(n) if &n == iname => Some((l.name, n)), _ => None })
            .collect();
        match easy_compiler::callcheck::check_calls(&env, &binds, &prog) {
            Ok(calls) => {
                println!("OK: {} call(s) type-checked against interface {}", calls.len(), iname);
                for c in &calls { println!("  {}.{}({} arg(s))", c.recv, c.method, c.args.len()); }
            }
            Err(e) => { eprintln!("call type error: {:?}", e); std::process::exit(1); }
        }
        return;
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
    let mut target = easy_elf::Target::Easyos;
    let mut i = 1;
    while i < argv.len() {
        match argv[i].as_str() {
            "-o" => { output = argv.get(i + 1).cloned(); i += 2; }
            "--check-schema" => { schema_path = argv.get(i + 1).cloned(); i += 2; }
            "--target" => {
                target = match argv.get(i + 1).map(|s| s.as_str()) {
                    Some("linux") => easy_elf::Target::Linux,
                    Some("easyos") | None => easy_elf::Target::Easyos,
                    Some(other) => { eprintln!("unknown target: {}", other); std::process::exit(2); }
                };
                i += 2;
            }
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
        let stem = input.strip_suffix(".fl").unwrap_or(input);
        format!("{}.elf", stem)
    });
    match easy_compiler::compile_source_for(&src, target) {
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
