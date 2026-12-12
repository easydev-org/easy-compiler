//! Flint frontend (M1 subset) — variables, assignment, `if`/`while`, `return`,
//! comparisons, and function calls.
//!
//! Grammar (M1):
//!   program := item*
//!   item    := "fn" ident "(" params? ")" ("->" type)? block
//!   block   := "{" stmt* "}"
//!   stmt    := "let" ident (":" type)? "=" expr ";"
//!            | ident "=" expr ";"
//!            | "if" expr block ("else" block)?
//!            | "while" expr block
//!            | "return" expr? ";"
//!            | expr ";"
//!   expr    := cmp
//!   cmp     := add (("=="|"!="|"<"|">"|"<="|">=") add)?
//!   add     := mul (("+"|"-") mul)*
//!   mul     := unary (("*"|"/"|"%") unary)*
//!   unary   := "-" unary | primary
//!   primary := int | "true" | "false" | ident "(" args? ")" | ident | "(" expr ")"
//!
//! Types are i64/bool for M1; richer types follow. This module is language-only
//! (the backend and ELF writer are unchanged).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone)]
pub struct Program {
    pub funcs: Vec<Func>,
    /// struct declarations: name -> ordered (field, type-name) where type-name is
    /// "i64"/"bool"/"<Struct>" or "ref <T>" resolved later.
    pub structs: Vec<StructDecl>,
    pub entry_off: u64,
}

#[derive(Clone, Debug)]
pub struct StructDecl {
    pub name: String,
    /// Generic type parameters (`struct Page<T>` -> ["T"]). Empty = non-generic.
    pub params: Vec<String>,
    pub fields: Vec<(String, String)>, // (field, type text like "i64","ref Vec","Pair")
}

fn block_has_yield(b: &Block) -> bool { b.stmts.iter().any(stmt_has_yield_f) }
fn stmt_has_yield_f(s: &Stmt) -> bool {
    match s {
        Stmt::Yield(_) => true,
        Stmt::If { then, els, .. } => block_has_yield(then) || els.as_ref().map(block_has_yield).unwrap_or(false),
        Stmt::While { body, .. } => block_has_yield(body),
        Stmt::Switch { arms, .. } => arms.iter().any(|a| block_has_yield(&a.body)),
        _ => false,
    }
}

#[derive(Clone)]
pub struct Func {
    pub name: String,
    /// (param name, type text) — type text like "i64", "ref Vec".
    pub params: Vec<(String, String)>,
    /// declared return type text ("i64" default, "ref T", "Struct", "[T; N]").
    pub ret_ty: String,
    /// generic type parameters (`fn f<T>(x: T)` -> ["T"]). Empty = non-generic.
    pub type_params: Vec<String>,
    pub body: Block,
    /// True if this function contains a `yield` (a generator).
    pub is_gen: bool,
    /// `export fn` — part of the library's typed-ABI surface (linkable by other
    /// easy languages with zero marshalling).
    pub is_export: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Let { name: String, ty: Option<String>, init: Expr },
    /// `let name: Type;` — declared local (struct slots zero-initialized; scalars 0).
    LetDecl { name: String, ty: String },
    Assign { name: String, value: Expr },
    /// `base.field = value;` (base may be a ref; auto-deref)
    FieldAssign { base: Expr, field: String, value: Expr },
    /// `base[idx] = value;`
    IndexAssign { base: Expr, idx: Expr, value: Expr },
    If { cond: Expr, then: Block, els: Option<Block> },
    While { cond: Expr, body: Block },
    Return(Option<Expr>),
    /// `yield e;` — suspend the enclosing generator, producing `e`.
    Yield(Expr),
    Expr(Expr),
    /// `defer <stmt>;` — runs at block exit and on return (LIFO).
    Defer(alloc::boxed::Box<Stmt>),
    /// `break;` / `continue;` inside a loop.
    Break,
    Continue,
    /// `switch v { case k {..} case a..=b {..} case a..b {..} default {..} }`
    Switch { subject: Expr, arms: Vec<SwitchArm> },
    /// `for i in a..b { .. }` (exclusive) / `for i in a..=b { .. }` (inclusive).
    For { var: String, start: Expr, end: Expr, inclusive: bool, body: Block },
    /// `import name;` — bring another module (same language) into scope.
    Import { name: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwitchArm {
    /// `None` = default arm.
    pub pat: Option<SwitchPat>,
    pub body: Block,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SwitchPat {
    One(Expr),
    /// `a..b` / `a..=b`
    Range { lo: Expr, hi: Expr, inclusive: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Int(i64),
    Bool(bool),
    Var(String),
    Call { name: String, args: Vec<Expr> },
    Binary { op: BinOp, lhs: alloc::boxed::Box<Expr>, rhs: alloc::boxed::Box<Expr> },
    Unary { neg: bool, e: alloc::boxed::Box<Expr> },
    /// `base.field` — auto-deref if base is a ref.
    Field { base: alloc::boxed::Box<Expr>, field: String },
    /// `&expr` — explicit address-of (usually inserted automatically).
    AddrOf(alloc::boxed::Box<Expr>),
    /// `base[i]` — indexing (base is an array local or ref-to-array).
    Index { base: alloc::boxed::Box<Expr>, idx: alloc::boxed::Box<Expr> },
    /// `module.func(args)` — a call into an imported module (module is a language-
    /// neutral IR module; this is the surface form shared by the whole family).
    PathCall { module: String, func: String, args: Vec<Expr> },
    /// `[a, b, c]` — a list literal (dynamic length, heap list like every other language).
    ArrayLit(Vec<Expr>),
    /// `recv.method(args)` — collection/string methods (shared SSA builtins).
    Method { recv: alloc::boxed::Box<Expr>, name: String, args: Vec<Expr> },
    /// `|x| expr` / `|a, x| expr` — an inline lambda for map/filter/fold.
    Lambda(Vec<String>, alloc::boxed::Box<Expr>),
    /// A lambda lifted to a top-level function (first-class closure value); holds its index.
    Closure(u16),
    /// `{k: v, ...}` — a map literal (in expression position).
    MapLit(Vec<(Expr, Expr)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp { Add, Sub, Mul, Div, Rem, Eq, Ne, Lt, Gt, Le, Ge }

// ---------------- lexer ----------------
#[derive(Clone, PartialEq, Debug)]
enum Tok {
    Fn, Let, If, Else, While, Return, Yield, True, False, Struct, Ref, Export, Defer,
    Switch, Case, Default, For, Break, Continue, As, Import,
    Ident(String), Int(i64),
    LParen, RParen, LBrace, RBrace, LBracket, RBracket, Semi, Comma, Colon, Arrow,
    Plus, Minus, Star, Slash, Percent, Assign, Dot, Amp, Pipe,
    EqEq, Ne, Lt, Gt, Le, Ge,
    DotDot, DotDotEq,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => { while i < b.len() && b[i] != b'\n' { i += 1; } }
            b'(' => { out.push(Tok::LParen); i += 1; }
            b')' => { out.push(Tok::RParen); i += 1; }
            b'{' => { out.push(Tok::LBrace); i += 1; }
            b'[' => { out.push(Tok::LBracket); i += 1; }
            b']' => { out.push(Tok::RBracket); i += 1; }
            b'}' => { out.push(Tok::RBrace); i += 1; }
            b';' => { out.push(Tok::Semi); i += 1; }
            b',' => { out.push(Tok::Comma); i += 1; }
            b':' => { out.push(Tok::Colon); i += 1; }
            b'+' => { out.push(Tok::Plus); i += 1; }
            b'*' => { out.push(Tok::Star); i += 1; }
            b'%' => { out.push(Tok::Percent); i += 1; }
            b'.' if i + 2 < b.len() && b[i + 1] == b'.' && b[i + 2] == b'=' => { out.push(Tok::DotDotEq); i += 3; }
            b'.' if i + 1 < b.len() && b[i + 1] == b'.' => { out.push(Tok::DotDot); i += 2; }
            b'.' => { out.push(Tok::Dot); i += 1; }
            b'&' => { out.push(Tok::Amp); i += 1; }
            b'|' => { out.push(Tok::Pipe); i += 1; }
            b'-' if i + 1 < b.len() && b[i + 1] == b'>' => { out.push(Tok::Arrow); i += 2; }
            b'-' => { out.push(Tok::Minus); i += 1; }
            b'/' => { out.push(Tok::Slash); i += 1; }
            b'=' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::EqEq); i += 2; }
            b'=' => { out.push(Tok::Assign); i += 1; }
            b'!' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ne); i += 2; }
            b'<' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Le); i += 2; }
            b'>' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ge); i += 2; }
            b'<' => { out.push(Tok::Lt); i += 1; }
            b'>' => { out.push(Tok::Gt); i += 1; }
            b'0'..=b'9' => {
                let s = i;
                while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                out.push(Tok::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| "flint: bad int".to_string())?));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w {
                    "export" => Tok::Export, "defer" => Tok::Defer, "fn" => Tok::Fn, "let" => Tok::Let, "if" => Tok::If, "else" => Tok::Else,
                    "while" => Tok::While, "return" => Tok::Return, "yield" => Tok::Yield,
                    "switch" => Tok::Switch, "case" => Tok::Case, "default" => Tok::Default,
                    "for" => Tok::For, "break" => Tok::Break, "continue" => Tok::Continue,
                    "as" => Tok::As, "import" => Tok::Import,
                    "true" => Tok::True, "false" => Tok::False,
                    "struct" => Tok::Struct, "ref" => Tok::Ref,
                    _ => Tok::Ident(w.to_string()),
                });
            }
            _ => return Err(alloc::format!("flint: unexpected byte 0x{:02x}", c)),
        }
    }
    Ok(out)
}

struct P { t: Vec<Tok>, i: usize }
impl P {
    fn peek(&self) -> Option<&Tok> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<Tok> { let t = self.t.get(self.i).cloned(); self.i += 1; t }
    fn eat(&mut self, w: &Tok) -> Result<(), String> {
        if self.peek() == Some(w) { self.i += 1; Ok(()) }
        else { Err(alloc::format!("flint: expected {:?}, got {:?}", w, self.peek())) }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.bump() {
            Some(Tok::Ident(s)) => Ok(s),
            o => Err(alloc::format!("flint: expected ident, got {:?}", o)),
        }
    }
}

/// Parse Flint source into a Program.

fn parse_type_text(p: &mut P) -> Result<String, String> {
    if let Some(Tok::Ref) = p.peek() {
        p.i += 1;
        let inner = parse_type_text(p)?;
        return Ok(alloc::format!("ref {}", inner));
    }
    if let Some(Tok::LBracket) = p.peek() {
        p.i += 1;
        let elem = parse_type_text(p)?;
        // `[T]` is a dynamic list; `[T; N]` is a fixed array.
        if let Some(Tok::Semi) = p.peek() {
            p.i += 1;
            let n = match p.bump() { Some(Tok::Int(v)) => v, o => return Err(alloc::format!("flint: array size, got {:?}", o)) };
            p.eat(&Tok::RBracket)?;
            return Ok(alloc::format!("[{}; {}]", elem, n));
        }
        p.eat(&Tok::RBracket)?;
        return Ok(alloc::format!("[{}]", elem));
    }
    let n = p.ident()?;
    // generic type application `Name<A, B>` -> text "Name<A,B>" (monomorphized later)
    if let Some(Tok::Lt) = p.peek() {
        p.i += 1;
        let mut args: Vec<String> = Vec::new();
        while p.peek() != Some(&Tok::Gt) {
            args.push(parse_type_text(p)?);
            if let Some(Tok::Comma) = p.peek() { p.i += 1; }
        }
        p.eat(&Tok::Gt)?;
        return Ok(alloc::format!("{}<{}>", n, args.join(",")));
    }
    Ok(n)
}

pub fn parse(src: &str) -> Result<Program, String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0 };
    let mut funcs = Vec::new();
    let mut structs = Vec::new();
    while p.peek().is_some() {
        if let Some(Tok::Import) = p.peek() {
            p.i += 1;
            let _name = p.ident()?;
            p.eat(&Tok::Semi)?;
            continue;
        }
        if let Some(Tok::Struct) = p.peek() {
            p.i += 1;
            let name = p.ident()?;
            let mut params: Vec<String> = Vec::new();
            if let Some(Tok::Lt) = p.peek() {
                p.i += 1;
                while p.peek() != Some(&Tok::Gt) {
                    params.push(p.ident()?);
                    if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&Tok::Gt)?;
            }
            p.eat(&Tok::LBrace)?;
            let mut fields = Vec::new();
            while p.peek() != Some(&Tok::RBrace) {
                let f = p.ident()?;
                p.eat(&Tok::Colon)?;
                let ty = parse_type_text(&mut p)?;
                fields.push((f, ty));
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::RBrace)?;
            structs.push(StructDecl { name, params, fields });
            continue;
        }
        let is_export = if let Some(Tok::Export) = p.peek() { p.i += 1; true } else { false };
        p.eat(&Tok::Fn)?;
        let name = p.ident()?;
        let mut type_params: Vec<String> = Vec::new();
        if let Some(Tok::Lt) = p.peek() {
            p.i += 1;
            while p.peek() != Some(&Tok::Gt) {
                type_params.push(p.ident()?);
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::Gt)?;
        }
        p.eat(&Tok::LParen)?;
        let mut params = Vec::new();
        while p.peek() != Some(&Tok::RParen) {
            let pn = p.ident()?;
            let ty = if let Some(Tok::Colon) = p.peek() { p.i += 1; parse_type_text(&mut p)? } else { "i64".into() };
            params.push((pn, ty));
            if let Some(Tok::Comma) = p.peek() { p.i += 1; }
        }
        p.eat(&Tok::RParen)?;
        let ret_ty = if let Some(Tok::Arrow) = p.peek() { p.i += 1; parse_type_text(&mut p)? } else { "i64".into() };
        let body = parse_block(&mut p)?;
        let is_gen = block_has_yield(&body);
        funcs.push(Func { name, params, ret_ty, type_params, body, is_export, is_gen });
    }
    if funcs.is_empty() { return Err("flint: no functions".to_string()); }
    Ok(Program { funcs, structs, entry_off: 0 })
}

fn parse_block(p: &mut P) -> Result<Block, String> {
    p.eat(&Tok::LBrace)?;
    let mut stmts = Vec::new();
    while p.peek() != Some(&Tok::RBrace) {
        stmts.push(parse_stmt(p)?);
    }
    p.eat(&Tok::RBrace)?;
    Ok(Block { stmts })
}


fn assign_from_lvalue(lhs: Expr, value: Expr) -> Stmt {
    match lhs {
        Expr::Var(name) => Stmt::Assign { name, value },
        Expr::Field { base, field } => Stmt::FieldAssign { base: *base, field, value },
        Expr::Index { base, idx } => Stmt::IndexAssign { base: *base, idx: *idx, value },
        _ => Stmt::Expr(value), // fallback (shouldn't happen)
    }
}

fn parse_stmt(p: &mut P) -> Result<Stmt, String> {
    match p.peek().cloned() {
        Some(Tok::Defer) => {
            p.i += 1;
            let inner = parse_stmt(p)?;
            return Ok(Stmt::Defer(alloc::boxed::Box::new(inner)));
        }
        Some(Tok::Let) => {
            p.i += 1;
            let name = p.ident()?;
            let mut decl_ty: Option<String> = None;
            if let Some(Tok::Colon) = p.peek() { p.i += 1; decl_ty = Some(parse_type_text(p)?); }
            // `let x: T;` (no initializer) => declared slot
            if let Some(Tok::Semi) = p.peek() {
                let ty = decl_ty.ok_or_else(|| "flint: let without initializer needs a type".to_string())?;
                p.i += 1;
                return Ok(Stmt::LetDecl { name, ty });
            }
            p.eat(&Tok::Assign)?;
            let init = parse_expr(p)?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Let { name, ty: decl_ty, init })
        }
        Some(Tok::If) => {
            p.i += 1;
            let cond = parse_expr(p)?;
            let then = parse_block(p)?;
            let els = if let Some(Tok::Else) = p.peek() {
                p.i += 1;
                if let Some(Tok::If) = p.peek() {
                    // else if -> nested if in a block
                    let nested = parse_stmt(p)?;
                    Some(Block { stmts: alloc::vec![nested] })
                } else {
                    Some(parse_block(p)?)
                }
            } else { None };
            Ok(Stmt::If { cond, then, els })
        }
        Some(Tok::While) => {
            p.i += 1;
            let cond = parse_expr(p)?;
            let body = parse_block(p)?;
            Ok(Stmt::While { cond, body })
        }
        Some(Tok::As) => unreachable!("'as' is not a statement"),
        Some(Tok::Import) => {
            p.i += 1;
            let name = p.ident()?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Import { name })
        }
        Some(Tok::Break) => { p.i += 1; p.eat(&Tok::Semi)?; Ok(Stmt::Break) }
        Some(Tok::Continue) => { p.i += 1; p.eat(&Tok::Semi)?; Ok(Stmt::Continue) }
        Some(Tok::For) => {
            p.i += 1;
            let var = p.ident()?;
            match p.bump() {
                Some(Tok::Ident(k)) if k == "in" => {}
                o => return Err(alloc::format!("flint: expected 'in' in for, got {:?}", o)),
            }
            let start = parse_expr(p)?;
            let inclusive = match p.bump() {
                Some(Tok::DotDotEq) => true,
                Some(Tok::DotDot) => false,
                o => return Err(alloc::format!("flint: expected '..'/'..=' in for, got {:?}", o)),
            };
            let end = parse_expr(p)?;
            let body = parse_block(p)?;
            Ok(Stmt::For { var, start, end, inclusive, body })
        }
        Some(Tok::Switch) => {
            p.i += 1;
            let subject = parse_expr(p)?;
            p.eat(&Tok::LBrace)?;
            let mut arms: Vec<SwitchArm> = Vec::new();
            while p.peek() != Some(&Tok::RBrace) {
                let pat = match p.peek() {
                    Some(Tok::Case) => {
                        p.i += 1;
                        let lo = parse_expr(p)?;
                        let pat = match p.peek() {
                            Some(Tok::DotDot) => { p.i += 1; let hi = parse_expr(p)?; SwitchPat::Range { lo, hi, inclusive: false } }
                            Some(Tok::DotDotEq) => { p.i += 1; let hi = parse_expr(p)?; SwitchPat::Range { lo, hi, inclusive: true } }
                            _ => SwitchPat::One(lo),
                        };
                        Some(pat)
                    }
                    Some(Tok::Default) => { p.i += 1; None }
                    o => return Err(alloc::format!("flint: expected case/default in switch, got {:?}", o)),
                };
                let body = parse_block(p)?;
                arms.push(SwitchArm { pat, body });
            }
            p.eat(&Tok::RBrace)?;
            Ok(Stmt::Switch { subject, arms })
        }
        Some(Tok::Return) => {
            p.i += 1;
            let e = if let Some(Tok::Semi) = p.peek() { None } else { Some(parse_expr(p)?) };
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Return(e))
        }
        Some(Tok::Yield) => {
            p.i += 1;
            let e = parse_expr(p)?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Yield(e))
        }
        // assignment: ident "=" ...   (lookahead: ident followed by '=')
        Some(Tok::Ident(_)) => {
            // Parse an expression first; if an '=' follows, it's an assignment to
            // an lvalue (var / field / index).
            let lhs = parse_expr(p)?;
            if let Some(Tok::Assign) = p.peek() {
                p.i += 1;
                let value = parse_expr(p)?;
                p.eat(&Tok::Semi)?;
                return Ok(assign_from_lvalue(lhs, value));
            }
            p.eat(&Tok::Semi)?;
            return Ok(Stmt::Expr(lhs));
            let e = parse_expr(p)?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Expr(e))
        }
        _ => {
            let e = parse_expr(p)?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Expr(e))
        }
    }
}

fn parse_expr(p: &mut P) -> Result<Expr, String> { parse_cmp(p) }

fn parse_cmp(p: &mut P) -> Result<Expr, String> {
    let lhs = parse_add(p)?;
    let op = match p.peek() {
        Some(Tok::EqEq) => Some(BinOp::Eq), Some(Tok::Ne) => Some(BinOp::Ne),
        Some(Tok::Lt) => Some(BinOp::Lt), Some(Tok::Gt) => Some(BinOp::Gt),
        Some(Tok::Le) => Some(BinOp::Le), Some(Tok::Ge) => Some(BinOp::Ge),
        _ => None,
    };
    if let Some(op) = op {
        p.i += 1;
        let rhs = parse_add(p)?;
        Ok(Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() })
    } else {
        Ok(lhs)
    }
}

fn parse_add(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_mul(p)?;
    loop {
        let op = match p.peek() { Some(Tok::Plus) => BinOp::Add, Some(Tok::Minus) => BinOp::Sub, _ => break };
        p.i += 1;
        let rhs = parse_mul(p)?;
        lhs = Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() };
    }
    Ok(lhs)
}

fn parse_mul(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_unary(p)?;
    loop {
        let op = match p.peek() {
            Some(Tok::Star) => BinOp::Mul, Some(Tok::Slash) => BinOp::Div, Some(Tok::Percent) => BinOp::Rem,
            _ => break,
        };
        p.i += 1;
        let rhs = parse_unary(p)?;
        lhs = Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() };
    }
    Ok(lhs)
}

fn parse_unary(p: &mut P) -> Result<Expr, String> {
    if let Some(Tok::Minus) = p.peek() {
        p.i += 1;
        let e = parse_unary(p)?;
        return Ok(Expr::Unary { neg: true, e: e.into() });
    }
    if let Some(Tok::Amp) = p.peek() {
        p.i += 1;
        let e = parse_unary(p)?;
        return Ok(Expr::AddrOf(e.into()));
    }
    parse_primary(p)
}

fn parse_primary(p: &mut P) -> Result<Expr, String> {
    let base = parse_primary_atom(p)?;
    Ok(parse_field_chain(p, base))
}

fn parse_field_chain(p: &mut P, mut base: Expr) -> Expr {
    loop {
        match p.peek() {
            Some(Tok::Dot) => {
                p.i += 1;
                match p.peek().cloned() {
                    Some(Tok::Ident(f)) => {
                        p.i += 1;
                        // `.name(args)` is a method call; a bare `.name` is field access.
                        if let Some(Tok::LParen) = p.peek() {
                            p.i += 1;
                            let mut args = Vec::new();
                            while p.peek() != Some(&Tok::RParen) {
                                match parse_expr(p) { Ok(a) => args.push(a), Err(_) => break }
                                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                            }
                            let _ = p.eat(&Tok::RParen);
                            base = Expr::Method { recv: base.into(), name: f, args };
                        } else {
                            base = Expr::Field { base: base.into(), field: f };
                        }
                    }
                    _ => break,
                }
            }
            Some(Tok::LBracket) => {
                p.i += 1;
                match parse_expr(p) {
                    Ok(idx) => {
                        if p.eat(&Tok::RBracket).is_err() { break; }
                        base = Expr::Index { base: base.into(), idx: idx.into() };
                    }
                    Err(_) => break,
                }
            }
            _ => break,
        }
    }
    base
}

fn parse_primary_atom(p: &mut P) -> Result<Expr, String> {
    match p.bump() {
        Some(Tok::Int(v)) => Ok(Expr::Int(v)),
        Some(Tok::True) => Ok(Expr::Bool(true)),
        Some(Tok::False) => Ok(Expr::Bool(false)),
        Some(Tok::LParen) => { let e = parse_expr(p)?; p.eat(&Tok::RParen)?; Ok(e) }
        Some(Tok::Pipe) => {
            // `|params| expr` lambda
            let mut params = Vec::new();
            while let Some(Tok::Ident(n)) = p.peek().cloned() {
                p.i += 1; params.push(n);
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::Pipe)?;
            let body = parse_expr(p)?;
            Ok(Expr::Lambda(params, alloc::boxed::Box::new(body)))
        }
        Some(Tok::LBrace) => {
            // `{k: v, ...}` map literal in expression position (blocks are only after control kw).
            let mut items = Vec::new();
            while p.peek() != Some(&Tok::RBrace) {
                let k = parse_expr(p)?; p.eat(&Tok::Colon)?; let v = parse_expr(p)?;
                items.push((k, v));
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::RBrace)?;
            Ok(Expr::MapLit(items))
        }
        Some(Tok::LBracket) => {
            // `[a, b, c]` list literal (a fixed `[T; N]` only appears in type position).
            let mut items = Vec::new();
            while p.peek() != Some(&Tok::RBracket) {
                items.push(parse_expr(p)?);
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::RBracket)?;
            Ok(Expr::ArrayLit(items))
        }
        Some(Tok::Ident(name)) => {
            // `module.func(args)` — a cross-module call (family IR). Distinguish
            // from field access `base.field` by the `(` after the second ident.
            if let (Some(Tok::Dot), Some(Tok::Ident(_))) = (p.peek(), p.t.get(p.i + 1)) {
                if let Some(Tok::LParen) = p.t.get(p.i + 2) {
                    p.i += 1; // '.'
                    let func = p.ident()?;
                    p.eat(&Tok::LParen)?;
                    let mut args = Vec::new();
                    while p.peek() != Some(&Tok::RParen) {
                        args.push(parse_expr(p)?);
                        if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                    }
                    p.eat(&Tok::RParen)?;
                    return Ok(Expr::PathCall { module: name, func, args });
                }
            }
            if let Some(Tok::LParen) = p.peek() {
                p.i += 1;
                let mut args = Vec::new();
                while p.peek() != Some(&Tok::RParen) {
                    args.push(parse_expr(p)?);
                    if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&Tok::RParen)?;
                Ok(Expr::Call { name, args })
            } else {
                Ok(Expr::Var(name))
            }
        }
        o => Err(alloc::format!("flint: expected expression, got {:?}", o)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn parses_fn_with_params_and_return() {
        let p = parse("fn add(a: i64, b: i64) -> i64 { return a + b; }").unwrap();
        assert_eq!(p.funcs.len(), 1);
        assert_eq!(p.funcs[0].name, "add");
        assert_eq!(p.funcs[0].params, vec![("a".to_string(), "i64".to_string()), ("b".to_string(), "i64".to_string())]);
    }

    #[test]
    fn parses_let_if_while() {
        let p = parse("fn f() -> i64 { let x = 1; let y = 2; while x < y { x = x + 1; } if x == y { return x; } else { return 0; } }").unwrap();
        assert_eq!(p.funcs[0].body.stmts.len(), 4); // let, let, while, if
    }

    #[test]
    fn parses_calls_and_operators() {
        let p = parse("fn f() -> i64 { return g(1, 2) * 3 - 4 % 2; }").unwrap();
        match &p.funcs[0].body.stmts[0] {
            Stmt::Return(Some(Expr::Binary { op: BinOp::Sub, .. })) => {}
            s => panic!("unexpected: {:?}", s),
        }
    }

    #[test]
    fn precedence() {
        // 1 + 2 * 3 parses as 1 + (2*3)
        let p = parse("fn f() -> i64 { return 1 + 2 * 3; }").unwrap();
        match &p.funcs[0].body.stmts[0] {
            Stmt::Return(Some(Expr::Binary { op: BinOp::Add, rhs, .. })) => {
                assert!(matches!(**rhs, Expr::Binary { op: BinOp::Mul, .. }));
            }
            s => panic!("bad: {:?}", s),
        }
    }

    #[test]
    fn parses_switch_for_break_continue() {
        let p = parse("fn f(x: i64) -> i64 { switch x { case 0 { return 1; } case 1..=3 { return 2; } default { return 0; } } }").unwrap();
        assert!(matches!(p.funcs[0].body.stmts[0], Stmt::Switch { .. }));
        let p2 = parse("fn g() -> i64 { for i in 0..10 { if i == 3 { continue; } if i == 5 { break; } } return 0; }").unwrap();
        match &p2.funcs[0].body.stmts[0] {
            Stmt::For { var, inclusive, .. } => { assert_eq!(var, "i"); assert!(!inclusive); }
            s => panic!("unexpected {:?}", s),
        }
    }

    #[test]
    fn parses_typed_let() {
        let p = parse("fn f() -> i64 { let x: ref [i64; 8] = a; return 0; }").unwrap();
        match &p.funcs[0].body.stmts[0] {
            Stmt::Let { ty: Some(t), .. } => assert_eq!(t, "ref [i64; 8]"),
            s => panic!("unexpected: {:?}", s),
        }
    }

    #[test]
    fn parses_defer() {
        let p = parse("fn f() -> i64 { defer g(); return 1; }").unwrap();
        assert!(matches!(p.funcs[0].body.stmts[0], Stmt::Defer(_)));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("fn f( {").is_err());
        assert!(parse("").is_err());
    }
}
