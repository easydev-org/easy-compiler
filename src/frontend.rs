//! Frontend for the *easy* language — placeholder subset.
//!
//! Grammar (current):
//!   program := "fn" ident "(" ")" "->" "i64" "{" expr "}"
//!   expr    := term (("+"|"-"|"*") term)*        (left-assoc, * binds tighter)
//!   term    := integer | "(" expr ")"
//!
//! This is intentionally minimal: it lets the entire compiler pipeline (parse →
//! IR → codegen → ELF) be built and verified before the real language is
//! specified. Replacing this module with the final grammar does not touch the
//! backend or ELF writer.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A parsed program: one or more functions. For now exactly one `main`.
pub struct Program {
    pub funcs: Vec<Func>,
    /// Offset of the entry function within the emitted code (0 for the single
    /// function case; computed by the backend once multiple funcs exist).
    pub entry_off: u64,
}

pub struct Func {
    pub name: String,
    pub body: Expr,
}

#[derive(Clone, Debug)]
pub enum Expr {
    Int(i64),
    Add(alloc::boxed::Box<Expr>, alloc::boxed::Box<Expr>),
    Sub(alloc::boxed::Box<Expr>, alloc::boxed::Box<Expr>),
    Mul(alloc::boxed::Box<Expr>, alloc::boxed::Box<Expr>),
}

// ---- tokenizer ----
#[derive(Clone, PartialEq, Debug)]
enum Tok {
    Fn, Ident(String), Arrow, LParen, RParen, LBrace, RBrace,
    Plus, Minus, Star, Int(i64), I64,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'-' if i + 1 < b.len() && b[i + 1] == b'>' => { out.push(Tok::Arrow); i += 2; }
            b'(' => { out.push(Tok::LParen); i += 1; }
            b')' => { out.push(Tok::RParen); i += 1; }
            b'{' => { out.push(Tok::LBrace); i += 1; }
            b'}' => { out.push(Tok::RBrace); i += 1; }
            b'+' => { out.push(Tok::Plus); i += 1; }
            b'-' => { out.push(Tok::Minus); i += 1; }
            b'*' => { out.push(Tok::Star); i += 1; }
            b'0'..=b'9' => {
                let s = i;
                while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                let v: i64 = core::str::from_utf8(&b[s..i]).unwrap().parse()
                    .map_err(|_| "bad integer".to_string())?;
                out.push(Tok::Int(v));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                match w {
                    "fn" => out.push(Tok::Fn),
                    "i64" => out.push(Tok::I64),
                    _ => out.push(Tok::Ident(w.to_string())),
                }
            }
            _ => return Err(alloc::format!("unexpected byte 0x{:02x}", c)),
        }
    }
    Ok(out)
}

struct P { t: Vec<Tok>, i: usize }
impl P {
    fn peek(&self) -> Option<&Tok> { self.t.get(self.i) }
    fn eat(&mut self, want: &Tok) -> Result<(), String> {
        if self.peek() == Some(want) { self.i += 1; Ok(()) }
        else { Err(alloc::format!("expected {:?}, got {:?}", want, self.peek())) }
    }
}

/// Parse Flint source into a Program.
pub fn parse(src: &str) -> Result<Program, String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0 };
    let mut funcs = Vec::new();
    while p.peek().is_some() {
        p.eat(&Tok::Fn)?;
        let name = match p.peek().cloned() {
            Some(Tok::Ident(s)) => { p.i += 1; s }
            other => return Err(alloc::format!("expected fn name, got {:?}", other)),
        };
        p.eat(&Tok::LParen)?;
        p.eat(&Tok::RParen)?;
        p.eat(&Tok::Arrow)?;
        p.eat(&Tok::I64)?;
        p.eat(&Tok::LBrace)?;
        let body = parse_expr(&mut p)?;
        p.eat(&Tok::RBrace)?;
        funcs.push(Func { name, body });
    }
    if funcs.is_empty() {
        return Err("no functions".to_string());
    }
    Ok(Program { funcs, entry_off: 0 })
}

fn parse_expr(p: &mut P) -> Result<Expr, String> { parse_add(p) }

fn parse_add(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_mul(p)?;
    loop {
        match p.peek() {
            Some(Tok::Plus) => { p.i += 1; let rhs = parse_mul(p)?; lhs = Expr::Add(lhs.into(), rhs.into()); }
            Some(Tok::Minus) => { p.i += 1; let rhs = parse_mul(p)?; lhs = Expr::Sub(lhs.into(), rhs.into()); }
            _ => break,
        }
    }
    Ok(lhs)
}
fn parse_mul(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_atom(p)?;
    while let Some(Tok::Star) = p.peek() {
        p.i += 1; let rhs = parse_atom(p)?; lhs = Expr::Mul(lhs.into(), rhs.into());
    }
    Ok(lhs)
}
fn parse_atom(p: &mut P) -> Result<Expr, String> {
    match p.peek().cloned() {
        Some(Tok::Int(v)) => { p.i += 1; Ok(Expr::Int(v)) }
        Some(Tok::LParen) => { p.i += 1; let e = parse_expr(p)?; p.eat(&Tok::RParen)?; Ok(e) }
        Some(Tok::Minus) => { p.i += 1; let e = parse_atom(p)?; Ok(Expr::Sub(Expr::Int(0).into(), e.into())) }
        other => Err(alloc::format!("expected expression, got {:?}", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_return() {
        let p = parse("fn main() -> i64 { 42 }").unwrap();
        assert_eq!(p.funcs.len(), 1);
        assert_eq!(p.funcs[0].name, "main");
        assert!(matches!(p.funcs[0].body, Expr::Int(42)));
    }

    #[test]
    fn parses_arithmetic_precedence() {
        let p = parse("fn main() -> i64 { 1 + 2 * 3 }").unwrap();
        // should be Add(1, Mul(2,3))
        match &p.funcs[0].body {
            Expr::Add(l, r) => {
                assert!(matches!(**l, Expr::Int(1)));
                assert!(matches!(**r, Expr::Mul(_, _)));
            }
            _ => panic!("expected Add at root"),
        }
    }

    #[test]
    fn parses_parens() {
        let p = parse("fn main() -> i64 { (1 + 2) * 3 }").unwrap();
        match &p.funcs[0].body {
            Expr::Mul(l, _) => assert!(matches!(**l, Expr::Add(_, _))),
            _ => panic!("expected Mul at root"),
        }
    }

    #[test]
    fn rejects_bad() {
        assert!(parse("fn main( { }").is_err());
        assert!(parse("").is_err());
    }
}
