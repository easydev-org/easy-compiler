//! **Direct SSA compiler for the golike / kotlinlike / dartlike dialects** — the same
//! surface as `ir::mini`, but it emits the canonical [`crate::ssa::Program`] directly (no
//! intermediate stack IR). This lets the script dialects reach SSA without a stack-IR round trip.
//!
//! It reuses the `FnBuilder` (virtual registers + block params) so `if`/`while`/`for`/
//! `break`/`continue` thread live variables through phis automatically.

use crate::ssa::{BinOp, FnBuilder, Program as SsaProgram, ProgramBuilder, Reg, Ty, VecOp};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
enum Tk { Int(i64), Str(String), Id(String), Op(String) }

fn lex(src: &str) -> Vec<Tk> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c.is_ascii_digit() {
            let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            o.push(Tk::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().unwrap_or(0)));
            continue;
        }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; }
            o.push(Tk::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); i += 1; continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            o.push(Tk::Id(core::str::from_utf8(&b[s..i]).unwrap().to_string())); continue;
        }
        if c == b'=' && i + 1 < b.len() && b[i + 1] == b'=' { o.push(Tk::Op("==".into())); i += 2; continue; }
        if c == b'!' && i + 1 < b.len() && b[i + 1] == b'=' { o.push(Tk::Op("!=".into())); i += 2; continue; }
        if c == b'<' && i + 1 < b.len() && b[i + 1] == b'=' { o.push(Tk::Op("<=".into())); i += 2; continue; }
        if c == b'>' && i + 1 < b.len() && b[i + 1] == b'=' { o.push(Tk::Op(">=".into())); i += 2; continue; }
        if c == b'&' && i + 1 < b.len() && b[i + 1] == b'&' { o.push(Tk::Op("and".into())); i += 2; continue; }
        if c == b'|' && i + 1 < b.len() && b[i + 1] == b'|' { o.push(Tk::Op("or".into())); i += 2; continue; }
        if c == b'|' { o.push(Tk::Op("|".into())); i += 1; continue; }
        let one = |o: &mut Vec<Tk>, s: &str, i: &mut usize| { o.push(Tk::Op(s.to_string())); *i += 1; };
        match c {
            b'<' => one(&mut o, "<", &mut i), b'>' => one(&mut o, ">", &mut i),
            b'+' => one(&mut o, "+", &mut i), b'-' => one(&mut o, "-", &mut i),
            b'*' => one(&mut o, "*", &mut i), b'/' => one(&mut o, "/", &mut i),
            b'%' => one(&mut o, "%", &mut i), b'(' => one(&mut o, "(", &mut i),
            b')' => one(&mut o, ")", &mut i), b'[' => one(&mut o, "[", &mut i),
            b']' => one(&mut o, "]", &mut i), b'.' => one(&mut o, ".", &mut i),
            b'{' => one(&mut o, "{", &mut i), b'}' => one(&mut o, "}", &mut i),
            b';' => one(&mut o, ";", &mut i), b',' => one(&mut o, ",", &mut i),
            b':' if i + 1 < b.len() && b[i + 1] == b'=' => { o.push(Tk::Op(":=".into())); i += 2; }
            b':' => one(&mut o, ":", &mut i),
            b'=' => one(&mut o, "=", &mut i),
            _ => { i += 1; }
        }
    }
    o
}

pub struct Dialect { pub print_kw: &'static str }

/// What kind of storage a name refers to.
#[derive(Clone)]
enum Var { Scalar, Array(u16), Vec, StrList, List, ListOfList, Closure } // Closure = a function value

struct Ci {
    toks: Vec<Tk>,
    /// function name -> index (declaration order)
    fns: BTreeMap<String, u16>,
    /// current function's local kind table
    vars: BTreeMap<String, Var>,
    print_kw: String,
    gens: alloc::collections::BTreeSet<u16>,
}

impl Ci {
    fn peek(&self, p: usize) -> Option<&Tk> { self.toks.get(p) }
    fn expect(&self, p: usize, op: &str) -> Result<usize, String> {
        match self.peek(p) { Some(Tk::Op(o)) if o == op => Ok(p + 1), o => Err(alloc::format!("expected `{}`, got {:?}", op, o)) }
    }
}

fn binop_of(op: &str) -> Option<BinOp> {
    Some(match op {
        "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div, "%" => BinOp::Mod,
        "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt, ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge,
        _ => return None,
    })
}

/// Parse a full function definition list and compile each to SSA. Entry is `main` (or first).
pub fn compile_program(src: &str, d: &Dialect) -> Result<SsaProgram, String> {
    let toks = lex(src);
    // Pass 1: signatures
    struct Def { name: String, params: Vec<String>, bs: usize, be: usize, is_gen: bool, is_async: bool }
    let mut defs: Vec<Def> = Vec::new();
    let mut p = 0usize;
    while p < toks.len() {
        if let Some(Tk::Id(w)) = toks.get(p) {
            if w == "async" && matches!(toks.get(p + 1), Some(Tk::Id(x)) if x == "func" || x == "fn") {
                // async func: parse as a normal func starting at p+1, then mark is_async.
                let mut q = p + 2;
                let name = match toks.get(q) { Some(Tk::Id(n)) => n.clone(), _ => return Err("func name expected".into()) };
                q += 1;
                let mut params = Vec::new();
                if matches!(toks.get(q), Some(Tk::Op(o)) if o == "(") {
                    q += 1;
                    while !matches!(toks.get(q), Some(Tk::Op(o)) if o == ")") { if let Some(Tk::Id(pn)) = toks.get(q) { params.push(pn.clone()); } q += 1; }
                    q += 1;
                }
                while !matches!(toks.get(q), Some(Tk::Op(o)) if o == "{") { if q >= toks.len() { return Err("func body expected".into()); } q += 1; }
                q += 1;
                let bs = q;
                let mut depth = 1;
                while q < toks.len() { match toks.get(q) { Some(Tk::Op(o)) if o == "{" => depth += 1, Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { break; } }, _ => {} } q += 1; }
                let is_gen = (bs..q).any(|t| matches!(toks.get(t), Some(Tk::Id(w)) if w == "yield"));
                defs.push(Def { name, params, bs, be: q, is_gen, is_async: true });
                p = q + 1;
                continue;
            }
            if w == "func" || w == "fn" {
                let name = match toks.get(p + 1) { Some(Tk::Id(n)) => n.clone(), _ => return Err("func name expected".into()) };
                let mut q = p + 2;
                let mut params = Vec::new();
                if matches!(toks.get(q), Some(Tk::Op(o)) if o == "(") {
                    q += 1;
                    while !matches!(toks.get(q), Some(Tk::Op(o)) if o == ")") {
                        if let Some(Tk::Id(pn)) = toks.get(q) { params.push(pn.clone()); }
                        q += 1;
                    }
                    q += 1;
                }
                while !matches!(toks.get(q), Some(Tk::Op(o)) if o == "{") { if q >= toks.len() { return Err("func body expected".into()); } q += 1; }
                q += 1;
                let bs = q;
                let mut depth = 1;
                while q < toks.len() {
                    match toks.get(q) { Some(Tk::Op(o)) if o == "{" => depth += 1, Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { break; } }, _ => {} }
                    q += 1;
                }
                let is_gen = (bs..q).any(|t| matches!(toks.get(t), Some(Tk::Id(w)) if w == "yield"));
                defs.push(Def { name, params, bs, be: q, is_gen, is_async: false });
                p = q + 1;
                continue;
            }
        }
        p += 1;
    }
    if defs.is_empty() { return Err("no functions".into()); }
    let main_pos = defs.iter().position(|d| d.name == "main").unwrap_or(0);
    defs.swap(0, main_pos);
    let mut fns: BTreeMap<String, u16> = BTreeMap::new();
    for (i, d) in defs.iter().enumerate() { fns.insert(d.name.clone(), i as u16); }

    let dialect_pk = d.print_kw;
    let mut pb = ProgramBuilder::new();
    let gens: alloc::collections::BTreeSet<u16> = defs.iter().enumerate().filter(|(_, d)| d.is_gen).map(|(i, _)| i as u16).collect();
    for d in &defs {
        let params: Vec<(&str, Ty)> = d.params.iter().map(|p| (p.as_str(), Ty::I64)).collect();
        let mut b = FnBuilder::new(&d.name, &params);
        b.gens = gens.clone();
        let mut ci = Ci { toks: toks[d.bs..d.be].to_vec(), fns: fns.clone(), vars: BTreeMap::new(), print_kw: dialect_pk.to_string(), gens: gens.clone() };
        for pn in &d.params { ci.vars.insert(pn.clone(), Var::Scalar); }
        let mut q = 0usize;
        while q < ci.toks.len() { q = stmt(&mut b, &mut ci, q)?; }
        // fall-through returns 0 (Halt handled by finish)
        pb.add(b.finish());
    }
    pb.build()
}

fn stmt(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<usize, String> {
    match ci.peek(p) {
        Some(Tk::Id(w)) if w == "if" => {
            let mut p = p + 1;
            let (cond, np) = bool_expr(b, ci, p)?;
            p = np;
            p = ci.expect(p, "{")?;
            // capture then-tokens & else-tokens as ranges by brace matching
            let then_start = p;
            let then_end = match_brace(&ci.toks, then_start)?;
            // is there `else`?
            let mut after = then_end + 1;
            let mut else_range: Option<(usize, usize)> = None;
            let mut else_if: Option<usize> = None;
            if matches!(ci.peek(after), Some(Tk::Id(k)) if k == "else") {
                after += 1;
                if matches!(ci.peek(after), Some(Tk::Id(k)) if k == "if") {
                    else_if = Some(after);
                } else {
                    let es = ci.expect(after, "{")?;
                    let ee = match_brace(&ci.toks, es)?;
                    else_range = Some((es, ee));
                    after = ee + 1;
                }
            }
            // We must lower the branches with the SAME token buffer; use a temporary Ci clone
            // sharing fns/vars by cloning the token slice into each arm.
            let base_toks = ci.toks.clone();
            let then_toks = base_toks[then_start..then_end].to_vec();
            let else_toks = else_range.map(|(s, e)| base_toks[s..e].to_vec());
            let else_if_pos = else_if;
            // snapshot vars for each arm
            let vars_snap = ci.vars.clone();
            let fns = ci.fns.clone();
            let pk = ci.print_kw.clone();
            let mut result: Result<(), String> = Ok(());
            // We need two closures; but FnBuilder::if_else takes FnOnce each. Use a shared
            // collected error via the closure return.
            let mut then_ci = Ci { toks: then_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone() };
            // For else-if, lower the remainder after `else` as a nested if by capturing it.
            let ei_toks = else_if_pos.map(|s| base_toks[s..].to_vec());
            let mut else_ci = Ci {
                toks: match &else_toks { Some(t) => t.clone(), None => ei_toks.clone().unwrap_or_default() },
                fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone(),
            };
            b.if_else(cond,
                |bb| { let mut q = 0usize; while q < then_ci.toks.len() { q = stmt(bb, &mut then_ci, q).map_err(crate::ssa::SsaError::Msg)?; } Ok(()) },
                |bb| { let mut q = 0usize; while q < else_ci.toks.len() { q = stmt(bb, &mut else_ci, q).map_err(crate::ssa::SsaError::Msg)?; } Ok(()) },
            ).map_err(|e| alloc::format!("{}", e))?;
            let _ = &mut result;
            Ok(after)
        }
        Some(Tk::Id(w)) if w == "break" => { b.break_loop().map_err(|e| alloc::format!("{}", e))?; Ok(p + 1) }
        Some(Tk::Id(w)) if w == "continue" => { b.continue_loop().map_err(|e| alloc::format!("{}", e))?; Ok(p + 1) }
        Some(Tk::Id(w)) if w == "while" => {
            let p = p + 1;
            // extract condition tokens up to `{` and body to matching `}`
            let mut q = p;
            while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "{") { if q >= ci.toks.len() { return Err("while body expected".into()); } q += 1; }
            let cond_toks = ci.toks[p..q].to_vec();
            let body_start = ci.expect(q, "{")?;
            let body_end = match_brace(&ci.toks, body_start)?;
            let body_toks = ci.toks[body_start..body_end].to_vec();
            let vars_snap = ci.vars.clone();
            let fns = ci.fns.clone(); let pk = ci.print_kw.clone();
            let mut cond_ci = Ci { toks: cond_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone() };
            let mut body_ci = Ci { toks: body_toks, fns: fns, vars: vars_snap, print_kw: pk, gens: ci.gens.clone() };
            b.while_loop(
                |bb| {
                    let (c, _) = bool_expr(bb, &mut cond_ci, 0).map_err(crate::ssa::SsaError::Msg)?;
                    Ok(c)
                },
                |bb| {
                    let mut q = 0usize;
                    while q < body_ci.toks.len() { q = stmt(bb, &mut body_ci, q).map_err(crate::ssa::SsaError::Msg)?; }
                    Ok(())
                },
            ).map_err(|e| alloc::format!("{}", e))?;
            Ok(body_end + 1)
        }
        Some(Tk::Id(w)) if w == "for" => {
            // C-style: `for init; cond; post { body }`  (init: name := expr / = expr / let name = expr)
            let mut p = p + 1;
            let init_is_decl = matches!(ci.peek(p), Some(Tk::Id(k)) if k == "let" || k == "var" || k == "val");
            let mp = if init_is_decl { p + 1 } else { p };
            let iname = match ci.peek(mp) { Some(Tk::Id(n)) => n.clone(), _ => return Err("for init name expected".into()) };
            p = mp + 2; // skip name and := or =
            let (iv, nq) = bool_expr(b, ci, p)?; p = nq;
            b.define(&iname, iv);
            if !ci.vars.contains_key(&iname) { ci.vars.insert(iname.clone(), Var::Scalar); }
            p = ci.expect(p, ";")?;
            // cond tokens up to ';'
            let mut q = p;
            while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ";") { if q >= ci.toks.len() { return Err("for cond expected".into()); } q += 1; }
            let cond_toks = ci.toks[p..q].to_vec();
            p = q + 1; // skip ';'
            // post tokens up to '{'
            let mut r = p;
            while !matches!(ci.peek(r), Some(Tk::Op(o)) if o == "{") { if r >= ci.toks.len() { return Err("for body expected".into()); } r += 1; }
            let post_toks = ci.toks[p..r].to_vec();
            let body_start = ci.expect(r, "{")?;
            let body_end = match_brace(&ci.toks, body_start)?;
            let body_toks = ci.toks[body_start..body_end].to_vec();
            let vars_snap = ci.vars.clone();
            let fns = ci.fns.clone(); let pk = ci.print_kw.clone();
            let mut cond_ci = Ci { toks: cond_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone() };
            let mut body_ci = Ci { toks: body_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone() };
            let mut post_ci = Ci { toks: post_toks, fns, vars: vars_snap, print_kw: pk, gens: ci.gens.clone() };
            // `for_loop` puts `post` in a dedicated latch block, so `continue` still runs it.
            b.for_loop(
                |bb| { let (c, _) = bool_expr(bb, &mut cond_ci, 0).map_err(crate::ssa::SsaError::Msg)?; Ok(c) },
                |bb| {
                    let mut q = 0usize;
                    while q < post_ci.toks.len() { q = stmt(bb, &mut post_ci, q).map_err(crate::ssa::SsaError::Msg)?; }
                    Ok(())
                },
                |bb| {
                    let mut q = 0usize;
                    while q < body_ci.toks.len() { q = stmt(bb, &mut body_ci, q).map_err(crate::ssa::SsaError::Msg)?; }
                    Ok(())
                },
            ).map_err(|e| alloc::format!("{}", e))?;
            Ok(body_end + 1)
        }
        Some(Tk::Id(w)) if w.as_str() == ci.print_kw.trim() || w == "print" || w == "println" || w == "write" => {
            let mut p = p + 1;
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == "(") { p += 1; }
            let (r, np) = bool_expr(b, ci, p)?;
            p = np;
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == ")") { p += 1; }
            b.print(r);
            Ok(p)
        }
        Some(Tk::Id(w)) if w == "let" || w == "var" || w == "val" => {
            let mut p = p + 1;
            let name = match ci.peek(p) { Some(Tk::Id(n)) => { p += 1; n.clone() }, _ => return Err("name expected".into()) };
            // array decl `name : [T; N]`
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == ":") && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "[") {
                let mut q = p + 2;
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ";" || o == "]") { q += 1; }
                let n = if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ";") {
                    let nv = match ci.peek(q + 1) { Some(Tk::Int(v)) => *v as u16, _ => return Err("array size expected".into()) };
                    q += 2; nv
                } else { q += 1; 0 };
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "]") { q += 1; }
                q += 1;
                let dim = b.const_i64(n as i64);
                let arr = b.zeros(&[dim]);
                b.define(&name, arr);
                ci.vars.insert(name, Var::Array(n));
                return Ok(q);
            }
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == "=") { p += 1; }
            // `let f = nameOfFunction` -> a first-class closure value (function pointer).
            if let Some(Tk::Id(fname)) = ci.peek(p).cloned() {
                let next_is_term = matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == ";" || o == "}");
                if next_is_term {
                    if let Some(&fi) = ci.fns.get(&fname) {
                        let cl = b.make_closure(fi, &[]);
                        b.define(&name, cl);
                        ci.vars.insert(name, Var::Closure);
                        return Ok(p + 1);
                    }
                }
            }
            // Detect `... .split(...)` initialiser -> mark the var as a string-list (so later [i]/.len()
            // use list ops, giving string elements) rather than a numeric array.
            let is_split = { let mut q = p; let mut found = false; while let Some(t) = ci.peek(q) { match t { Tk::Op(o) if o == ";" || o == "}" => break, Tk::Id(id) if id == "split" => { found = true; break; }, _ => {} } q += 1; } found };
            let is_list_lit = matches!(ci.peek(p), Some(Tk::Op(o)) if o == "[");
            // Producing methods that yield a list (reversed/sorted) also mark the var as a list.
            let is_gen_call = { if let (Some(Tk::Id(fname)), Some(Tk::Op(o))) = (ci.peek(p).cloned(), ci.peek(p + 1).cloned()) { if o == "(" { ci.fns.get(&fname).map(|fi| ci.gens.contains(fi)).unwrap_or(false) } else { false } } else { false } };
            let is_listoflist = { let mut q = p; let mut found = false; while let Some(t) = ci.peek(q) { match t { Tk::Op(o) if o == ";" || o == "}" => break, Tk::Id(id) if id == "zip" || id == "enumerate" => { found = true; break; }, _ => {} } q += 1; } found };
            let is_list_method = { let mut q = p; let mut found = false; while let Some(t) = ci.peek(q) { match t { Tk::Op(o) if o == ";" || o == "}" => break, Tk::Id(id) if id == "reversed" || id == "reverse" || id == "sorted" || id == "map" || id == "filter" || id == "distinct" || id == "take" || id == "drop" || id == "skip" || id == "zip" || id == "enumerate" => { found = true; break; }, _ => {} } q += 1; } found };
            let (r, np) = bool_expr(b, ci, p)?;
            b.define(&name, r);
            ci.vars.insert(name, if is_split { Var::StrList } else if is_listoflist { Var::ListOfList } else if is_list_lit || is_list_method || is_gen_call { Var::List } else { Var::Scalar });
            Ok(np)
        }
        Some(Tk::Id(w)) if w == "send" => {
            let mut p = p + 1;
            let (v, nq) = cmp_expr(b, ci, p)?; p = nq;
            if matches!(ci.peek(p), Some(Tk::Id(k)) if k == "to") { p += 1; }
            let to = match ci.peek(p) { Some(Tk::Int(n)) => { p += 1; *n }, _ => 0 };
            let tor = b.const_i64(to);
            b.send_msg_to(tor, v);
            Ok(p)
        }
        Some(Tk::Id(w)) if w == "recv" => {
            let mut p = p + 1;
            // optional target name: `recv name`
            let r = b.recv_msg();
            if let Some(Tk::Id(name)) = ci.peek(p).cloned() { b.define(&name, r); ci.vars.insert(name, Var::Scalar); p += 1; }
            Ok(p)
        }
        Some(Tk::Id(w)) if w == "yield" => {
            let mut p = p + 1;
            let (r, np) = bool_expr(b, ci, p)?;
            b.yield_val(r);
            Ok(np)
        }
        Some(Tk::Id(w)) if w == "return" => {
            let p = p + 1;
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == "}") { let z = b.const_i64(0); b.ret(z); Ok(p) }
            else { let (r, np) = bool_expr(b, ci, p)?; b.ret(r); Ok(np) }
        }
        Some(Tk::Id(_)) => {
            // assignment / method-call statement / index-set
            let name = match ci.peek(p) { Some(Tk::Id(n)) => n.clone(), _ => unreachable!() };
            // name[idx] = val
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "[") {
                let base = match ci.vars.get(&name) { Some(Var::Array(_)) => b.load(&name).map_err(|e| alloc::format!("{}", e))?, _ => return Err(alloc::format!("index-set on non-array `{}`", name)) };
                let mut q = p + 2;
                let (idx, nq) = bool_expr(b, ci, q)?; q = nq;
                q = ci.expect(q, "]")?;
                q = ci.expect(q, "=")?;
                let (val, nq2) = bool_expr(b, ci, q)?; q = nq2;
                // ArrOp is 1-based; golike arrays are 0-based
                let one = b.const_i64(1);
                let idx1 = b.bin(BinOp::Add, idx, one);
                b.arr_set(&[base, idx1, val]);
                return Ok(q);
            }
            // method statement a.push(v)
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == ".") {
                let (_, q) = factor(b, ci, p)?;
                return Ok(q);
            }
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "=") {
                let mut q = p + 2;
                let (r, nq) = bool_expr(b, ci, q)?; q = nq;
                b.define(&name, r);
                if !ci.vars.contains_key(&name) { ci.vars.insert(name, Var::Scalar); }
                return Ok(q);
            }
            Ok(p + 1)
        }
        Some(Tk::Op(o)) if o == "{" => { let p = p + 1; block(b, ci, p) }
        Some(Tk::Op(o)) if o == "}" => Ok(p),
        _ => Ok(p + 1),
    }
}

fn block(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<usize, String> {
    let mut q = p;
    while q < ci.toks.len() && !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "}") {
        q = stmt(b, ci, q)?;
    }
    Ok(if matches!(ci.peek(q), Some(Tk::Op(o)) if o == "}") { q + 1 } else { q })
}

/// Given index of `{`, return index of matching `}`.
fn match_brace(toks: &[Tk], open: usize) -> Result<usize, String> {
    // `open` is the index of the first token INSIDE the `{` (depth starts at 1).
    let mut depth = 1i32;
    let mut q = open;
    while q < toks.len() {
        match toks.get(q) { Some(Tk::Op(o)) if o == "{" => depth += 1, Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { return Ok(q); } }, _ => {} }
        q += 1;
    }
    Err("unbalanced braces".into())
}

// ---- expression compilation (produce a Reg) ----

fn bool_expr(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> { p_or(b, ci, p) }

/// Scan a `p_not`-level operand starting at `p`, returning the index just past it. Stops at
/// depth-0 `and`/`or` and at structural separators, so the RHS of a short-circuit operator
/// can be sliced and lowered *inside* the conditional branch.
fn scan_operand(toks: &[Tk], mut p: usize) -> usize {
    let mut depth = 0i32;
    while p < toks.len() {
        match &toks[p] {
            Tk::Op(o) => match o.as_str() {
                "(" | "[" => { depth += 1; p += 1; }
                ")" | "]" => { if depth == 0 { return p; } depth -= 1; p += 1; }
                "{" | "}" | "," | ";" | ":" | "]" => { if depth == 0 { return p; } p += 1; }
                _ => p += 1,
            },
            Tk::Id(w) => {
                if depth == 0 && matches!(w.as_str(), "and" | "or" | "then" | "else" | "to" | "in") {
                    return p;
                }
                p += 1;
            }
            _ => p += 1,
        }
    }
    p
}

fn operand_ci(ci: &Ci, toks: Vec<Tk>) -> Ci {
    Ci { toks, fns: ci.fns.clone(), vars: ci.vars.clone(), print_kw: ci.print_kw.clone(), gens: ci.gens.clone() }
}

/// After a list-producing method (map/filter/…), support a DIRECT postfix chain
/// (`xs.map(..).filter(..)`) or index (`zip(..)[0]`) on the result, even though factor normally
/// returns after one method. We bind the result to a temp var (so its list kind is known) and re-enter
/// factor on a synthesized `tmp . <rest>` token stream; the consumed synthetic count maps back to the
/// original token position.
fn chain_method(b: &mut FnBuilder, ci: &mut Ci, value: Reg, kind: Var, q: usize) -> Result<(Reg, usize), String> {
    if !(matches!(ci.peek(q), Some(Tk::Op(o)) if o == ".") || matches!(ci.peek(q), Some(Tk::Op(o)) if o == "[")) {
        return Ok((value, q));
    }
    let tmp = alloc::format!("__chain{}", value);
    b.define(&tmp, value);
    ci.vars.insert(tmp.clone(), kind.clone());
    let mut toks = alloc::vec::Vec::with_capacity(ci.toks.len() - q + 1);
    toks.push(Tk::Id(tmp.clone()));
    toks.extend_from_slice(&ci.toks[q..]);
    let mut ci2 = operand_ci(ci, toks);
    ci2.vars.insert(tmp.clone(), kind);
    let (r, used) = factor(b, &mut ci2, 0)?;
    // synthetic token 0 is `tmp`; tokens 1..used correspond to original q..
    Ok((r, q + (used.saturating_sub(1))))
}

fn p_or(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    let (mut acc, mut p) = p_and(b, ci, p)?;
    while matches!(ci.peek(p), Some(Tk::Id(w)) if w == "or") {
        p += 1;
        let end = scan_operand(&ci.toks, p);
        let rhs_toks = ci.toks[p..end].to_vec();
        let mut else_ci = operand_ci(ci, rhs_toks);
        let tmp = alloc::format!("__sc{}", p);
        b.define(&tmp, acc);
        let a = acc;
        b.if_else(acc,
            |bb| { bb.define(&tmp, a); Ok(()) },
            |bb| { let (r, _) = p_not(bb, &mut else_ci, 0)?; bb.define(&tmp, r); Ok(()) },
        ).map_err(|e| alloc::format!("{}", e))?;
        acc = b.load(&tmp).map_err(|e| alloc::format!("{}", e))?;
        p = end;
    }
    Ok((acc, p))
}

fn p_and(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    let (mut acc, mut p) = p_not(b, ci, p)?;
    while matches!(ci.peek(p), Some(Tk::Id(w)) if w == "and") {
        p += 1;
        let end = scan_operand(&ci.toks, p);
        let rhs_toks = ci.toks[p..end].to_vec();
        let mut then_ci = operand_ci(ci, rhs_toks);
        let tmp = alloc::format!("__sc{}", p);
        b.define(&tmp, acc);
        let a = acc;
        b.if_else(acc,
            |bb| { let (r, _) = p_not(bb, &mut then_ci, 0)?; bb.define(&tmp, r); Ok(()) },
            |bb| { bb.define(&tmp, a); Ok(()) },
        ).map_err(|e| alloc::format!("{}", e))?;
        acc = b.load(&tmp).map_err(|e| alloc::format!("{}", e))?;
        p = end;
    }
    Ok((acc, p))
}

fn p_not(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    if matches!(ci.peek(p), Some(Tk::Id(w)) if w == "not") {
        let (r, q) = cmp_expr(b, ci, p + 1)?;
        Ok((b.not(r), q))
    } else { cmp_expr(b, ci, p) }
}

fn cmp_expr(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    let (a, mut p) = expr(b, ci, p)?;
    if let Some(Tk::Op(o)) = ci.peek(p) {
        if let Some(op) = binop_of(o) {
            if op.is_compare() {
                p += 1;
                let (c, q) = expr(b, ci, p)?;
                return Ok((b.bin(op, a, c), q));
            }
        }
    }
    Ok((a, p))
}

fn expr(b: &mut FnBuilder, ci: &mut Ci, mut p: usize) -> Result<(Reg, usize), String> {
    let (mut a, mut np) = term(b, ci, p)?;
    p = np;
    while let Some(Tk::Op(o)) = ci.peek(p) {
        if o == "+" || o == "-" {
            let op = if o == "+" { BinOp::Add } else { BinOp::Sub };
            p += 1;
            let (c, q) = term(b, ci, p)?;
            a = b.bin(op, a, c);
            p = q;
        } else { break; }
        np = p; let _ = np;
    }
    Ok((a, p))
}

fn term(b: &mut FnBuilder, ci: &mut Ci, mut p: usize) -> Result<(Reg, usize), String> {
    let (mut a, mut np) = factor(b, ci, p)?;
    p = np;
    while let Some(Tk::Op(o)) = ci.peek(p) {
        let op = match o.as_str() { "*" => BinOp::Mul, "/" => BinOp::Div, "%" => BinOp::Mod, _ => break };
        p += 1;
        let (c, q) = factor(b, ci, p)?;
        a = b.bin(op, a, c);
        p = q;
        np = p; let _ = np;
    }
    Ok((a, p))
}

fn factor(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    match ci.peek(p).cloned() {
        Some(Tk::Int(v)) => Ok((b.const_i64(v), p + 1)),
        Some(Tk::Str(s)) => Ok((b.const_str(&s), p + 1)),
        Some(Tk::Op(o)) if o == "(" => { let (r, q) = bool_expr(b, ci, p + 1)?; let q = ci.expect(q, ")")?; Ok((r, q)) }
        Some(Tk::Op(o)) if o == "-" => { let (r, q) = factor(b, ci, p + 1)?; Ok((b.neg(r), q)) }
        // List literal `[a, b, c]` -> NewList (a real list, so collection builtins apply).
        Some(Tk::Op(o)) if o == "[" => {
            let mut q = p + 1;
            let mut elems: Vec<Reg> = Vec::new();
            while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "]") {
                let (r, nq) = bool_expr(b, ci, q)?; q = nq; elems.push(r);
                if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
            }
            q += 1;
            Ok((b.coll_op(crate::ssa::CollOp::NewList, &elems), q))
        }
        Some(Tk::Id(n)) if n == "await" => {
            // `await f(args)` -> spawn f(args) as a task, then await it.
            let np = p + 1;
            if let Some(Tk::Id(fname)) = ci.peek(np).cloned() {
                if matches!(ci.peek(np + 1), Some(Tk::Op(o)) if o == "(") {
                    if let Some(&fi) = ci.fns.get(&fname) {
                        let mut q = np + 2;
                        let mut args = Vec::new();
                        while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ")") {
                            let (r, nq) = bool_expr(b, ci, q)?; args.push(r); q = nq;
                            if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                        }
                        q += 1;
                        let h = b.spawn_task(fi, &args);
                        return Ok((b.await_task(h), q));
                    }
                }
            }
            // fall through: treat as a plain identifier (unlikely to be reached)
            let (r, q) = bool_expr(b, ci, np)?;
            Ok((r, q))
        }
        Some(Tk::Id(n)) => {
            // closure-value call: `f(args)` where f holds a function value.
            if matches!(ci.vars.get(&n), Some(Var::Closure)) && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") {
                let fv = b.load(&n).map_err(|e| alloc::format!("{}", e))?;
                let mut q = p + 2;
                let mut args = Vec::new();
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ")") {
                    let (r, nq) = bool_expr(b, ci, q)?; args.push(r); q = nq;
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                }
                q += 1;
                let r = match args.len() {
                    1 => b.call_ind(fv, args[0]),
                    2 => b.call_ind2(fv, args[0], args[1]),
                    _ => return Err("closure call supports 1 or 2 args on the SSA tier".into()),
                };
                return Ok((r, q));
            }
            // function call
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") && ci.fns.contains_key(&n) {
                let fi = ci.fns[&n];
                let mut q = p + 2;
                let mut args = Vec::new();
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ")") {
                    let (r, nq) = bool_expr(b, ci, q)?; args.push(r); q = nq;
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                }
                q += 1;
                if b.gens.contains(&fi) {
                    // generator call: collect all yields into a list
                    let gen = b.gen_new(fi, &args);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |br| { let t = br.const_bool(true); Ok(t) },
                        |br| {
                            let (val, found) = br.gen_step(gen);
                            let zero = br.const_i64(0);
                            let none = br.bin(BinOp::Eq, found, zero);
                            br.if_else(none, |c| { c.break_loop(); Ok(()) }, |c| { c.builtin(crate::ir::B::Append, &[acc, val], crate::ssa::Ty::Unit); Ok(()) })?;
                            Ok(())
                        }).map_err(|e| alloc::format!("{}", e))?;
                    return Ok((acc, q));
                }
                return Ok((b.call(fi, &args, Ty::I64), q));
            }
            // vec_new(cap)
            if n == "vec_new" && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") {
                let mut q = p + 2;
                let (_cap, nq) = bool_expr(b, ci, q)?; q = nq;
                q = ci.expect(q, ")")?;
                return Ok((b.vec_op(VecOp::New, &[]), q));
            }
            // method call
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == ".") {
                if let Some(Tk::Id(m)) = ci.peek(p + 2).cloned() {
                    let mut q = p + 3;
                    q = ci.expect(q, "(")?;
                    let recv = b.load(&n).unwrap_or_else(|_| b.const_i64(0));
                    match m.as_str() {
                        "len" => { q = ci.expect(q, ")")?; if matches!(ci.vars.get(&n), Some(Var::StrList) | Some(Var::List) | Some(Var::ListOfList)) { return Ok((b.coll_op(crate::ssa::CollOp::Len, &[recv]), q)); } return Ok((b.vec_op(VecOp::Len, &[recv]), q)); }
                        "chars" => { q = ci.expect(q, ")")?; return Ok((b.str_char_count(recv), q)); }
                        // String methods (shared SSA builtins): upper/lower/trim/find/replace/split/bytes.
                        "upper" | "uppercase" => { q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::Upper, &[recv], crate::ssa::Ty::Str), q)); }
                        "lower" | "lowercase" => { q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::Lower, &[recv], crate::ssa::Ty::Str), q)); }
                        "trim" => { q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::Strip, &[recv], crate::ssa::Ty::Str), q)); }
                        "find" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::Find, &[recv, a], crate::ssa::Ty::I64), q)); }
                        "replace" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ",")?; let (c, nq2) = bool_expr(b, ci, q)?; q = nq2; q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::Replace, &[recv, a, c], crate::ssa::Ty::Str), q)); }
                        "split" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::Split, &[recv, a], crate::ssa::Ty::Unit), q)); }
                        "get" => { let (i, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; if matches!(ci.vars.get(&n), Some(Var::StrList) | Some(Var::List) | Some(Var::ListOfList)) { return Ok((b.coll_op(crate::ssa::CollOp::ListGet, &[recv, i]), q)); } return Ok((b.vec_op(VecOp::Get, &[recv, i]), q)); }
                        "sum" => { q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::Sum, &[recv], crate::ssa::Ty::I64), q)); }
                        "min" => { q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::MinList, &[recv], crate::ssa::Ty::I64), q)); }
                        "max" => { q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::MaxList, &[recv], crate::ssa::Ty::I64), q)); }
                        "contains" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::Contains, &[recv, a], crate::ssa::Ty::Bool), q)); }
                        "indexOf" | "index_of" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok((b.builtin(crate::ir::B::IndexOf, &[recv, a], crate::ssa::Ty::I64), q)); }
                        "reversed" | "reverse" => { q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Reversed, &[recv], crate::ssa::Ty::Unit); return chain_method(b, ci, v, Var::List, q); }
                        "enumerate" => { q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Enumerate, &[recv], crate::ssa::Ty::Unit); return chain_method(b, ci, v, Var::ListOfList, q); }
                        "zip" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Zip, &[recv, a], crate::ssa::Ty::Unit); return chain_method(b, ci, v, Var::ListOfList, q); }
                        "distinct" => {
                            q = ci.expect(q, ")")?;
                            let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
                            let zero = b.const_i64(0);
                            let icell = b.ref_new(zero);
                            let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                            let list = recv;
                            b.while_loop(
                                |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                                |bb| {
                                    let i = bb.ref_get(icell);
                                    let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                                    let idx = bb.builtin(crate::ir::B::IndexOf, &[acc, elem], crate::ssa::Ty::I64);
                                    let z = bb.const_i64(0);
                                    let present = bb.bin(BinOp::Ge, idx, z);
                                    bb.if_else(present, |_| Ok(()), |c| { c.builtin(crate::ir::B::Append, &[acc, elem], crate::ssa::Ty::Unit); Ok(()) })?;
                                    let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                                },
                            ).map_err(|e| alloc::format!("{}", e))?;
                            return chain_method(b, ci, acc, Var::List, q);
                        }
                        "take" | "drop" | "skip" => {
                            let (n, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?;
                            let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
                            let is_take = m == "take";
                            let zero = b.const_i64(0);
                            let start = if is_take { zero } else { n };
                            let list = recv;
                            let end_cell = b.ref_new(len);
                            if is_take { let lt = b.bin(BinOp::Lt, n, len); b.if_else(lt, |c| { c.ref_set(end_cell, n); Ok(()) }, |c| { c.ref_set(end_cell, len); Ok(()) }).map_err(|e| alloc::format!("{}", e))?; }
                            let end = b.ref_get(end_cell);
                            let icell = b.ref_new(start);
                            let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                            b.while_loop(
                                |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, end)) },
                                |bb| {
                                    let i = bb.ref_get(icell);
                                    let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                                    bb.builtin(crate::ir::B::Append, &[acc, elem], crate::ssa::Ty::Unit);
                                    let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                                },
                            ).map_err(|e| alloc::format!("{}", e))?;
                            return chain_method(b, ci, acc, Var::List, q);
                        }
                        "map" | "filter" | "fold" => {
                            // map/filter/fold(|x| expr [, init]) — inline the lambda body in a loop.
                            // Parse the lambda `|params| body` token range.
                            let mut lp = q;
                            if !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") { return Err(alloc::format!("`{}` needs a lambda |x| ... (got {:?} at {})", m, ci.peek(lp), lp)); }
                            lp += 1;
                            let mut params: Vec<String> = Vec::new();
                            while !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") {
                                match ci.peek(lp).cloned() { Some(Tk::Id(id)) => params.push(id), _ => {} }
                                lp += 1;
                            }
                            lp += 1; // consume closing '|'
                            let body_start = lp;
                            // body runs until the ',' (for fold's init) or ')' at depth 0.
                            let mut depth = 0i32;
                            while let Some(t) = ci.peek(lp) {
                                match t { Tk::Op(o) if o == "(" || o == "[" || o == "{" => depth += 1, Tk::Op(o) if o == ")" || o == "]" || o == "}" => { if depth == 0 { break; } depth -= 1; }, Tk::Op(o) if o == "," && depth == 0 => break, _ => {} }
                                lp += 1;
                            }
                            let body_end = lp;
                            let body_toks: Vec<Tk> = ci.toks[body_start..body_end].to_vec();
                            // optional init for fold: after ',' 
                            let has_init = m == "fold" && matches!(ci.peek(lp), Some(Tk::Op(o)) if o == ",");
                            let mut init_reg: Option<Reg> = None;
                            if has_init {
                                lp += 1;
                                let (ir, nlp) = bool_expr(b, ci, lp)?; lp = nlp; init_reg = Some(ir);
                            }
                            let close = ci.expect(lp, ")")?;
                            // Build the loop over recv (a list).
                            let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
                            let zero = b.const_i64(0);
                            let icell = b.ref_new(zero);
                            let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                            let recv2 = recv; let recv3 = recv;
                            if m == "fold" {
                                let init = init_reg.unwrap_or_else(|| b.const_i64(0));
                                let accv = b.ref_new(init);
                                let an = params.first().cloned().unwrap_or_else(|| "__a".into());
                                let xn = params.get(1).cloned().unwrap_or_else(|| "__x".into());
                                let body2 = body_toks.clone();
                                b.while_loop(
                                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                                    |bb| {
                                        let i = bb.ref_get(icell);
                                        let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[recv2, i]);
                                        let cur = bb.ref_get(accv);
                                        bb.define(&an, cur); bb.define(&xn, elem);
                                        let mut ci2 = operand_ci(ci, body2.clone());
                                        ci2.vars.insert(an.clone(), Var::Scalar); ci2.vars.insert(xn.clone(), Var::Scalar);
                                        let mut bq = 0usize; let mut lr = bb.const_i64(0);
                                        while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; lr = r; bq = nq; if nq == bq { break; } }
                                        bb.ref_set(accv, lr);
                                        let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                                    },
                                ).map_err(|e| alloc::format!("{}", e))?;
                                return Ok((b.ref_get(accv), close));
                            }
                            let pn = params.first().cloned().unwrap_or_else(|| "__x".into());
                            let body2 = body_toks.clone();
                            let mm = m.clone();
                            b.while_loop(
                                |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                                |bb| {
                                    let i = bb.ref_get(icell);
                                    let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[recv3, i]);
                                    bb.define(&pn, elem);
                                    let mut ci2 = operand_ci(ci, body2.clone());
                                    ci2.vars.insert(pn.clone(), Var::Scalar);
                                    let mut bq = 0usize; let mut res = bb.const_i64(0);
                                    while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; res = r; bq = nq; if nq == bq { break; } }
                                    if mm == "map" { bb.builtin(crate::ir::B::Append, &[acc, res], crate::ssa::Ty::Unit); }
                                    else { bb.if_else(res, |c| { c.builtin(crate::ir::B::Append, &[acc, elem], crate::ssa::Ty::Unit); Ok(()) }, |_| Ok(()))?; }
                                    let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                                },
                            ).map_err(|e| alloc::format!("{}", e))?;
                            return chain_method(b, ci, acc, Var::List, close);
                        }
                        "first" => { q = ci.expect(q, ")")?; let z = b.const_i64(0); if matches!(ci.vars.get(&n), Some(Var::StrList) | Some(Var::List) | Some(Var::ListOfList)) { return Ok((b.coll_op(crate::ssa::CollOp::ListGet, &[recv, z]), q)); } return Ok((b.vec_op(VecOp::Get, &[recv, z]), q)); }
                        "last" => { q = ci.expect(q, ")")?; let one = b.const_i64(1); if matches!(ci.vars.get(&n), Some(Var::StrList) | Some(Var::List) | Some(Var::ListOfList)) { let ln = b.coll_op(crate::ssa::CollOp::Len, &[recv]); let ix = b.bin(BinOp::Sub, ln, one); return Ok((b.coll_op(crate::ssa::CollOp::ListGet, &[recv, ix]), q)); } let ln = b.vec_op(VecOp::Len, &[recv]); let ix = b.bin(BinOp::Sub, ln, one); return Ok((b.vec_op(VecOp::Get, &[recv, ix]), q)); }
                        "push" => { let (v, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; let h = b.vec_op(VecOp::Push, &[recv, v]); b.define(&n, h); return Ok((h, q)); }
                        "set" => { let (i, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ",")?; let (v, nq2) = bool_expr(b, ci, q)?; q = nq2; q = ci.expect(q, ")")?; let _ = b.vec_op(VecOp::Set, &[recv, i, v]); return Ok((b.const_i64(0), q)); }
                        _ => return Err(alloc::format!("unknown method `{}`", m)),
                    }
                }
            }
            // index [i] — supports nesting (`z[0][1]`) and postfix methods on the element, for
            // list-of-list values (zip/enumerate) as well as plain string/number lists.
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "[") {
                let listlike = matches!(ci.vars.get(&n), Some(Var::StrList) | Some(Var::List) | Some(Var::ListOfList));
                let listoflist = matches!(ci.vars.get(&n), Some(Var::ListOfList));
                let mut cur = b.load(&n).map_err(|e| alloc::format!("{}", e))?;
                let mut q = p + 1;
                let mut cur_is_list = listlike;      // current value is itself a list (can index further)
                let mut cur_is_strlist = matches!(ci.vars.get(&n), Some(Var::StrList));
                loop {
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == "[") {
                        let mut rq = q + 1;
                        let (idx, nq) = bool_expr(b, ci, rq)?; rq = nq;
                        rq = ci.expect(rq, "]")?;
                        if cur_is_list {
                            cur = b.coll_op(crate::ssa::CollOp::ListGet, &[cur, idx]);
                            // after one index into a list-of-list, the element is a list again
                            cur_is_strlist = false;
                            cur_is_list = listoflist;
                        } else {
                            // numeric fixed array: 1-based ArrOp
                            let one = b.const_i64(1);
                            let idx1 = b.bin(BinOp::Add, idx, one);
                            cur = b.arr_index(&[cur, idx1]);
                            cur_is_list = false;
                        }
                        q = rq;
                        continue;
                    }
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ".") {
                        let m = match ci.peek(q + 1).cloned() { Some(Tk::Id(m)) => m, _ => break };
                        let mut rq = q + 2;
                        rq = ci.expect(rq, "(")?;
                        match m.as_str() {
                            "len" | "chars" | "bytes" => { rq = ci.expect(rq, ")")?; cur = b.coll_op(crate::ssa::CollOp::Len, &[cur]); cur_is_list = false; }
                            "sum" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Sum, &[cur], crate::ssa::Ty::I64); cur_is_list = false; }
                            "upper" | "uppercase" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Upper, &[cur], crate::ssa::Ty::Str); cur_is_list = false; }
                            "lower" | "lowercase" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Lower, &[cur], crate::ssa::Ty::Str); cur_is_list = false; }
                            "trim" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Strip, &[cur], crate::ssa::Ty::Str); cur_is_list = false; }
                            "find" => { let (a, nq) = bool_expr(b, ci, rq)?; rq = nq; rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Find, &[cur, a], crate::ssa::Ty::I64); cur_is_list = false; }
                            "replace" => { let (a, nq) = bool_expr(b, ci, rq)?; rq = nq; rq = ci.expect(rq, ",")?; let (c2, nq2) = bool_expr(b, ci, rq)?; rq = nq2; rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Replace, &[cur, a, c2], crate::ssa::Ty::Str); cur_is_list = false; }
                            _ => break,
                        }
                        q = rq;
                        continue;
                    }
                    break;
                }
                let _ = cur_is_strlist;
                return Ok((cur, q));
            }
            // Unknown function call (after all builtins/methods/arrays): emit a CallExtern so it
            // can be linked to another core language's `export fn` by its plain (unprefixed) name —
            // the unified cross-language import convention.
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") {
                let mut q = p + 2;
                let mut args = Vec::new();
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ")") {
                    let (r, nq) = bool_expr(b, ci, q)?; args.push(r); q = nq;
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                }
                q += 1;
                let r = b.call_extern(&n, &args, crate::ssa::Ty::I64);
                return Ok((r, q));
            }
            // variable
            let r = b.load(&n).unwrap_or_else(|_| b.const_i64(0));
            Ok((r, p + 1))
        }
        _ => Ok((b.const_i64(0), p + 1)),
    }
}


/// Compile to a full SSA program with the in-language CORE_STDLIB prepended, and a bare
/// script body wrapped in `func main`. Mirrors `ir::compile_golike_with_std` but emits SSA.
pub fn compile_with_std(src: &str, d: &Dialect) -> Result<SsaProgram, String> {
    let body = ensure_main(src);
    let mut full = alloc::string::String::from(crate::ir::CORE_STDLIB);
    full.push_str(&body);
    compile_program(&full, d)
}

pub fn golike_with_std(src: &str) -> Result<SsaProgram, String> { compile_with_std(src, &Dialect { print_kw: "print" }) }
pub fn kotlinlike_with_std(src: &str) -> Result<SsaProgram, String> { compile_with_std(src, &Dialect { print_kw: "println" }) }
pub fn dartlike_with_std(src: &str) -> Result<SsaProgram, String> { compile_with_std(src, &Dialect { print_kw: "write" }) }

/// Wrap a bare script (no `func`/`fn`) into `func main { ... }`.
fn ensure_main(src: &str) -> String {
    let has_fn = src.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == "func" || w == "fn");
    if has_fn { return String::from(src); }
    let mut out = String::from("func main() {\n");
    out.push_str(src);
    out.push_str("\n}\n");
    out
}
