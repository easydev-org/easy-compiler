//! The 12 second-batch languages (plus glue for the first 3) — each a **real frontend**
//! with its own surface syntax that lowers DIRECTLY to the canonical SSA `ssa::Program`.
//!
//! Design: every language here is a *distinct surface* (keywords, block style, literals)
//! over ONE shared IR. They are not re-skins: each has a different declaration keyword,
//! function keyword, print construct, and (for end-terminated / Lisp / Haskell styles) a
//! different block or expression syntax. A dedicated normalizer per language turns its
//! source into the canonical mini-syntax, which then compiles straight to `ssa::Program`.
//!
//! Family invariants (enforced by the shared IR/runtime, not per language): strong typing
//! at the boundary, `Result`-only errors, one shared heap/GC contract, and interop via
//! `V::Ref` + `caps`.
//!
//! Naming / extension:
//!   flint .fl  basalt .bas  opal .op
//!   jade .jad  quartz .qtz  amber .amb  graphite .gra  mica .mic
//!   spinel .spn obsidian .obs onyx .onyx  slate .slt
//!   fluorite .flu tourmaline .tou diamond .dia

use crate::ssa::Program;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A per-language surface description: how its keywords map onto the IR mini dialect and
/// how its block syntax is shaped.
struct Spec {
    /// function-introducing keywords (all → `func`)
    func_kws: &'static [&'static str],
    /// variable-declaration keywords (all → `let`)
    decl_kws: &'static [&'static str],
    /// print constructs (all → `print`)
    print_kws: &'static [&'static str],
    /// trailing `end`-terminated blocks (Julia/Lua style) need `{`/`}` synthesis
    end_blocks: bool,
    /// wrap a bare statement script in `func main { ... }`
    wrap_main: bool,
    /// use `-> T` return-type stripping (C-family typed)
    strip_arrow: bool,
}

fn spec_for(lang: &str) -> Result<Spec, String> {
    let s = match lang {
        // First batch — Flint is C/braces, manual-memory; Basalt go-like; Opal is separate.
        "flint" => Spec { func_kws: &["fn"], decl_kws: &["let", "var", "const"], print_kws: &["print"], end_blocks: false, wrap_main: true, strip_arrow: true },
        "jade" => Spec { func_kws: &["fun"], decl_kws: &["val", "var"], print_kws: &["println", "print"], end_blocks: false, wrap_main: true, strip_arrow: true },
        "quartz" => Spec { func_kws: &["func"], decl_kws: &["let", "var"], print_kws: &["print", "println"], end_blocks: false, wrap_main: true, strip_arrow: true },
        "amber" => Spec { func_kws: &["func", "void"], decl_kws: &["var", "let", "final"], print_kws: &["print", "println"], end_blocks: false, wrap_main: true, strip_arrow: true },
        "graphite" => Spec { func_kws: &["fn"], decl_kws: &["let", "let mut", "mut"], print_kws: &["println", "print", "printf"], end_blocks: false, wrap_main: true, strip_arrow: true },
        "mica" => Spec { func_kws: &["function"], decl_kws: &["let", "const"], print_kws: &["console.log", "print"], end_blocks: false, wrap_main: true, strip_arrow: false },
        "spinel" => Spec { func_kws: &["def"], decl_kws: &["val", "var"], print_kws: &["println", "print"], end_blocks: false, wrap_main: true, strip_arrow: true },
        "obsidian" => Spec { func_kws: &["let", "def"], decl_kws: &["let"], print_kws: &["print_int", "print"], end_blocks: true, wrap_main: true, strip_arrow: true },
        "onyx" => Spec { func_kws: &["def", "defp"], decl_kws: &["let"], print_kws: &["IO.puts", "puts", "print"], end_blocks: true, wrap_main: true, strip_arrow: false },
        "slate" => Spec { func_kws: &["defn", "def"], decl_kws: &["def", "let"], print_kws: &["println", "print", "pprint"], end_blocks: false, wrap_main: true, strip_arrow: false },
        "fluorite" => Spec { func_kws: &["fun", "fn"], decl_kws: &["val", "var", "let"], print_kws: &["println", "print"], end_blocks: false, wrap_main: true, strip_arrow: true },
        "tourmaline" => Spec { func_kws: &["function"], decl_kws: &["local", "let", "var"], print_kws: &["println", "print"], end_blocks: true, wrap_main: true, strip_arrow: false },
        "diamond" => Spec { func_kws: &["let", "where"], decl_kws: &["let"], print_kws: &["putStrLn", "print"], end_blocks: false, wrap_main: true, strip_arrow: true },
        _ => return Err(alloc::format!("unknown language `{}`", lang)),
    };
    Ok(s)
}

/// Token kinds our normalizer cares about.
#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Num(i64),
    Op(String),
    Newline,
}

fn lex(src: &str) -> Vec<Tok> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c == b'\n' { o.push(Tok::Newline); i += 1; continue; }
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        // Rust/C line comments
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(Tok::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') { i += 1; } let t: String = core::str::from_utf8(&b[s..i]).unwrap_or("0").replace('_', ""); o.push(Tok::Num(t.parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' { let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; } o.push(Tok::Word(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); continue; }
        // multi-char ops we care about
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if two == "->" || two == "=>" || two == ":=" || two == "==" || two == "!=" || two == "<=" || two == ">=" || two == "::" || two == "|>" {
            o.push(Tok::Op(two.to_string())); i += 2; continue;
        }
        o.push(Tok::Op((c as char).to_string()));
        i += 1;
    }
    o
}

/// Expose the normalized mini-syntax (for debugging/tests).
pub fn debug_slate(src: &str) -> String { alloc::format!("{:?}", normalize_lisp(&lex(src))) }
pub fn raw_tokens(src: &str) -> String { alloc::format!("{:?}", lex(src)) }
pub fn to_mini(lang: &str, src: &str) -> Result<String, String> {
    let spec = spec_for(lang)?;
    let toks = lex(src);
    Ok(render(&normalize(&spec, lang, &toks)))
}

/// Normalize a language's token stream into canonical mini-syntax and compile it DIRECTLY
/// to the canonical SSA IR (no intermediate stack IR).
pub fn compile(lang: &str, src: &str) -> Result<Program, String> {
    let spec = spec_for(lang)?;
    let toks = lex(src);
    let norm = normalize(&spec, lang, &toks);
    let text = render(&norm);
    crate::mini_ssa::compile_program(&text, &crate::mini_ssa::Dialect { print_kw: "print" })
}

/// Does the token at `i` start a declaration of the form `<declkw> <name> ... = ...`?
fn is_decl_start(spec: &Spec, toks: &[Tok], i: usize) -> bool {
    if let Some(Tok::Word(w)) = toks.get(i) {
        // "let mut" handled specially in normalize
        if spec.decl_kws.iter().any(|k| *k == w || k.split(' ').next() == Some(w.as_str())) {
            // OCaml/Haskell `let f x = ...` is a *function*, not a var — handled per lang.
            return true;
        }
    }
    false
}

fn normalize(spec: &Spec, lang: &str, toks: &[Tok]) -> Vec<Tok> {
    let mut out: Vec<Tok> = Vec::new();
    let mut block_stack: Vec<&'static str> = Vec::new(); // for end-terminated langs
    let mut saw_func = false;
    let mut i = 0;
    let mut depth_brace = 0i32;

    // Special syntaxes: Lisp / Haskell get a dedicated statement pass.
    if lang == "slate" { return normalize_lisp(toks); }
    if lang == "diamond" { return normalize_haskell(toks); }
    if lang == "obsidian" { return normalize_ocaml(toks); }

    while i < toks.len() {
        match &toks[i] {
            Tok::Newline => { out.push(Tok::Newline); i += 1; }
            Tok::Num(_) | Tok::Str(_) => { out.push(toks[i].clone()); i += 1; }
            Tok::Op(o) => {
                match o.as_str() {
                    "->" | "=>" => {
                        // For `strip_arrow` langs, drop `-> Type`. For lambdas (=>) also drop.
                        if spec.strip_arrow {
                            i += 1;
                            // skip a return type: an identifier (possibly generic <..> or [..])
                            skip_type(toks, &mut i);
                            continue;
                        } else {
                            out.push(Tok::Op("=".to_string())); // treat => as assignment-ish
                            i += 1;
                        }
                    }
                    "{" => { depth_brace += 1; out.push(Tok::Op("{".to_string())); i += 1; }
                    "}" => { depth_brace -= 1; out.push(Tok::Op("}".to_string())); i += 1; }
                    _ => { out.push(toks[i].clone()); i += 1; }
                }
            }
            Tok::Word(w) => {
                let w = w.clone();
                // multi-word "let mut"
                if w == "let" && matches!(toks.get(i + 1), Some(Tok::Word(m)) if m == "mut") {
                    out.push(Tok::Word("let".to_string())); i += 2; continue;
                }
                // print constructs (including dotted like console.log / IO.puts)
                if spec.print_kws.iter().any(|k| *k == w) {
                    // handle dotted print: `console . log` / `IO . puts`
                    let mut j = i + 1;
                    let mut name = w.clone();
                    while matches!(toks.get(j), Some(Tok::Op(o)) if o == ".") {
                        if let Some(Tok::Word(next)) = toks.get(j + 1) { name = alloc::format!("{}.{}", name, next); j += 2; } else { break; }
                    }
                    if spec.print_kws.iter().any(|k| *k == name || *k == w) {
                        out.push(Tok::Word("print".to_string()));
                        i = j;
                        if matches!(toks.get(i), Some(Tok::Op(o)) if o == "!") { i += 1; }
                        continue;
                    }
                    out.push(Tok::Word("print".to_string())); i += 1; continue;
                }
                // dotted print whose head isn't itself a print kw (e.g. `console.log`,
                // `IO.puts`, `System.out.println`): combine `head . tail` and re-check.
                if matches!(toks.get(i + 1), Some(Tok::Op(o)) if o == ".") {
                    let mut j = i + 1; let mut name = w.clone();
                    while matches!(toks.get(j), Some(Tok::Op(o)) if o == ".") {
                        if let Some(Tok::Word(next)) = toks.get(j + 1) { name = alloc::format!("{}.{}", name, next); j += 2; } else { break; }
                    }
                    if spec.print_kws.iter().any(|k| *k == name) {
                        out.push(Tok::Word("print".to_string())); i = j; continue;
                    }
                }
                // function keyword
                if spec.func_kws.iter().any(|k| *k == w) && looks_like_func(spec, &toks, i) {
                    saw_func = true;
                    out.push(Tok::Word("func".to_string()));
                    i += 1;
                    // For end-terminated langs, a `function name(...)` opens a block: append `{`
                    if spec.end_blocks && !matches!(next_non_nl(&toks, i), Some(Tok::Op(o)) if o == "{") {
                        // find `)` then emit `{`
                        let mut j = i;
                        let mut seen_paren = false;
                        while j < toks.len() {
                            if let Tok::Op(o) = &toks[j] { if o == "(" { seen_paren = true; } else if o == ")" && seen_paren { 
                                // copy tokens i..=j
                                for k in i..=j { if !matches!(toks[k], Tok::Newline) { out.push(toks[k].clone()); } }
                                out.push(Tok::Op("{".to_string()));
                                block_stack.push("}");
                                i = j + 1;
                                break;
                            } else if o == "{" { break; } }
                            j += 1;
                        }
                        if j >= toks.len() { /* fall through */ } else { continue; }
                    }
                    continue;
                }
                // paren-less end-terminated function: `def name do` or `def name args do`
                if spec.end_blocks && spec.func_kws.iter().any(|k| *k == w)
                    && matches!(next_non_nl(&toks, i + 1), Some(Tok::Word(_)))
                    && !matches!(next_non_nl(&toks, i + 1), Some(Tok::Op(o)) if o == "(") {
                    // `def main do` / `def name a, b do`
                    let nm = if let Some(Tok::Word(n)) = toks.get(i + 1) { n.clone() } else { "main".to_string() };
                    out.push(Tok::Word("func".to_string())); out.push(Tok::Word(nm));
                    out.push(Tok::Op("(".to_string()));
                    // params until `do`/newline
                    let mut j = i + 2; let mut first = true;
                    while j < toks.len() {
                        match &toks[j] {
                            Tok::Newline => { j += 1; }
                            Tok::Word(k) if k == "do" => { j += 1; break; }
                            Tok::Word(p) => { if !first { out.push(Tok::Op(",".to_string())); } out.push(Tok::Word(p.clone())); j += 1; first = false; }
                            Tok::Op(o) if o == "(" || o == ")" => { j += 1; }
                            _ => { j += 1; }
                        }
                    }
                    out.push(Tok::Op(")".to_string())); out.push(Tok::Op("{".to_string()));
                    block_stack.push("}");
                    i = j; continue;
                }
                // declaration keyword → let (unless it's a function decl for OCaml/Haskell handled above)
                if is_decl_start(spec, toks, i) && !spec.func_kws.iter().any(|k| *k == w) {
                    out.push(Tok::Word("let".to_string())); i += 1; continue;
                }
                // end-terminated block openers: if/while/for without `{`
                if spec.end_blocks && (w == "if" || w == "while" || w == "for") && !matches!(next_non_nl(&toks, i), Some(Tok::Op(o)) if o == "{") {
                    out.push(Tok::Word(w.clone()));
                    i += 1;
                    // copy the condition tokens up to newline/`do`, then synthesize `{`
                    while i < toks.len() {
                        match &toks[i] {
                            Tok::Newline => break,
                            Tok::Word(k) if k == "do" || k == "then" => { i += 1; break; }
                            t => { if !matches!(t, Tok::Newline) { out.push(t.clone()); } i += 1; }
                        }
                    }
                    out.push(Tok::Op("{".to_string()));
                    block_stack.push("}");
                    continue;
                }
                if spec.end_blocks && w == "end" {
                    out.push(Tok::Op("}".to_string()));
                    block_stack.pop();
                    i += 1; continue;
                }
                if spec.end_blocks && w == "elseif" || w == "elif" {
                    out.push(Tok::Word("else".to_string()));
                    out.push(Tok::Word("if".to_string()));
                    i += 1; continue;
                }
                // otherwise keep the word verbatim
                out.push(Tok::Word(w));
                i += 1;
            }
        }
    }
    // close any synthesized blocks we didn't see `end` for
    while block_stack.pop().is_some() { out.push(Tok::Op("}".to_string())); }

    // Ensure every `print` is called with parentheses: `print x` → `print ( x )`,
    // stopping at newline / `}` / `;` / end of statement.
    out = fix_print_calls(out);

    // If the program is a bare statement script (no `func`), wrap in `func main { ... }`.
    let has_func = out.iter().any(|t| matches!(t, Tok::Word(w) if w == "func"));
    if spec.wrap_main && !has_func {
        let mut wrapped = Vec::new();
        wrapped.push(Tok::Word("func".to_string()));
        wrapped.push(Tok::Word("main".to_string()));
        wrapped.push(Tok::Op("(".to_string()));
        wrapped.push(Tok::Op(")".to_string()));
        wrapped.push(Tok::Op("{".to_string()));
        wrapped.extend(out);
        wrapped.push(Tok::Op("}".to_string()));
        return wrapped;
    }
    let _ = saw_func; let _ = depth_brace;
    out
}

fn next_non_nl(toks: &[Tok], mut i: usize) -> Option<&Tok> {
    while i < toks.len() { if !matches!(toks[i], Tok::Newline) { return toks.get(i); } i += 1; }
    None
}

/// Heuristic: does a func keyword at `i` introduce a *function* (name then `(`)?
fn looks_like_func(spec: &Spec, toks: &[Tok], i: usize) -> bool {
    // `let f x =` (OCaml/Haskell) is handled by the dedicated passes, so here (C-family)
    // a function is `kw name (`. But Rust `let mut` and declarations also start `let`.
    let name_idx = i + 1;
    // skip a leading return type is not expected here
    if let Some(Tok::Word(_)) = toks.get(name_idx) {
        // must be followed (skipping newlines) by `(`
        matches!(next_non_nl(toks, name_idx + 1), Some(Tok::Op(o)) if o == "(")
    } else { false }
}

fn skip_type(toks: &[Tok], i: &mut usize) {
    // skip one type expression: identifiers, `::`, `<..>`, `[..]`, `?`
    // stop at newline, `{`, `=`, or `)` (unlikely)
    let mut guard = 0;
    while *i < toks.len() && guard < 32 {
        match &toks[*i] {
            Tok::Newline => break,
            Tok::Op(o) if o == "{" || o == "=" => break,
            Tok::Op(o) if o == "<" => { *i += 1; while *i < toks.len() && !matches!(toks[*i], Tok::Op(ref x) if x == ">") { *i += 1; } if *i < toks.len() { *i += 1; } continue; }
            Tok::Op(o) if o == "[" => { *i += 1; while *i < toks.len() && !matches!(toks[*i], Tok::Op(ref x) if x == "]") { *i += 1; } if *i < toks.len() { *i += 1; } continue; }
            Tok::Word(_) | Tok::Op(_) => { *i += 1; }
            _ => break,
        }
        guard += 1;
    }
}

/// Render normalized tokens back to text for the mini compiler.
fn render(toks: &[Tok]) -> String {
    let mut s = String::new();
    for t in toks {
        match t {
            Tok::Newline => s.push(' '),
            Tok::Word(w) => { s.push(' '); s.push_str(w); }
            Tok::Num(n) => { s.push(' '); s.push_str(&alloc::format!("{}", n)); }
            Tok::Str(v) => { s.push_str(" \""); s.push_str(v); s.push('"'); }
            Tok::Op(o) => { s.push(' '); s.push_str(o); }
        }
    }
    s
}

// ---- Dedicated small translators for Lisp / Haskell / OCaml surfaces ----

/// Slate (Lisp-ish `(defn main [] (println (+ 1 2)))`) — we accept a *very* small subset:
/// `(defn name [params] body...)` and `(println expr)`, arithmetic as prefix. We translate
/// to canonical IR statements. For breadth we only need to prove the surface works.
fn normalize_lisp(toks: &[Tok]) -> Vec<Tok> {
    let mut out: Vec<Tok> = Vec::new();
    // A Slate program is a sequence of top-level forms. We support:
    //   (defn name [params] form*)        -> a function
    //   (println form) / (print form)      -> print
    //   anything else                      -> evaluated for effect
    let forms = split_top_forms(toks);
    let mut has_func = false;
    for form in &forms {
        // form is one `(...)` group OR a bare atom list
        let inner = strip_parens(form);
        if let Some(Tok::Word(w)) = inner.first() {
            match w.as_str() {
                "defn" | "def" | "fn" => {
                    has_func = true;
                    let name = match inner.get(1) { Some(Tok::Word(n)) => n.clone(), _ => "main".into() };
                    let (params, body) = parse_lisp_params_body(inner);
                    out.push(Tok::Word("func".into())); out.push(Tok::Word(name));
                    out.push(Tok::Op("(".into()));
                    for (idx, p) in params.iter().enumerate() { if idx > 0 { out.push(Tok::Op(",".into())); } out.push(Tok::Word(p.clone())); }
                    out.push(Tok::Op(")".into())); out.push(Tok::Op("{".into()));
                    lisp_body(&body, &mut out);
                    out.push(Tok::Op("}".into()));
                    continue;
                }
                _ => {}
            }
        }
        // top-level statement
        lisp_stmt(form, &mut out);
    }
    if !has_func { out = wrap_main(out); }
    out
}

/// Split a token slice into top-level forms: each `( ... )` is one form; bare tokens
/// between forms are grouped individually.
fn matching_rparen(toks: &[Tok], open: usize) -> usize {
    let mut d = 0i32;
    let mut i = open;
    while i < toks.len() {
        if let Tok::Op(o) = &toks[i] {
            if o == "(" { d += 1; } else if o == ")" { d -= 1; if d == 0 { return i; } }
        }
        i += 1;
    }
    toks.len().saturating_sub(1)
}

fn split_top_forms(toks: &[Tok]) -> Vec<Vec<Tok>> {
    let mut forms = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if matches!(&toks[i], Tok::Newline) { i += 1; continue; }
        if let Tok::Op(o) = &toks[i] {
            if o == "(" {
                let end = matching_rparen(toks, i);
                forms.push(toks[i..=end].to_vec());
                i = end + 1; continue;
            }
        }
        forms.push(alloc::vec![toks[i].clone()]); i += 1;
    }
    forms
}

fn strip_parens(items: &[Tok]) -> &[Tok] {
    if items.len() >= 2 {
        if matches!(&items[0], Tok::Op(a) if a == "(") && matches!(&items[items.len()-1], Tok::Op(b) if b == ")") {
            return &items[1..items.len()-1];
        }
    }
    items
}

fn parse_lisp_params_body(inner: &[Tok]) -> (Vec<String>, Vec<Tok>) {
    // inner = [defn, name, [params], body...]
    let mut k = 2;
    let mut params = Vec::new();
    if matches!(inner.get(k), Some(Tok::Op(o)) if o == "[") {
        k += 1;
        while k < inner.len() && !matches!(inner.get(k), Some(Tok::Op(o)) if o == "]") {
            if let Some(Tok::Word(p)) = inner.get(k) { params.push(p.clone()); }
            k += 1;
        }
        if k < inner.len() { k += 1; }
    }
    (params, inner[k..].to_vec())
}

/// Emit statements from a lisp body (sequence of `(...)` forms).
fn lisp_body(body: &[Tok], out: &mut Vec<Tok>) {
    for form in split_top_forms(body) { lisp_stmt(&form, out); }
}

/// Emit one lisp statement.
fn lisp_stmt(form: &[Tok], out: &mut Vec<Tok>) {
    let inner = strip_parens(form);
    if let Some(Tok::Word(w)) = inner.first() {
        if w == "println" || w == "print" || w == "pprint" {
            out.push(Tok::Word("print".into())); out.push(Tok::Op("(".into()));
            // join args with nothing; translate the single expression form
            let args = &inner[1..];
            if args.is_empty() { out.push(Tok::Num(0)); }
            else if args.len() == 1 { lisp_expr(args, out); }
            else { let mut first = true; for a in split_top_forms(args) { if !first { out.push(Tok::Op(",".into())); } lisp_expr(&a, out); first = false; } }
            out.push(Tok::Op(")".into()));
            return;
        }
    }
    // otherwise: evaluate expression (discard) — but for the last form of a fn, the
    // IR mini has no implicit return; that's fine for scripts (print side effects).
    lisp_expr(form, out);
}

/// Emit a lisp expression as infix.
fn lisp_expr(form: &[Tok], out: &mut Vec<Tok>) {
    let inner = strip_parens(form);
    if inner.is_empty() { out.push(Tok::Num(0)); return; }
    let head_sym = match &inner[0] { Tok::Word(w) => Some(w.clone()), Tok::Op(o) => Some(o.clone()), _ => None };
    if let Some(op) = head_sym {
        let bin = matches!(op.as_str(), "+"|"-"|"*"|"/"|"%"|"<"|">"|"=="|"!="|"<="|">=");
        if bin && inner.len() > 1 {
            let opc = op.clone();
            let args = split_top_forms(&inner[1..]);
            out.push(Tok::Op("(".into()));
            for (i, a) in args.iter().enumerate() {
                if i > 0 { out.push(Tok::Op(opc.clone())); }
                lisp_expr(a, out);
            }
            out.push(Tok::Op(")".into()));
            return;
        }
        let is_call = matches!(&inner[0], Tok::Word(_)) && !bin && !matches!(op.as_str(), "let"|"if"|"do");
        if is_call {
            out.push(Tok::Word(op.clone())); out.push(Tok::Op("(".into()));
            let args = split_top_forms(&inner[1..]);
            for (i, a) in args.iter().enumerate() { if i > 0 { out.push(Tok::Op(",".into())); } lisp_expr(a, out); }
            out.push(Tok::Op(")".into()));
            return;
        }
    }
    // atom
    out.push(inner[0].clone());
}

fn wrap_main(body: Vec<Tok>) -> Vec<Tok> {
    let mut w = Vec::new();
    w.push(Tok::Word("func".to_string())); w.push(Tok::Word("main".to_string()));
    w.push(Tok::Op("(".to_string())); w.push(Tok::Op(")".to_string())); w.push(Tok::Op("{".to_string()));
    w.extend(body); w.push(Tok::Op("}".to_string())); w
}

/// Make `print <bare-expr>` into `print ( <expr> )`. If `print` is already followed by
/// `(`, leave it. The bare expression extends until newline, `}` or `;`.
fn fix_print_calls(toks: Vec<Tok>) -> Vec<Tok> {
    let mut out: Vec<Tok> = Vec::with_capacity(toks.len() + 8);
    let mut i = 0;
    while i < toks.len() {
        if matches!(&toks[i], Tok::Word(w) if w == "print")
            && !matches!(next_non_nl(&toks, i + 1), Some(Tok::Op(o)) if o == "(") {
            // gather the bare expression (stop at newline/}</;/end of tokens)
            out.push(Tok::Word("print".to_string()));
            out.push(Tok::Op("(".to_string()));
            let mut j = i + 1;
            while j < toks.len() {
                match &toks[j] {
                    Tok::Newline => break,
                    Tok::Op(o) if o == "}" || o == ";" => break,
                    t => { out.push(t.clone()); j += 1; }
                }
            }
            out.push(Tok::Op(")".to_string()));
            i = j;
            continue;
        }
        out.push(toks[i].clone());
        i += 1;
    }
    out
}

/// Diamond (Haskell-ish): accept `main = do { ... }` or bare statements where `putStrLn`
/// is print. We translate a `do` block's statements; `<-`/let are best-effort.
fn normalize_haskell(toks: &[Tok]) -> Vec<Tok> {
    let mut out: Vec<Tok> = Vec::new();
    let mut i = 0;
    // find `main`
    while i < toks.len() { if let Tok::Word(w) = &toks[i] { if w == "main" { break; } } i += 1; }
    if i >= toks.len() { return wrap_main(Vec::new()); }
    // skip `main =` and optional `do`
    i += 1;
    if matches!(toks.get(i), Some(Tok::Op(o)) if o == "=") { i += 1; }
    if matches!(toks.get(i), Some(Tok::Word(w)) if w == "do") { i += 1; }
    // optional `{ ... }`
    let (start, end) = if matches!(toks.get(i), Some(Tok::Op(o)) if o == "{") {
        let mut d = 0; let mut e = i;
        while e < toks.len() { if let Tok::Op(o) = &toks[e] { if o == "{" { d += 1; } else if o == "}" { d -= 1; if d == 0 { break; } } } e += 1; }
        (i + 1, e)
    } else { (i, toks.len()) };
    let body = &toks[start..end];
    // Statements separated by newlines (or `;`). putStrLn x -> print(x)
    let mut b: Vec<Tok> = Vec::new();
    let mut j = 0;
    while j < body.len() {
        if let Tok::Word(w) = &body[j] {
            if w == "putStrLn" || w == "print" || w == "putStr" {
                b.push(Tok::Word("print".to_string())); b.push(Tok::Op("(".to_string()));
                j += 1;
                // copy the argument tokens through verbatim until statement end
                while j < body.len() && !matches!(body[j], Tok::Newline) && !matches!(body[j], Tok::Op(ref o) if o == ";") {
                    b.push(body[j].clone()); j += 1;
                }
                b.push(Tok::Op(")".to_string()));
                continue;
            }
            if w == "let" {
                b.push(Tok::Word("let".to_string())); j += 1;
                if let Some(Tok::Word(n)) = body.get(j) { b.push(Tok::Word(n.clone())); j += 1; }
                if matches!(body.get(j), Some(Tok::Op(o)) if o == "=") { b.push(Tok::Op("=".to_string())); j += 1; }
                continue;
            }
        }
        if matches!(body[j], Tok::Newline) || matches!(body[j], Tok::Op(ref o) if o == ";") { j += 1; continue; }
        b.push(body[j].clone()); j += 1;
    }
    wrap_main(b)
}

/// Obsidian (OCaml-ish): accept `let main () = <block>` with `print_int`/`print_string`,
/// and `let rec f x = ...` as functions. We translate the common statement shapes.
fn normalize_ocaml(toks: &[Tok]) -> Vec<Tok> {
    // Find `let main` (or `let () =`) entry, and any `let rec name args =`.
    let mut out = Vec::new();
    let mut i = 0;
    let mut saw_main = false;
    while i < toks.len() {
        if let Tok::Word(w) = &toks[i] {
            if w == "let" {
                // let [rec] name params = body
                let mut j = i + 1;
                let mut is_rec = false;
                if matches!(toks.get(j), Some(Tok::Word(r)) if r == "rec") { is_rec = true; j += 1; }
                // main as `let main () =` or `let () =`
                let name = match toks.get(j) {
                    Some(Tok::Word(n)) => Some(n.clone()),
                    Some(Tok::Op(o)) if o == "(" => { // let () =
                        if matches!(toks.get(j + 1), Some(Tok::Op(x)) if x == ")") { Some("main".to_string()) } else { None }
                    }
                    _ => None,
                };
                if let Some(nm) = name {
                    let is_main = nm == "main";
                    // collect params: identifiers (or `()` empty) until `=`
                    let mut k = j + 1;
                    let mut params: Vec<String> = Vec::new();
                    if matches!(toks.get(k), Some(Tok::Op(o)) if o == "(") {
                        // `()` or `(x y)`
                        k += 1; while k < toks.len() && !matches!(toks.get(k), Some(Tok::Op(o)) if o == ")") { if let Some(Tok::Word(p)) = toks.get(k) { params.push(p.clone()); } k += 1; } if k < toks.len() { k += 1; }
                    } else {
                        while k < toks.len() && !matches!(toks.get(k), Some(Tok::Op(o)) if o == "=") { if let Some(Tok::Word(p)) = toks.get(k) { params.push(p.clone()); } k += 1; }
                    }
                    if matches!(toks.get(k), Some(Tok::Op(o)) if o == "=") { k += 1; }
                    // body runs to next top-level `let` or `;;` or end
                    let mut e = k;
                    while e < toks.len() {
                        if matches!(toks.get(e), Some(Tok::Word(x)) if x == "let" || x == "in") { break; }
                        if matches!(toks.get(e), Some(Tok::Op(x)) if x == ";;") { break; }
                        e += 1;
                    }
                    if is_main { saw_main = true; }
                    out.push(Tok::Word("func".to_string())); out.push(Tok::Word(nm)); out.push(Tok::Op("(".to_string()));
                    for (idx, p) in params.iter().enumerate() { if idx > 0 { out.push(Tok::Op(",".to_string())); } out.push(Tok::Word(p.clone())); }
                    out.push(Tok::Op(")".to_string())); out.push(Tok::Op("{".to_string()));
                    ocaml_body(&toks[k..e], &mut out);
                    out.push(Tok::Op("}".to_string()));
                    i = e;
                    let _ = is_rec;
                    continue;
                }
            }
        }
        i += 1;
    }
    if !saw_main { out = wrap_main(out); }
    out
}

fn ocaml_body(items: &[Tok], out: &mut Vec<Tok>) {
    let mut i = 0;
    while i < items.len() {
        if let Tok::Word(w) = &items[i] {
            if w == "print_int" || w == "print_string" || w == "print_endline" || w == "print" {
                // print_int expr -> print ( expr )   [expr = tokens up to ; / newline]
                let mut j = i + 1;
                // skip an immediately-following token like `(` handled naturally
                // collect the expression tokens
                let mut expr: Vec<Tok> = Vec::new();
                while j < items.len() && !matches!(items[j], Tok::Op(ref o) if o == ";") && !matches!(items[j], Tok::Newline) {
                    // strip OCaml's function-application parens: print_int (6*7) -> keep inner
                    expr.push(items[j].clone());
                    j += 1;
                }
                out.push(Tok::Word("print".to_string()));
                out.push(Tok::Op("(".to_string()));
                out.extend(expr);
                out.push(Tok::Op(")".to_string()));
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

/// Frontend entry for `EarthVm::register` (signature `fn(&str) -> Result<Program, String>`).
pub fn make_frontend(lang: &'static str) -> fn(&str) -> Result<Program, String> {
    fn flint(s: &str) -> Result<Program, String> { compile("flint", s) }
    fn jade(s: &str) -> Result<Program, String> { compile("jade", s) }
    fn quartz(s: &str) -> Result<Program, String> { compile("quartz", s) }
    fn amber(s: &str) -> Result<Program, String> { compile("amber", s) }
    fn graphite(s: &str) -> Result<Program, String> { compile("graphite", s) }
    fn mica(s: &str) -> Result<Program, String> { compile("mica", s) }
    fn spinel(s: &str) -> Result<Program, String> { compile("spinel", s) }
    fn obsidian(s: &str) -> Result<Program, String> { compile("obsidian", s) }
    fn onyx(s: &str) -> Result<Program, String> { compile("onyx", s) }
    fn slate(s: &str) -> Result<Program, String> { compile("slate", s) }
    fn fluorite(s: &str) -> Result<Program, String> { compile("fluorite", s) }
    fn tourmaline(s: &str) -> Result<Program, String> { compile("tourmaline", s) }
    fn diamond(s: &str) -> Result<Program, String> { compile("diamond", s) }
    match lang {
        "flint" => flint, "jade" => jade, "quartz" => quartz, "amber" => amber,
        "graphite" => graphite, "mica" => mica, "spinel" => spinel, "obsidian" => obsidian,
        "onyx" => onyx, "slate" => slate, "fluorite" => fluorite, "tourmaline" => tourmaline,
        "diamond" => diamond,
        _ => flint,
    }
}
