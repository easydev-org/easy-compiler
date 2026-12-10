//! `easyc` — the easy compiler driver (host binary).
//!
//! Usage: easyc <input.easy> [-o output.elf]
//! Reads easy source, compiles it to a loadable easyos ELF, writes it out.

fn main() {
    let mut args = std::env::args().skip(1);
    let input = match args.next() {
        Some(p) => p,
        None => {
            eprintln!("usage: easyc <input.easy> [-o output.elf]");
            std::process::exit(2);
        }
    };
    let mut output = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "-o" => output = args.next(),
            other => {
                eprintln!("unknown arg: {}", other);
                std::process::exit(2);
            }
        }
    }
    let output = output.unwrap_or_else(|| {
        let stem = input.strip_suffix(".easy").unwrap_or(&input);
        format!("{}.elf", stem)
    });

    let src = match std::fs::read_to_string(&input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("read error: {}", e);
            std::process::exit(1);
        }
    };

    match easy_compiler::compile_source(&src) {
        Ok(elf) => {
            if let Err(e) = std::fs::write(&output, &elf) {
                eprintln!("write error: {}", e);
                std::process::exit(1);
            }
            println!("compiled {} -> {} ({} bytes)", input, output, elf.len());
        }
        Err(e) => {
            eprintln!("compile error: {}", e);
            std::process::exit(1);
        }
    }
}
