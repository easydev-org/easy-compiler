use easy_lang_compiler::{flint_ssa, ssa_native};
fn run(name: &str, src_path: &str) -> i32 {
    let src = std::fs::read_to_string(src_path).unwrap();
    let p = flint_ssa::lower_ssa(&src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/{}_{}.elf", name, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    std::process::Command::new(&path).status().unwrap().code().unwrap_or(-1)
}
#[test] fn fiber_ping_pong() { assert_eq!(run("fiber","examples/fiber.fl"), 3); }
#[test] fn fibers_round_robin() { assert_eq!(run("rr","examples/fibers_rr.fl"), 6); }
