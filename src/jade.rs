//! Jade (`.jad`) — the family's **null-safety + Result** language (Kotlin/Swift lineage).
//! Its single focus: turn the two classic runtime bombs — `null` and errors — into values the
//! type system forces you to handle.
//!
//! Jade has a **real type checker** that runs before execution and rejects ill-typed programs:
//!   * arithmetic/comparison operands must be `i64`/`bool`,
//!   * a value of type `T?` cannot be used where `T` is required (must be null-checked,
//!     which *narrows* it inside `if x != null { ... }`),
//!   * a `Result<T,E>` cannot be used where `T` is required (must use `?` or it is an
//!     error), and `?` is only legal inside a function returning a `Result`,
//!   * function call arity/argument types and `return` types are checked.
//!
//! Runtime: lowers to the canonical SSA IR and runs on `ssa::Interp` (one engine). `?`
//! performs real propagation — on an `Err` it unwinds to the enclosing function, returning
//! `Err(e)` from that function.
//!
//! **Kotlin/Swift-lineage bindings, ordinary imperative control flow.** One form per
//! construct: `fun` (not `fn`); `val` = immutable binding, `var` = mutable binding (assign
//! only to `var`); `if`/`while` as usual; lists `[T]`; user records `struct Name { f: T }`
//! with `Name { f: e }`, `x.f`, and `x.f = e` (var only); `when`/`if` as expressions;
//! `print(...)`; `Ok`/`Err` + `?` are the only error channel (no exceptions); `T?` +
//! `if x != null { … }` for null-safety.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

// ---------------- AST ----------------

#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Int,
    Bool,
    Str,
    List(Box<Ty>),
    /// A user-defined record type: `struct Name { field: T, ... }`.
    Struct(String),
    Nullable(Box<Ty>),
    Result(Box<Ty>, Box<Ty>),
    /// A function value: `Fn(arg) -> ret`. (single argument, matching CallInd)
    Fn(Box<Ty>, Box<Ty>),
    /// A two-argument function value: `Fn2(a, b) -> ret` (used by fold).
    Fn2(Box<Ty>, Box<Ty>, Box<Ty>),
    /// A pair `(A, B)` produced by `zip`. Fields: `.first` / `.second`.
    Pair(Box<Ty>, Box<Ty>),
    /// An N-argument function value (N > 2): `FnN([a,b,c]) -> ret`.
    FnN(alloc::vec::Vec<Ty>, Box<Ty>),
    /// A map `K -> V`. `m[k]` lookup, `m.keys`/`m.values`.
    Map(Box<Ty>, Box<Ty>),
    /// A generic type parameter (`T` in `fun id<T>(x: T) -> T`). Erased at runtime; the
    /// checker treats it as a wildcard (assignable both ways).
    Param(String),
    Void,
}

impl Ty {
    fn show(&self) -> String {
        match self {
            Ty::Int => "i64".into(),
            Ty::Bool => "bool".into(),
            Ty::Str => "str".into(),
            Ty::List(t) => format!("[{}]", t.show()),
            Ty::Struct(n) => n.clone(),
            Ty::Nullable(t) => format!("{}?", t.show()),
            Ty::Result(a, b) => format!("Result<{}, {}>", a.show(), b.show()),
            Ty::Fn(a, b) => format!("({}) -> {}", a.show(), b.show()),
            Ty::Fn2(a, b, r) => format!("({}, {}) -> {}", a.show(), b.show(), r.show()),
            Ty::Pair(a, b) => format!("({}, {})", a.show(), b.show()),
            Ty::FnN(ps, r) => { let mut s = String::from("("); for (i,p) in ps.iter().enumerate() { if i>0 { s.push_str(", "); } s.push_str(&p.show()); } s.push_str(") -> "); s.push_str(&r.show()); s }
            Ty::Map(k, v) => format!("Map<{}, {}>", k.show(), v.show()),
            Ty::Param(n) => n.clone(),
            Ty::Void => "void".into(),
        }
    }
    fn is_result(&self) -> bool { matches!(self, Ty::Result(..)) }
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64),
    Str(String),
    Bool(bool),
    Null,
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Call(String, Vec<Expr>),
    /// `await expr` — run a spawned async task to completion, yielding its result.
    Await(Box<Expr>),
    /// `try { expr } catch e { handler }` — Ok(v) -> v, Err(x) -> handler(x) with x bound to e.
    TryCatch(Box<Expr>, String, Box<Expr>),
    /// Result combinator: `recv.map(f)` / `recv.andThen(f)` on a Result receiver. (kind: 0=map, 1=andThen)
    ResultOp(u8, Box<Expr>, Box<Expr>),
    ListLit(Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
    /// `if cond { a } else { b }` used as an expression; both arms yield the same type.
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `when subj { cond { expr } … else { expr } }` — first arm whose cond equals subj wins;
    /// `else` (cond = None) is the catch-all. All arms yield the same type.
    When(Box<Expr>, Vec<(Option<Expr>, Expr)>),
    /// `when { cond -> expr ... else -> expr }` (subject-less): first true condition wins.
    WhenCond(Vec<(Expr, Expr)>, Box<Expr>),
    /// `Name { f: e, ... }` — construct a struct value.
    StructLit(String, Vec<(String, Expr)>),
    /// `expr.field` — read a struct field.
    Field(Box<Expr>, String),
    /// `expr.method(args)` — call a (string) method on a value.
    Method(Box<Expr>, String, Vec<Expr>),
    /// Interface-style dynamic dispatch: pick `Struct_method` by recv.__type.
    DispatchMethod(Box<Expr>, String, Vec<Expr>, Vec<(String, String)>),
    /// An interpolated string `"a $x b ${e}"`; parts are literal / name / expr.
    Interp(Vec<StrPart>),
    /// `a ?: b` — b when a is null, else a (elvis).
    Elvis(Box<Expr>, Box<Expr>),
    /// `a?.method(args)` — safe call: null if the receiver is null, else the method result.
    SafeMethod(Box<Expr>, String, Vec<Expr>),
    Ok(Box<Expr>),
    Err(Box<Expr>),
    Try(Box<Expr>),
    /// `{ x -> expr }` — a single-argument lambda.
    Lambda(alloc::vec::Vec<String>, Box<Expr>),
    /// `{ stmt; ..; tail }` as an expression: run statements, value is `tail`.
    StmtBlock(alloc::vec::Vec<Stmt>, Box<Expr>),
    /// Internal (post-lift): a lambda already lifted to SSA function `fidx` (no captures).
    ClosureFn(u16, Vec<String>),
    /// Internal: an enum variant literal `Color.RED` (enum, variant, ordinal).
    EnumLit(String, String, i64, Vec<String>, Vec<Expr>),
    /// A named argument in a call: `name = expr` (used by data-class `copy`).
    NamedArg(String, Box<Expr>),
    /// Type test: `expr is Type` (checks the runtime type tag).
    IsType(Box<Expr>, Ty),
}

#[derive(Clone, Debug)]
enum Stmt {
    Val { name: String, ty: Option<Ty>, init: Expr, mutable: bool },
    /// A statement group (used to desugar multi-binding destructuring).
    Block(Vec<Stmt>),
    Assign(String, Expr),
    /// `name[idx] = val` — in-place list element write (base must be a `var`).
    IndexSet(String, Expr, Expr),
    /// `name.field = val` — struct field write (base must be a `var`).
    FieldSet(String, String, Expr),
    Return(Expr),
    Print(Expr),
    /// A bare expression statement, e.g. `xs.forEach { x -> ... }`.
    ExprStmt(Expr),
    Break,
    Continue,
    /// `yield(e)` — suspend a generator, producing `e`. Only valid inside a `suspend fun`.
    Yield(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    /// `for x in list { body }` — iterate a list's elements in order.
    ForIn { var: String, list: Expr, body: Vec<Stmt> },
    /// `repeat(n) { ... }` — run the body n times with `it` = 0..n-1.
    Repeat { count: Expr, body: Vec<Stmt> },
    /// `for i in a..b { }` (inclusive) / `for i in a until b { }` (exclusive).
    ForRange { var: String, lo: Expr, hi: Expr, inclusive: bool, descending: bool, step: Option<Expr>, body: Vec<Stmt> },
}

#[derive(Clone, Debug)]
struct Func {
    name: String,
    params: Vec<(String, Ty)>,
    ret: Ty,
    body: Vec<Stmt>,
    /// Upper bounds for generic params: `T : Number` -> {"T": "Number"}.
    bounds: BTreeMap<String, alloc::vec::Vec<String>>,
    /// True if this function contains a `yield` (a generator / `suspend` function).
    is_gen: bool,
    /// True if declared `async fun` (callable via await; runs as a task).
    is_async: bool,
    /// Default expressions for params that declare them (`x: i64 = 0`), parallel to `params`.
    defaults: Vec<Option<Expr>>,
    /// If this is an extension function `fun Recv.name(...)`, the receiver type.
    ext_recv: Option<Ty>,
}

#[derive(Clone, Debug)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
    /// Interfaces this struct implements (`struct X : I`).
    pub implements: Vec<String>,
    /// `data class`/`data struct`: auto-derived toString/equals/copy.
    pub is_data: bool,
    /// `sealed struct/class`: subclasses restricted to this file; enables exhaustive `when`.
    pub is_sealed: bool,
}

/// An `object` singleton: members are accessed statically (`Config.x`, `Config.f()`).
/// `val` members have their initializer inlined at each use; `fun`s become top-level funcs
/// named `__obj_<obj>_<name>`.
#[derive(Clone, Debug)]
pub struct ObjectDef {
    pub name: String,
    pub vals: Vec<(String, Option<Ty>, Expr)>,
}

/// An enum declaration: `enum Color { RED, GREEN, BLUE }`.
#[derive(Clone, Debug)]
pub struct EnumDef {
    pub name: String,
    /// Variants in declaration order: (name, constructor args). `ADD("+")` -> ("ADD", [Str("+")]).
    pub variants: alloc::vec::Vec<(String, alloc::vec::Vec<Expr>)>,
    /// Constructor parameters (name, type) for `enum class Op(sym: str) { ... }`.
    pub params: alloc::vec::Vec<(String, Ty)>,
}

/// An interface declaration: a set of method signatures every implementor must provide.
#[derive(Clone, Debug)]
pub struct InterfaceDef {
    pub name: String,
    /// (method name, arg types (excluding self), return type)
    pub methods: Vec<(String, Vec<Ty>, Ty)>,
}

// ---------------- Lexer ----------------

#[derive(Clone, Debug)]
enum T {
    Id(String),
    Num(i64),
    Str(String),
    /// A string literal with interpolation parts.
    StrI(Vec<StrPart>),
    Sym(String),
    Kw(String),
}

/// A piece of an interpolated string: literal text or an embedded `$name` / `${expr}`.
#[derive(Clone, Debug)]
pub enum StrPart { Lit(String), Name(String), Expr(Box<Expr>) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c == b'\n' || c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' {
            i += 1;
            let mut parts: Vec<StrPart> = Vec::new();
            let mut lit = String::new();
            let mut has_interp = false;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'$' && i + 1 < b.len() {
                    has_interp = true;
                    if !lit.is_empty() { parts.push(StrPart::Lit(core::mem::take(&mut lit))); }
                    i += 1;
                    if b[i] == b'{' {
                        // ${ expr } -- lex the inner text recursively as a token stream
                        i += 1; let es = i;
                        let mut depth = 1;
                        while i < b.len() && depth > 0 { if b[i] == b'{' { depth += 1; } else if b[i] == b'}' { depth -= 1; if depth == 0 { break; } } i += 1; }
                        let inner = core::str::from_utf8(&b[es..i]).unwrap_or("");
                        let mut sub = P { t: lex(inner)?, i: 0, type_params: Vec::new(), type_bounds: BTreeMap::new(), no_is: false, imports: Vec::new(), async_next: false };
                        let e = sub.parse_expr()?;
                        parts.push(StrPart::Expr(Box::new(e)));
                        i += 1; // consume '}'
                    } else if b[i].is_ascii_alphabetic() || b[i] == b'_' {
                        let ns = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                        parts.push(StrPart::Name(core::str::from_utf8(&b[ns..i]).unwrap_or("").to_string()));
                    } else { lit.push('$'); }
                } else { lit.push(b[i] as char); i += 1; }
            }
            if !lit.is_empty() { parts.push(StrPart::Lit(lit)); }
            if i < b.len() { i += 1; }
            if has_interp { o.push(T::StrI(parts)); } else {
                let s0 = match parts.into_iter().next() { Some(StrPart::Lit(x)) => x, _ => String::new() };
                o.push(T::Str(s0));
            }
            continue;
        }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "fun" | "val" | "var" | "return" | "if" | "else" | "while" | "for" | "in" | "break" | "continue" | "until" | "downTo" | "step" | "when" | "struct" | "interface" | "enum" | "class" | "data" | "object" | "companion" | "is" | "sealed" | "where" | "import" | "yield" | "async" | "await" | "try" | "catch" | "null" | "true" | "false" | "Ok" | "Err");
            o.push(if kw { T::Kw(w) } else { T::Id(w) });
            continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, "->" | "==" | "!=" | "<=" | ">=" | "&&" | "||" | "+=" | "-=" | "*=" | "/=" | "%=" | ".." | "?:" | "?." | "++" | "--") { o.push(T::Sym(two.to_string())); i += 2; continue; }
        o.push(T::Sym((c as char).to_string()));
        i += 1;
    }
    Ok(o)
}

// ---------------- Parser ----------------

struct P { t: Vec<T>, i: usize, type_params: Vec<String>, type_bounds: BTreeMap<String, alloc::vec::Vec<String>>, no_is: bool, imports: alloc::vec::Vec<String>, async_next: bool }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    /// `+=` `-=` `*=` `/=` `%=` -> the underlying binary op as a String.
    fn peek_compound_op(&self) -> Option<String> {
        match self.t.get(self.i) {
            Some(T::Sym(s)) => match s.as_str() {
                "+=" | "-=" | "*=" | "/=" | "%=" => Some(s.trim_end_matches('=').to_string()),
                _ => None,
            },
            _ => None,
        }
    }
    fn bump(&mut self) -> Option<T> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn eat_sym(&mut self, s: &str) -> Result<(), String> {
        match self.bump() { Some(T::Sym(x)) if x == s => Ok(()), o => Err(format!("expected `{}`, got {:?}", s, o)) }
    }
    fn at_sym(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Sym(x)) if x == s) }
    fn at_kw(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Kw(x)) if x == s) }


    /// Parse an optional `<T, U, ...>` type-parameter list. Returns the names.
    /// Parse a `companion object { val x = ..; fun f().. }` body (the `companion` keyword has
    /// already been consumed). Vals are returned (to become object members of `owner`); funcs are
    /// pushed as top-level `__obj_<owner>_<name>` functions.
    fn parse_companion(&mut self, owner: &str, funcs: &mut Vec<Func>) -> Result<alloc::vec::Vec<(String, Option<Ty>, Expr)>, String> {
        if !self.at_kw("object") { return Err("expected `object` after `companion`".into()); }
        self.bump();
        self.eat_sym("{")?;
        let mut vals: alloc::vec::Vec<(String, Option<Ty>, Expr)> = alloc::vec::Vec::new();
        while !self.at_sym("}") {
            if self.at_kw("fun") {
                self.bump();
                let mname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                self.eat_sym("(")?;
                let mut params = Vec::new();
                let mut defaults: Vec<Option<Expr>> = Vec::new();
                while !self.at_sym(")") {
                    let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                    self.eat_sym(":")?;
                    let pt = self.parse_type()?;
                    let d = if self.at_sym("=") { self.bump(); Some(self.parse_expr()?) } else { None };
                    params.push((pn, pt)); defaults.push(d);
                    if self.at_sym(",") { self.bump(); }
                }
                self.eat_sym(")")?;
                let ret = if self.at_sym("->") { self.bump(); self.parse_type()? } else { Ty::Void };
                self.eat_sym("{")?;
                let body = self.parse_block()?;
                funcs.push(Func { name: alloc::format!("__obj_{}_{}", owner, mname), params, ret, body, bounds: BTreeMap::new(), is_gen: false, is_async: false, defaults, ext_recv: None });
                continue;
            }
            if self.at_kw("val") || self.at_kw("var") {
                self.bump();
                let vn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("companion member name, got {:?}", o)) };
                let vty = if self.at_sym(":") { self.bump(); Some(self.parse_type()?) } else { None };
                self.eat_sym("=")?;
                let e = self.parse_expr()?;
                vals.push((vn, vty, e));
                continue;
            }
            return Err(format!("unexpected token in companion of `{}`", owner));
        }
        self.eat_sym("}")?;
        Ok(vals)
    }

    /// Parse an optional `where T : A, B, U : C` clause (before the body `{`). Returns extra
    /// bounds keyed by param name. Each clause starts `Name :`; commas within a clause are more
    /// bounds; a comma followed by `Id :` starts the next clause.
    fn parse_where_clause(&mut self) -> Result<BTreeMap<String, alloc::vec::Vec<String>>, String> {
        let mut out: BTreeMap<String, alloc::vec::Vec<String>> = BTreeMap::new();
        if !self.at_kw("where") { return Ok(out); }
        self.bump();
        loop {
            let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("where: expected type param, got {:?}", o)) };
            self.eat_sym(":")?;
            let mut bs: alloc::vec::Vec<String> = alloc::vec::Vec::new();
            loop {
                let b = match self.bump() { Some(T::Id(x)) => x, o => return Err(format!("where: expected bound, got {:?}", o)) };
                bs.push(b);
                if self.at_sym(",") {
                    // new clause if `Id :` follows; else another bound
                    if matches!(self.t.get(self.i + 1), Some(T::Id(_))) && matches!(self.t.get(self.i + 2), Some(T::Sym(x)) if x == ":") { break; }
                    self.bump(); continue;
                } else { break; }
            }
            out.entry(name).or_default().extend(bs);
            if self.at_sym(",") { self.bump(); continue; }
            break;
        }
        Ok(out)
    }

    fn parse_type_params(&mut self) -> Result<(alloc::vec::Vec<String>, BTreeMap<String, alloc::vec::Vec<String>>), String> {
        let mut names = alloc::vec::Vec::new();
        let mut bounds: BTreeMap<String, alloc::vec::Vec<String>> = BTreeMap::new();
        if self.at_sym("<") {
            self.bump();
            while !self.at_sym(">") {
                let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("type parameter, got {:?}", o)) };
                // optional single inline bound: `T : Number` (multi-bounds use a `where` clause)
                if self.at_sym(":") {
                    self.bump();
                    let bnd = match self.bump() { Some(T::Id(b)) => b, o => return Err(format!("bound name, got {:?}", o)) };
                    bounds.insert(n.clone(), alloc::vec![bnd]);
                }
                names.push(n);
                if self.at_sym(",") { self.bump(); }
            }
            self.eat_sym(">")?;
        }
        Ok((names, bounds))
    }

    fn parse_type(&mut self) -> Result<Ty, String> {
        // Function type: `(T, U) -> R` (arity 1/2/N map to Fn/Fn2/FnN).
        if matches!(self.peek(), Some(T::Sym(s)) if s == "(") {
            self.bump();
            let mut ps: alloc::vec::Vec<Ty> = alloc::vec::Vec::new();
            while !self.at_sym(")") {
                ps.push(self.parse_type()?);
                if self.at_sym(",") { self.bump(); }
            }
            self.eat_sym(")")?;
            self.eat_sym("->")?;
            let ret = self.parse_type()?;
            let base = match ps.len() {
                0 => Ty::Void,
                1 => Ty::Fn(Box::new(ps[0].clone()), Box::new(ret)),
                2 => Ty::Fn2(Box::new(ps[0].clone()), Box::new(ps[1].clone()), Box::new(ret)),
                _ => Ty::FnN(ps, Box::new(ret)),
            };
            if self.at_sym("?") { self.bump(); return Ok(Ty::Nullable(Box::new(base))); }
            return Ok(base);
        }
        let mut base = match self.peek().cloned() {
            Some(T::Sym(s)) if s == "[" => {
                self.bump();
                let inner = self.parse_type()?;
                self.eat_sym("]")?;
                Ty::List(Box::new(inner))
            }
            _ => self.parse_scalar_type()?,
        };
        // Generic application on a struct type: `Box<T>`, `Box<i64>` — erased to Box.
        if self.at_sym("<") {
            self.bump();
            let mut depth = 1;
            while depth > 0 {
                match self.bump() {
                    Some(T::Sym(x)) if x == "<" => depth += 1,
                    Some(T::Sym(x)) if x == ">" => depth -= 1,
                    Some(_) => {}
                    None => return Err("unclosed `<` in type".into()),
                }
            }
        }
        if self.at_sym("?") { self.bump(); base = Ty::Nullable(Box::new(base)); }
        return Ok(base);
    }

    fn parse_scalar_type(&mut self) -> Result<Ty, String> {
        Ok(match self.bump() {
            Some(T::Id(n)) if n == "i64" || n == "Int" => Ty::Int,
            Some(T::Id(n)) if n == "bool" || n == "Bool" || n == "Boolean" => Ty::Bool,
            Some(T::Id(n)) if n == "str" || n == "String" => Ty::Str,
            Some(T::Id(n)) if n == "Result" => {
                self.eat_sym("<")?;
                let a = self.parse_type()?;
                self.eat_sym(",")?;
                let b = self.parse_type()?;
                self.eat_sym(">")?;
                Ty::Result(Box::new(a), Box::new(b))
            }
            // A type parameter (T) shadows a struct name; otherwise a user struct type.
            Some(T::Id(n)) if self.type_params.contains(&n) => Ty::Param(n),
            Some(T::Id(n)) => Ty::Struct(n),
            o => return Err(format!("expected type, got {:?}", o)),
        })
    }

    fn parse_program(&mut self) -> Result<(Vec<EnumDef>, Vec<InterfaceDef>, Vec<StructDef>, Vec<ObjectDef>, Vec<Func>), String> {
        let mut funcs = Vec::new();
        let mut structs: Vec<StructDef> = Vec::new();
        let mut interfaces: Vec<InterfaceDef> = Vec::new();
        let mut enums: Vec<EnumDef> = Vec::new();
        let mut objects: Vec<ObjectDef> = Vec::new();
        while self.peek().is_some() {
            match self.bump() {
                Some(T::Kw(k)) if k == "import" => {
                    // `import std` / `import <module>` — record the module name.
                    let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("import name, got {:?}", o)) };
                    self.imports.push(n);
                }
                Some(T::Kw(k)) if k == "object" => {
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("object name, got {:?}", o)) };
                    self.eat_sym("{")?;
                    let mut vals: alloc::vec::Vec<(String, Option<Ty>, Expr)> = alloc::vec::Vec::new();
                    while !self.at_sym("}") {
                        if self.at_kw("fun") {
                            // method (no receiver): compiled to a top-level `__obj_<obj>_<name>` fn.
                            self.bump();
                            let mname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                            let (tparams, tbounds) = self.parse_type_params()?;
                            let saved_tp = core::mem::replace(&mut self.type_params, tparams);
                            let saved_b = core::mem::replace(&mut self.type_bounds, tbounds.clone());
                            self.eat_sym("(")?;
                            let mut params = Vec::new();
                            let mut defaults: Vec<Option<Expr>> = Vec::new();
                            while !self.at_sym(")") {
                                let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                                self.eat_sym(":")?;
                                let pt = self.parse_type()?;
                                let d = if self.at_sym("=") { self.bump(); Some(self.parse_expr()?) } else { None };
                                params.push((pn, pt)); defaults.push(d);
                                if self.at_sym(",") { self.bump(); }
                            }
                            self.eat_sym(")")?;
                            let ret = if self.at_sym("->") { self.bump(); self.parse_type()? } else { Ty::Void };
                            self.eat_sym("{")?;
                            let body = self.parse_block()?;
                            self.type_params = saved_tp;
                            self.type_bounds = saved_b;
                            funcs.push(Func { name: alloc::format!("__obj_{}_{}", name, mname), params, ret, body, bounds: tbounds, is_gen: false, is_async: false, defaults, ext_recv: None });
                            continue;
                        }
                        if self.at_kw("val") || self.at_kw("var") {
                            self.bump();
                            let vn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("object member name, got {:?}", o)) };
                            let vty = if self.at_sym(":") { self.bump(); Some(self.parse_type()?) } else { None };
                            self.eat_sym("=")?;
                            let e = self.parse_expr()?;
                            vals.push((vn, vty, e));
                            continue;
                        }
                        return Err(format!("unexpected token in object `{}`", name));
                    }
                    self.eat_sym("}")?;
                    if objects.iter().any(|o| o.name == name) { return Err(format!("duplicate object `{}`", name)); }
                    objects.push(ObjectDef { name, vals });
                }
                Some(T::Kw(k)) if k == "enum" => {
                    // `enum Color { RED, GREEN }` or `enum class Op(sym: str) { ADD("+"), SUB("-") }`
                    if self.at_kw("class") { self.bump(); }
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("enum name, got {:?}", o)) };
                    // optional constructor params: `(sym: str, ...)`
                    let mut params: alloc::vec::Vec<(String, Ty)> = alloc::vec::Vec::new();
                    if self.at_sym("(") {
                        self.bump();
                        while !self.at_sym(")") {
                            let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("enum param name, got {:?}", o)) };
                            self.eat_sym(":")?;
                            let pt = self.parse_type()?;
                            params.push((pn, pt));
                            if self.at_sym(",") { self.bump(); }
                        }
                        self.eat_sym(")")?;
                    }
                    self.eat_sym("{")?;
                    let mut variants: alloc::vec::Vec<(String, alloc::vec::Vec<Expr>)> = alloc::vec::Vec::new();
                    while !self.at_sym("}") {
                        let vn = match self.bump() { Some(T::Id(v)) => v, o => return Err(format!("enum variant, got {:?}", o)) };
                        let mut args: alloc::vec::Vec<Expr> = alloc::vec::Vec::new();
                        if self.at_sym("(") {
                            self.bump();
                            while !self.at_sym(")") { args.push(self.parse_expr()?); if self.at_sym(",") { self.bump(); } }
                            self.eat_sym(")")?;
                        }
                        if !params.is_empty() && args.len() != params.len() {
                            return Err(format!("enum variant `{}` expects {} constructor arg(s), got {}", vn, params.len(), args.len()));
                        }
                        variants.push((vn, args));
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym("}")?;
                    if enums.iter().any(|e| e.name == name) { return Err(format!("duplicate enum `{}`", name)); }
                    enums.push(EnumDef { name, variants, params });
                }
                Some(T::Kw(k)) if k == "interface" => {
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("interface name, got {:?}", o)) };
                    self.eat_sym("{")?;
                    let mut methods = Vec::new();
                    while !self.at_sym("}") {
                        if self.at_kw("fun") { self.bump(); } else { break; }
                        let mname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                        self.eat_sym("(")?;
                        let mut argtys = Vec::new();
                        while !self.at_sym(")") {
                            // skip an optional `name:` then a type
                            if let Some(T::Id(_)) = self.peek() { if matches!(self.t.get(self.i + 1), Some(T::Sym(x)) if x == ":") { self.bump(); self.bump(); } }
                            argtys.push(self.parse_type()?);
                            if self.at_sym(",") { self.bump(); }
                        }
                        self.eat_sym(")")?;
                        let ret = if self.at_sym("->") { self.bump(); self.parse_type()? } else { Ty::Void };
                        methods.push((mname, argtys, ret));
                    }
                    self.eat_sym("}")?;
                    if interfaces.iter().any(|i| i.name == name) { return Err(format!("duplicate interface `{}`", name)); }
                    interfaces.push(InterfaceDef { name, methods });
                }
                Some(T::Kw(k)) if k == "data" => {
                    // `data class X(f1: T1, f2: T2) { ... }`  (also `data struct`). The leading
                    // `data` was already consumed by the enclosing `match self.bump()`.
                    let kw2 = match self.bump() { Some(T::Kw(x)) if x == "class" || x == "struct" => x, o => return Err(format!("expected `class` after `data`, got {:?}", o)) };
                    let _ = kw2;
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("data class name, got {:?}", o)) };
                    let (tparams, tbounds) = self.parse_type_params()?;
                    let saved_tp = core::mem::replace(&mut self.type_params, tparams);
                    let saved_bounds = core::mem::replace(&mut self.type_bounds, tbounds);
                    // primary constructor params become the data fields: `(x: T, y: U)`
                    let mut fields: alloc::vec::Vec<(String, Ty)> = alloc::vec::Vec::new();
                    self.eat_sym("(")?;
                    while !self.at_sym(")") {
                        let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("data field name, got {:?}", o)) };
                        self.eat_sym(":")?;
                        let pt = self.parse_type()?;
                        fields.push((pn, pt));
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym(")")?;
                    // optional body with extra methods
                    let mut implements: Vec<String> = Vec::new();
                    if self.at_sym(":") { self.bump(); loop { match self.bump() { Some(T::Id(n)) => implements.push(n), o => return Err(format!("interface name, got {:?}", o)) } if self.at_sym(",") { self.bump(); } else { break; } } }
                    if self.at_sym("{") {
                        self.bump();
                        while !self.at_sym("}") {
                            if self.at_kw("companion") {
                                self.bump();
                                let cvals = self.parse_companion(&name, &mut funcs)?;
                                objects.push(ObjectDef { name: name.clone(), vals: cvals });
                                continue;
                            }
                            if self.at_kw("fun") {
                                self.bump();
                                let mname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                                self.eat_sym("(")?;
                                let mut mparams: Vec<(String, Ty)> = alloc::vec![("self".to_string(), Ty::Struct(name.clone()))];
                                while !self.at_sym(")") {
                                    let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                                    self.eat_sym(":")?;
                                    let pt = self.parse_type()?;
                                    mparams.push((pn, pt));
                                    if self.at_sym(",") { self.bump(); }
                                }
                                self.eat_sym(")")?;
                                let ret = if self.at_sym("->") { self.bump(); self.parse_type()? } else { Ty::Void };
                                self.eat_sym("{")?;
                                let body = self.parse_block()?;
                                funcs.push(Func { name: alloc::format!("{}_{}", name, mname), params: mparams, ret, body, bounds: self.type_bounds.clone(), is_gen: false, is_async: false, defaults: Vec::new(), ext_recv: None });
                                continue;
                            }
                            self.bump();
                        }
                        self.eat_sym("}")?;
                    }
                    if structs.iter().any(|s| s.name == name) { return Err(format!("duplicate struct `{}`", name)); }
                    // auto-derived methods: toString() and copy(...)
                    funcs.push(data_to_string(&name, &fields));
                    funcs.push(data_copy(&name, &fields));
                    structs.push(StructDef { name, fields, implements, is_data: true, is_sealed: false });
                    self.type_params = saved_tp;
                    self.type_bounds = saved_bounds;
                }
                Some(T::Kw(k)) if k == "sealed" => {
                    // `sealed struct X { ... }` / `sealed class X`
                    let kw2 = match self.bump() { Some(T::Kw(x)) if x == "struct" || x == "class" => x, o => return Err(format!("expected `struct`/`class` after `sealed`, got {:?}", o)) };
                    let _ = kw2;
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("sealed name, got {:?}", o)) };
                    let (tparams, tbounds) = self.parse_type_params()?;
                    let saved_tp = core::mem::replace(&mut self.type_params, tparams);
                    let saved_bounds = core::mem::replace(&mut self.type_bounds, tbounds);
                    let mut implements: Vec<String> = Vec::new();
                    if self.at_sym(":") { self.bump(); loop { match self.bump() { Some(T::Id(n)) => implements.push(n), o => return Err(format!("interface name, got {:?}", o)) } if self.at_sym(",") { self.bump(); } else { break; } } }
                    self.eat_sym("{")?;
                    let mut fields = Vec::new();
                    while !self.at_sym("}") {
                        if self.at_kw("fun") {
                            self.bump();
                            let mname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                            self.eat_sym("(")?;
                            let mut mparams: Vec<(String, Ty)> = alloc::vec![("self".to_string(), Ty::Struct(name.clone()))];
                            while !self.at_sym(")") {
                                let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                                self.eat_sym(":")?;
                                let pt = self.parse_type()?;
                                mparams.push((pn, pt));
                                if self.at_sym(",") { self.bump(); }
                            }
                            self.eat_sym(")")?;
                            let ret = if self.at_sym("->") { self.bump(); self.parse_type()? } else { Ty::Void };
                            self.eat_sym("{")?;
                            let body = self.parse_block()?;
                            funcs.push(Func { name: alloc::format!("{}_{}", name, mname), params: mparams, ret, body, bounds: self.type_bounds.clone(), is_gen: false, is_async: false, defaults: Vec::new(), ext_recv: None });
                            continue;
                        }
                        let fname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("field name, got {:?}", o)) };
                        self.eat_sym(":")?;
                        let ft = self.parse_type()?;
                        fields.push((fname, ft));
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym("}")?;
                    if structs.iter().any(|s| s.name == name) { return Err(format!("duplicate struct `{}`", name)); }
                    structs.push(StructDef { name, fields, implements, is_data: false, is_sealed: true });
                    self.type_params = saved_tp;
                    self.type_bounds = saved_bounds;
                }
                Some(T::Kw(k)) if k == "struct" || k == "class" => {
                    let is_data = false;
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("struct name, got {:?}", o)) };
                    let (tparams, tbounds) = self.parse_type_params()?;
                    let saved_tp = core::mem::replace(&mut self.type_params, tparams);
                    // struct methods share the struct's generic bounds
                    let saved_bounds = core::mem::replace(&mut self.type_bounds, tbounds);
                    // optional `: I1, I2` implementation list
                    let mut implements: Vec<String> = Vec::new();
                    if self.at_sym(":") {
                        self.bump();
                        loop {
                            match self.bump() { Some(T::Id(n)) => implements.push(n), o => return Err(format!("interface name, got {:?}", o)) }
                            if self.at_sym(",") { self.bump(); } else { break; }
                        }
                    }
                    self.eat_sym("{")?;
                    let mut fields = Vec::new();
                    while !self.at_sym("}") {
                        if self.at_kw("companion") {
                            self.bump();
                            let cvals = self.parse_companion(&name, &mut funcs)?;
                            objects.push(ObjectDef { name: name.clone(), vals: cvals });
                            continue;
                        }
                        if self.at_kw("fun") {
                            // method: `fun m(a: T, ...) -> R { ... }`; lowered to `Name_m(self, a, ...)`.
                            self.bump();
                            let mname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                            self.eat_sym("(")?;
                            let mut mparams: Vec<(String, Ty)> = alloc::vec![("self".to_string(), Ty::Struct(name.clone()))];
                            while !self.at_sym(")") {
                                let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                                self.eat_sym(":")?;
                                let pt = self.parse_type()?;
                                mparams.push((pn, pt));
                                if self.at_sym(",") { self.bump(); }
                            }
                            self.eat_sym(")")?;
                            let ret = if self.at_sym("->") { self.bump(); self.parse_type()? } else { Ty::Void };
                            self.eat_sym("{")?;
                            let body = self.parse_block()?;
                            funcs.push(Func { name: alloc::format!("{}_{}", name, mname), params: mparams, ret, body, bounds: self.type_bounds.clone(), is_gen: false, is_async: false, defaults: Vec::new(), ext_recv: None });
                            continue;
                        }
                        let fname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("field name, got {:?}", o)) };
                        self.eat_sym(":")?;
                        let ft = self.parse_type()?;
                        fields.push((fname, ft));
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym("}")?;
                    if structs.iter().any(|s| s.name == name) { return Err(format!("duplicate struct `{}`", name)); }
                    structs.push(StructDef { name, fields, implements, is_data, is_sealed: false });
                    self.type_params = saved_tp;
                    self.type_bounds = saved_bounds;
                }
                Some(T::Kw(k)) if k == "async" => {
                    // `async fun name(...)` — the following fun is an async task function.
                    self.async_next = true;
                }
                Some(T::Kw(k)) if k == "fun" => {
                    // Optional extension receiver: `fun Recv.name(...)`. We detect it by a
                    // `Type .` prefix where the first token is a type keyword/identifier and the
                    // next token is `.`. (`fun name(...)` has an `Id` then `(`.)
                    let mut ext_recv: Option<Ty> = None;
                    let mut name = String::new();
                    // Peek: a type followed by `.` marks an extension receiver. This includes a bare
                    // `Id` (`fun String.x`) or a bracketed list type (`fun [i64].x`).
                    let is_ext = (matches!(self.peek(), Some(T::Id(_))) || matches!(self.peek(), Some(T::Sym(x)) if x == "["))
                        && (matches!(self.t.get(self.i + 1), Some(T::Sym(x)) if x == ".")
                            || matches!(self.peek(), Some(T::Sym(x)) if x == "["));
                    if is_ext {
                        let rt = self.parse_type()?;
                        self.eat_sym(".")?;
                        ext_recv = Some(rt);
                        name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fun name, got {:?}", o)) };
                    } else {
                        name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fun name, got {:?}", o)) };
                    }
                    let (tparams, tbounds) = self.parse_type_params()?;
                    let saved = core::mem::replace(&mut self.type_params, tparams);
                    let saved_bounds = core::mem::replace(&mut self.type_bounds, tbounds.clone());
                    self.eat_sym("(")?;
                    let mut params = Vec::new();
                    let mut defaults: Vec<Option<Expr>> = Vec::new();
                    // extension receiver becomes the first `self` param
                    if let Some(rt) = &ext_recv { params.push(("self".to_string(), rt.clone())); defaults.push(None); }
                    while !self.at_sym(")") {
                        let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                        self.eat_sym(":")?;
                        let pt = self.parse_type()?;
                        // optional default: `x: i64 = 0`
                        let d = if self.at_sym("=") { self.bump(); Some(self.parse_expr()?) } else { None };
                        params.push((pn, pt));
                        defaults.push(d);
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym(")")?;
                    let ret = if self.at_sym("->") { self.bump(); self.parse_type()? } else { Ty::Void };
                    // optional `where T : A, B, ...` multi-bound clause
                    let whereb = self.parse_where_clause()?;
                    let mut tbounds = tbounds; for (k, v) in whereb { tbounds.entry(k).or_default().extend(v); }
                    self.type_bounds = tbounds.clone();
                    self.eat_sym("{")?;
                    let body = self.parse_block()?;
                    self.type_params = saved;
                    self.type_bounds = saved_bounds;
                    // Extension funcs are mangled `__ext_<name>` so `recv.name()` can dispatch to them.
                    let fname = if let Some(rt) = &ext_recv { alloc::format!("__ext_{}_{}", ty_tag(rt), name) } else { name };
                    let is_gen = stmts_have_yield(&body);
                    let is_async = core::mem::replace(&mut self.async_next, false);
                    funcs.push(Func { name: fname, params, ret, body, bounds: tbounds, is_gen, is_async, defaults, ext_recv });
                }
                Some(T::Kw(k)) if k == "val" || k == "var" => {
                    // top-level script: wrap into main later (reject for simplicity)
                    return Err("top-level statements: use `fun main() { ... }`".into());
                }
                other => return Err(format!("unexpected at top level: {:?}", other)),
            }
        }
        Ok((enums, interfaces, structs, objects, funcs))
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.at_sym("}") && self.peek().is_some() {
            if let Some(s) = self.parse_stmt()? { out.push(s); }
        }
        self.eat_sym("}")?;
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "val" || k == "var" => {
                let mutable = k == "var";
                self.bump();
                let kw = if mutable { "var" } else { "val" };
                // Destructuring: `val (a, b, ...) = expr`. Desugared into a temp plus component
                // vals: `val (a,b) = p` -> `val __ds = p; val a = __ds.first; val b = __ds.second`
                // (Pair uses .first/.second; data-class/struct values use field names 1:1 sorted).
                if self.at_sym("(") {
                    self.bump();
                    let mut names = alloc::vec::Vec::new();
                    while !self.at_sym(")") {
                        match self.bump() { Some(T::Id(n)) => names.push(n), o => return Err(format!("destructuring name, got {:?}", o)) }
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym(")")?;
                    let ty = if self.at_sym(":") { self.bump(); Some(self.parse_type()?) } else { None };
                    self.eat_sym("=")?;
                    let init = self.parse_expr()?;
                    // Components: for a Pair use first/second; otherwise use the binding name as the
                    // field (so `val (x, y) = point` reads point.x / point.y).
                    let tmp = alloc::format!("__ds{}", self.i);
                    let mut out: alloc::vec::Vec<Stmt> = Vec::new();
                    out.push(Stmt::Val { name: tmp.clone(), ty: None, init, mutable: false });
                    for (idx, n) in names.iter().enumerate() {
                        let field = Expr::Field(Box::new(Expr::Var(tmp.clone())), alloc::format!("__comp{}", idx));
                        out.push(Stmt::Val { name: n.clone(), ty: None, init: field, mutable });
                    }
                    // Return a block via a synthetic If-less sequence: we can't return multiple stmts
                    // from parse_stmt, so wrap in a Stmt::If(true){...} ... instead use a dedicated
                    // multi-val: easiest is to emit as a Stmt::Block. We add that variant below.
                    return Ok(Some(Stmt::Block(out)));
                }
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("{} name, got {:?}", kw, o)) };
                let ty = if self.at_sym(":") { self.bump(); Some(self.parse_type()?) } else { None };
                self.eat_sym("=")?;
                let init = self.parse_expr()?;
                Ok(Some(Stmt::Val { name, ty, init, mutable }))
            }
            Some(T::Kw(k)) if k == "yield" => {
                self.bump();
                if self.at_sym("(") { self.bump(); let e = self.parse_expr()?; self.eat_sym(")")?; Ok(Some(Stmt::Yield(e))) }
                else { let e = self.parse_expr()?; Ok(Some(Stmt::Yield(e))) }
            }
            Some(T::Kw(k)) if k == "break" => { self.bump(); Ok(Some(Stmt::Break)) }
            Some(T::Kw(k)) if k == "continue" => { self.bump(); Ok(Some(Stmt::Continue)) }
            Some(T::Kw(k)) if k == "return" => {
                self.bump();
                let e = self.parse_expr()?;
                Ok(Some(Stmt::Return(e)))
            }
            Some(T::Kw(k)) if k == "if" => {
                self.bump();
                let cond = self.parse_expr()?;
                self.eat_sym("{")?;
                let then = self.parse_block()?;
                let els = if self.at_kw("else") {
                    self.bump();
                    if self.at_kw("if") {
                        // else-if chain: parse the nested if as a single-statement else block
                        let nested = self.parse_stmt()?.into_iter().collect::<Vec<_>>();
                        nested
                    } else {
                        self.eat_sym("{")?; self.parse_block()?
                    }
                } else { Vec::new() };
                Ok(Some(Stmt::If { cond, then, els }))
            }
            Some(T::Kw(k)) if k == "while" => {
                self.bump();
                let cond = self.parse_expr()?;
                self.eat_sym("{")?;
                let body = self.parse_block()?;
                Ok(Some(Stmt::While { cond, body }))
            }
            Some(T::Kw(k)) if k == "for" => {
                self.bump();
                let var = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("for var, got {:?}", o)) };
                if !self.at_kw("in") { return Err("expected `in` in for-loop".into()); }
                self.bump();
                let first = self.parse_expr()?;
                // `a..b` (inclusive) / `a until b` (exclusive) / `a downTo b`, optional `step n`
                let mut range: Option<(Expr, bool, bool)> = None; // (hi, inclusive, descending)
                if self.at_sym("..") { self.bump(); let hi = self.parse_expr()?; range = Some((hi, true, false)); }
                else if self.at_kw("until") { self.bump(); let hi = self.parse_expr()?; range = Some((hi, false, false)); }
                else if self.at_kw("downTo") { self.bump(); let hi = self.parse_expr()?; range = Some((hi, true, true)); }
                if let Some((hi, inclusive, descending)) = range {
                    let step = if self.at_kw("step") { self.bump(); Some(self.parse_expr()?) } else { None };
                    self.eat_sym("{")?;
                    let body = self.parse_block()?;
                    Ok(Some(Stmt::ForRange { var, lo: first, hi, inclusive, descending, step, body }))
                } else {
                    self.eat_sym("{")?;
                    let body = self.parse_block()?;
                    Ok(Some(Stmt::ForIn { var, list: first, body }))
                }
            }
            Some(T::Id(n)) if n == "repeat" => {
                self.bump();
                self.eat_sym("(")?;
                let count = self.parse_expr()?;
                self.eat_sym(")")?;
                self.eat_sym("{")?;
                let body = self.parse_block()?;
                Ok(Some(Stmt::Repeat { count, body }))
            }
            Some(T::Id(n)) if n == "print" || n == "println" => {
                self.bump();
                self.eat_sym("(")?;
                let e = self.parse_expr()?;
                self.eat_sym(")")?;
                Ok(Some(Stmt::Print(e)))
            }
            Some(T::Id(_)) => {
                let name = match self.bump() { Some(T::Id(n)) => n, _ => unreachable!() };
                // method-call statement: `name.method(...)` or `name.method { ... }`
                if self.at_sym(".") && matches!(self.t.get(self.i + 2), Some(T::Sym(x)) if x == "(" || x == "{") {
                    let mut e = Expr::Var(name.clone());
                    while self.at_sym(".") {
                        self.bump();
                        let f = match self.bump() { Some(T::Id(x)) => x, o => return Err(format!("method name, got {:?}", o)) };
                        if self.at_sym("(") {
                            self.bump();
                            let mut args = Vec::new();
                            while !self.at_sym(")") { args.push(self.parse_call_arg()?); if self.at_sym(",") { self.bump(); } }
                            self.eat_sym(")")?;
                            e = Expr::Method(Box::new(e), f, args);
                        } else if self.at_sym("{") {
                            let lam = self.parse_primary()?;
                            e = Expr::Method(Box::new(e), f, alloc::vec![lam]);
                        } else { break; }
                    }
                    return Ok(Some(Stmt::ExprStmt(e)));
                }
                // `name[idx,...] = expr`  (single index)  or  `name = expr`
                if self.at_sym("[") {
                    self.bump();
                    let idx = self.parse_expr()?;
                    self.eat_sym("]")?;
                    self.eat_sym("=")?;
                    let val = self.parse_expr()?;
                    Ok(Some(Stmt::IndexSet(name, idx, val)))
                } else if self.at_sym(".") {
                    self.bump();
                    let field = match self.bump() { Some(T::Id(x)) => x, o => return Err(format!("field name, got {:?}", o)) };
                    self.eat_sym("=")?;
                    let val = self.parse_expr()?;
                    Ok(Some(Stmt::FieldSet(name, field, val)))
                } else if self.at_sym("=") {
                    self.bump();
                    let e = self.parse_expr()?;
                    Ok(Some(Stmt::Assign(name, e)))
                } else if self.at_sym("++") {
                    self.bump();
                    let lhs = Expr::Var(name.clone());
                    let combined = Expr::Bin("+".into(), Box::new(lhs), Box::new(Expr::Int(1)));
                    Ok(Some(Stmt::Assign(name, combined)))
                } else if self.at_sym("--") {
                    self.bump();
                    let lhs = Expr::Var(name.clone());
                    let combined = Expr::Bin("-".into(), Box::new(lhs), Box::new(Expr::Int(1)));
                    Ok(Some(Stmt::Assign(name, combined)))
                } else if let Some(op) = self.peek_compound_op() {
                    self.bump();
                    let rhs = self.parse_expr()?;
                    let lhs = Expr::Var(name.clone());
                    let combined = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
                    Ok(Some(Stmt::Assign(name, combined)))
                } else {
                    Err(format!("unexpected identifier `{}` (expected `=` or a call)", name))
                }
            }
            // Expression statement led by a non-identifier (e.g. a list literal receiver:
            // `[1,2,3].forEach { x -> .. }`). Parse the whole expression as a statement.
            Some(T::Sym(sym)) if sym == "[" || sym == "(" => {
                let e = self.parse_expr()?;
                Ok(Some(Stmt::ExprStmt(e)))
            }
            Some(_) => { self.bump(); Ok(None) }
            None => Ok(None),
        }
    }

    /// Parse an expression that must NOT consume a following `is` (when-arm body).
    fn parse_expr_no_is(&mut self) -> Result<Expr, String> {
        let saved = self.no_is; self.no_is = true;
        let r = self.parse_expr();
        self.no_is = saved; r
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_or()?;
        while self.at_sym("?:") { self.bump(); let r = self.parse_or()?; l = Expr::Elvis(Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_and()?;
        while self.at_sym("||") { self.bump(); let r = self.parse_and()?; l = Expr::Bin("||".into(), Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_cmp()?;
        while self.at_sym("&&") { self.bump(); let r = self.parse_cmp()?; l = Expr::Bin("&&".into(), Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_add()?;
        loop {
            if !self.no_is && self.at_kw("is") {
                self.bump();
                let t = self.parse_type()?;
                l = Expr::IsType(Box::new(l), t);
                continue;
            }
            let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "=="|"!="|"<"|">"|"<="|">=") => s.clone(), _ => break };
            self.bump();
            let r = self.parse_add()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_mul()?;
        loop {
            let op = match self.peek() { Some(T::Sym(s)) if s == "+" || s == "-" => s.clone(), _ => break };
            self.bump();
            let r = self.parse_mul()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_unary()?;
        loop {
            let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break };
            self.bump();
            let r = self.parse_unary()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    /// Parse a call argument: either `expr` or `name = expr` (a named argument).
    fn parse_call_arg(&mut self) -> Result<Expr, String> {
        if let Some(T::Id(n)) = self.peek().cloned() {
            // only treat `Id = ...` as a named arg if `=` (not `==`) follows
            if matches!(self.t.get(self.i + 1), Some(T::Sym(x)) if x == "=") {
                self.bump(); self.bump();
                let e = self.parse_expr()?;
                return Ok(Expr::NamedArg(n, Box::new(e)));
            }
        }
        self.parse_expr()
    }


    /// Parse a lambda body: either a single expression, or a statement sequence ending in a tail
    /// expression. Returns an Expr (a StmtBlock when there are statements + a tail).
    fn parse_lambda_body(&mut self) -> Result<Expr, String> {
        let mut stmts: alloc::vec::Vec<Stmt> = alloc::vec::Vec::new();
        loop {
            // Closing brace with no tail: allow it when there were statements (a void-style body,
            // e.g. `also { x -> c = x }`); the value is 0 (ignored by `also`).
            if self.at_sym("}") {
                if !stmts.is_empty() { return Ok(Expr::StmtBlock(stmts, Box::new(Expr::Int(0)))); }
                return Err("lambda body needs a tail expression".into());
            }
            // A statement like `val x = ..` / `name = ..` / `name[i] = ..` is a precursor; the final
            // expression (not followed by a statement boundary) is the tail.
            // Simple heuristic: if the upcoming tokens form `Id =` or `Id [..] =` or `val`, parse a
            // statement; else parse the tail expression and stop.
            let starts_stmt = self.at_kw("val") || self.at_kw("var")
                || (matches!(self.peek(), Some(T::Id(_))) && matches!(self.t.get(self.i+1), Some(T::Sym(x)) if x=="="))
                || (matches!(self.peek(), Some(T::Id(_))) && matches!(self.t.get(self.i+1), Some(T::Sym(x)) if x=="["));
            if starts_stmt {
                if let Some(st) = self.parse_stmt()? { stmts.push(st); }
                // statements parse_stmt may consume the '}' of inner blocks; loop continues.
                continue;
            }
            let tail = self.parse_expr()?;
            if stmts.is_empty() { return Ok(tail); }
            return Ok(Expr::StmtBlock(stmts, Box::new(tail)));
        }
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.at_kw("await") { self.bump(); return Ok(Expr::Await(Box::new(self.parse_unary()?))); }
        if self.at_sym("-") { self.bump(); return Ok(Expr::Neg(Box::new(self.parse_unary()?))); }
        if self.at_sym("!") { self.bump(); return Ok(Expr::Not(Box::new(self.parse_unary()?))); }
        let mut e = self.parse_primary()?;
        loop {
            if self.at_sym("?.") {
                self.bump();
                let f = match self.bump() { Some(T::Id(x)) => x, o => return Err(format!("safe-call name, got {:?}", o)) };
                self.eat_sym("(")?;
                let mut args = Vec::new();
                while !self.at_sym(")") { args.push(self.parse_call_arg()?); if self.at_sym(",") { self.bump(); } }
                self.eat_sym(")")?;
                e = Expr::SafeMethod(Box::new(e), f, args);
            }
            else if self.at_sym("?") { self.bump(); e = Expr::Try(Box::new(e)); }
            else if self.at_sym("[") { self.bump(); let idx = self.parse_expr()?; self.eat_sym("]")?; e = Expr::Index(Box::new(e), Box::new(idx)); }
            else if self.at_sym(".") {
                self.bump();
                let f = match self.bump() { Some(T::Id(x)) => x, o => return Err(format!("field/method name, got {:?}", o)) };
                if self.at_sym("(") {
                    self.bump();
                    let mut args = Vec::new();
                    while !self.at_sym(")") { args.push(self.parse_call_arg()?); if self.at_sym(",") { self.bump(); } }
                    self.eat_sym(")")?;
                    // trailing lambda after parens: `xs.fold(0) { acc, x -> ... }`.
                    // Only when `{` starts a lambda (an identifier param), NOT a block whose
                    // first token is a keyword (so `while c.len() { var x = .. }` parses as a loop).
                    // A trailing lambda looks like `{ Id ->` / `{ Id,` / `{ }`. A block after a
                    // method call (`if xs.contains(2) { print(..) }`) starts with `{ Id (` etc. and
                    // must NOT be taken as a lambda, so require `->`/`,`/`}` right after the param id.
                    let lambda_follows = match (self.t.get(self.i + 1), self.t.get(self.i + 2)) {
                        (Some(T::Id(_)), Some(T::Sym(x))) => x == "->" || x == ",",
                        (Some(T::Sym(x)), _) => x == "}",
                        _ => false,
                    };
                    if self.at_sym("{") && lambda_follows {
                        let lam = self.parse_primary()?;
                        args.push(lam);
                    }
                    e = Expr::Method(Box::new(e), f, args);
                } else if self.at_sym("{") {
                    // trailing-lambda method call: `xs.map { x -> ... }`
                    let lam = self.parse_primary()?; // parses the `{ x -> ... }` lambda
                    e = Expr::Method(Box::new(e), f, alloc::vec![lam]);
                } else {
                    e = Expr::Field(Box::new(e), f);
                }
            }
            else { break; }
        }
        Ok(e)
    }
    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::StrI(parts)) => Ok(Expr::Interp(parts)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Kw(k)) if k == "null" => Ok(Expr::Null),
            Some(T::Kw(k)) if k == "Ok" => { self.eat_sym("(")?; let e = self.parse_expr()?; self.eat_sym(")")?; Ok(Expr::Ok(Box::new(e))) }
            Some(T::Kw(k)) if k == "Err" => { self.eat_sym("(")?; let e = self.parse_expr()?; self.eat_sym(")")?; Ok(Expr::Err(Box::new(e))) }
            Some(T::Kw(k)) if k == "if" => {
                let cond = self.parse_expr()?;
                self.eat_sym("{")?; let a = self.parse_expr()?; self.eat_sym("}")?;
                if !self.at_kw("else") { return Err("`if`-expression needs an `else` branch".into()); }
                self.bump();
                self.eat_sym("{")?; let b = self.parse_expr()?; self.eat_sym("}")?;
                Ok(Expr::If(Box::new(cond), Box::new(a), Box::new(b)))
            }
            Some(T::Kw(k)) if k == "try" => {
                self.eat_sym("{")?;
                let e = self.parse_expr()?;
                self.eat_sym("}")?;
                if !self.at_kw("catch") { return Err("`try` needs a `catch` clause".into()); }
                self.bump();
                let var = match self.bump() { Some(T::Id(n)) => n, Some(T::Sym(x)) if x == "(" => { let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("catch var, got {:?}", o)) }; self.eat_sym(")")?; n }, o => return Err(format!("catch binding, got {:?}", o)) };
                self.eat_sym("{")?;
                let h = self.parse_expr()?;
                self.eat_sym("}")?;
                Ok(Expr::TryCatch(Box::new(e), var, Box::new(h)))
            }
            Some(T::Kw(k)) if k == "when" => {
                // Subject-less form: `when { cond -> expr ... else -> expr }`
                if self.at_sym("{") {
                    self.bump();
                    let mut arms: Vec<(Expr, Expr)> = Vec::new();
                    let mut els: Option<Expr> = None;
                    while !self.at_sym("}") {
                        if self.at_kw("else") {
                            self.bump();
                            let e = if self.at_sym("->") { self.bump(); self.parse_expr()? }
                                    else { self.eat_sym("{")?; let x = self.parse_expr()?; self.eat_sym("}")?; x };
                            els = Some(e);
                        } else {
                            if els.is_some() { return Err("`else` must be the last arm of `when`".into()); }
                            let c = self.parse_expr()?;
                            let e = if self.at_sym("->") { self.bump(); self.parse_expr()? }
                                    else { self.eat_sym("{")?; let x = self.parse_expr()?; self.eat_sym("}")?; x };
                            arms.push((c, e));
                        }
                    }
                    self.eat_sym("}")?;
                    let els = els.ok_or_else(|| "`when`-expression needs an `else` arm".to_string())?;
                    return Ok(Expr::WhenCond(arms, Box::new(els)));
                }
                let subject = self.parse_expr()?;
                self.eat_sym("{")?;
                let mut arms: Vec<(Option<Expr>, Expr)> = Vec::new();
                let mut seen_else = false;
                while !self.at_sym("}") {
                    if self.at_kw("else") {
                        self.bump();
                        let e = if self.at_sym("->") { self.bump(); self.parse_expr()? }
                                else { self.eat_sym("{")?; let x = self.parse_expr()?; self.eat_sym("}")?; x };
                        arms.push((None, e));
                        seen_else = true;
                    } else {
                        if seen_else { return Err("`else` must be the last arm of `when`".into()); }
                        // one or more conditions: `a, b -> expr`  or  `c { expr }`, or a type
                        // test `is T -> expr` (subject tested against T).
                        let parse_arm_cond = |p: &mut P| -> Result<Expr, String> {
                            if p.at_kw("is") {
                                p.bump();
                                let t = p.parse_type()?;
                                Ok(Expr::IsType(Box::new(Expr::Var("__when_subject".to_string())), t))
                            } else { p.parse_expr() }
                        };
                        let mut conds = alloc::vec![parse_arm_cond(self)?];
                        while self.at_sym(",") { self.bump(); conds.push(parse_arm_cond(self)?); }
                        if self.at_sym("->") {
                            self.bump();
                            let e = self.parse_expr_no_is()?;
                            for c in conds { arms.push((Some(c), e.clone())); }
                        } else {
                            self.eat_sym("{")?; let e = self.parse_expr_no_is()?; self.eat_sym("}")?;
                            for c in conds { arms.push((Some(c), e.clone())); }
                        }
                    }
                }
                self.eat_sym("}")?;
                // `else` is required for ordinary `when`; it may be omitted only when every arm is
                // a type test (`is T ->`), i.e. a sealed-exhaustive match (checked later).
                // `else` may be omitted; exhaustiveness (sealed/enum) is validated by the checker.
                // A bare `when` with no arms still needs an else to be meaningful.
                if !seen_else && arms.is_empty() {
                    return Err("`when`-expression needs an `else` arm".into());
                }
                Ok(Expr::When(Box::new(subject), arms))
            }
            Some(T::Id(n)) => {
                if self.at_sym("(") {
                    self.bump();
                    let mut args = Vec::new();
                    while !self.at_sym(")") {
                        args.push(self.parse_call_arg()?);
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym(")")?;
                    Ok(Expr::Call(n, args))
                } else if self.at_sym("{") && matches!(self.t.get(self.i + 1), Some(T::Id(_))) && matches!(self.t.get(self.i + 2), Some(T::Sym(x)) if x == ":") {
                    // struct construction: `Name { f: e, ... }`  (guard: `{ Id :` to not shadow `when x { ... }`)
                    self.bump();
                    let mut fields = Vec::new();
                    while !self.at_sym("}") {
                        let fname = match self.bump() { Some(T::Id(x)) => x, o => return Err(format!("field name, got {:?}", o)) };
                        self.eat_sym(":")?;
                        let e = self.parse_expr()?;
                        fields.push((fname, e));
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym("}")?;
                    Ok(Expr::StructLit(n, fields))
                } else { Ok(Expr::Var(n)) }
            }
            Some(T::Sym(s)) if s == "(" => {
                let first = self.parse_expr()?;
                if self.at_sym(",") {
                    // tuple literal `(a, b, ...)` -> a pair (2-tuple) via the `__pair` builtin.
                    let mut items = alloc::vec![first];
                    while self.at_sym(",") { self.bump(); items.push(self.parse_expr()?); }
                    self.eat_sym(")")?;
                    if items.len() != 2 { return Err("tuple literals support exactly 2 elements (pairs)".into()); }
                    Ok(Expr::Call("__pair".to_string(), items))
                } else {
                    self.eat_sym(")")?; Ok(first)
                }
            }
            Some(T::Sym(s)) if s == "[" => {
                let mut items = Vec::new();
                while !self.at_sym("]") {
                    items.push(self.parse_expr()?);
                    if self.at_sym(",") { self.bump(); }
                }
                self.eat_sym("]")?;
                Ok(Expr::ListLit(items))
            }
            Some(T::Sym(s)) if s == "{" => {
                // lambda: `{ x -> expr }` or `{ a, b -> expr }` (multi-param, for fold)
                let mut params = alloc::vec::Vec::new();
                while !self.at_sym("->") {
                    match self.bump() { Some(T::Id(n)) => params.push(n), o => return Err(format!("lambda param, got {:?}", o)) }
                    if self.at_sym(",") { self.bump(); }
                }
                if params.is_empty() { return Err("lambda needs at least one parameter".into()); }
                self.bump(); // consume `->`
                // Body may be statements ending in a tail expression; if it's a single expression
                // keep it as-is, otherwise build a StmtBlock.
                let body = self.parse_lambda_body()?;
                self.eat_sym("}")?;
                Ok(Expr::Lambda(params, Box::new(body)))
            }
            o => Err(format!("unexpected in expression: {:?}", o)),
        }
    }
}

// ---------------- Type checker ----------------

#[derive(Clone, Debug)]
pub struct TypeError(pub String);

impl core::fmt::Display for TypeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "type error: {}", self.0) }
}

struct Checker {
    sigs: BTreeMap<String, (Vec<Ty>, Ty)>,
    bounds: BTreeMap<String, alloc::vec::Vec<String>>,
    enums: BTreeMap<String, (alloc::vec::Vec<(String, Ty)>, alloc::vec::Vec<(String, alloc::vec::Vec<Expr>)>)>,
    data_classes: BTreeMap<String, alloc::vec::Vec<(String, Ty)>>,
    exts: BTreeMap<String, alloc::vec::Vec<(Ty, Ty, String)>>,
    gens: BTreeMap<String, Ty>,
    /// For each sealed base: the set of concrete descendants (direct+transitive subclasses).
    sealed: BTreeMap<String, alloc::vec::Vec<String>>,
    structs: BTreeMap<String, Vec<(String, Ty)>>,
    parents: BTreeMap<String, String>,
    cur_ret: Ty,
    vars: BTreeMap<String, (Ty, bool)>, // (type, mutable?)
    err: Option<String>,
}

impl Checker {
    fn fail(&mut self, msg: String) { if self.err.is_none() { self.err = Some(msg); } }

    /// A numeric type: `i64`, or a generic `T` whose bound is Number/Int/Comparable.
    fn is_numeric(&self, t: &Ty) -> bool {
        match t {
            Ty::Int => true,
            Ty::Param(n) => self.bounds.get(n).map(|bs| bs.iter().any(|b| matches!(b.as_str(), "Number" | "Int"))).unwrap_or(false),
            _ => false,
        }
    }
    /// Comparison-operand compat: equal types, or both numeric (bounded T vs i64 ok).
    fn is_comparable(&self, t: &Ty) -> bool {
        match t {
            Ty::Int | Ty::Str => true,
            Ty::Param(n) => self.bounds.get(n).map(|bs| bs.iter().any(|b| matches!(b.as_str(), "Number" | "Int" | "Comparable"))).unwrap_or(false),
            _ => false,
        }
    }
    fn cmp_compat(&self, a: &Ty, b: &Ty) -> bool {
        a == b || (self.is_comparable(a) && self.is_comparable(b))
    }

    fn assignable(&self, from: &Ty, to: &Ty) -> bool {
        if from == to { return true; }
        // Erased generics: a type parameter is a wildcard — accepts and is accepted by anything.
        if matches!(from, Ty::Param(_)) || matches!(to, Ty::Param(_)) { return true; }
        // Inside a container, a Param element accepts anything: [T] accepts [i64], etc.
        match (from, to) {
            (Ty::List(a), Ty::List(b)) => return self.assignable(a, b),
            (Ty::Fn(a1, r1), Ty::Fn(a2, r2)) => return self.assignable(a1, a2) && self.assignable(r1, r2),
            (Ty::Fn2(a1, b1, r1), Ty::Fn2(a2, b2, r2)) => return self.assignable(a1, a2) && self.assignable(b1, b2) && self.assignable(r1, r2),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) => return self.assignable(k1, k2) && self.assignable(v1, v2),
            _ => {}
        }
        // T is assignable to T? (a non-null value widens to nullable).
        if let Ty::Nullable(inner) = to {
            if &**inner == from || self.assignable(from, inner) { return true; }
        }
        // Subtype widening: a struct is assignable to any ancestor struct in its chain.
        if let (Ty::Struct(a), Ty::Struct(b)) = (from, to) {
            if struct_chain(a, &self.parents).iter().skip(1).any(|x| x == b) { return true; }
        }
        false
    }

    /// Type-check a string method call; returns its result type.
    fn check_string_method(&mut self, mname: &str, args: &[Expr]) -> Ty {
        let want_str1 = |ck: &mut Checker, a: &Expr, m: &str| {
            let t = ck.check_expr(a);
            if t != Ty::Str { ck.fail(format!("`{}` expects a str argument, got `{}`", m, t.show())); }
        };
        match mname {
            "len" | "size" => { if !args.is_empty() { self.fail("`len()` takes no args".into()); } Ty::Int }
            "isEmpty" | "isNotEmpty" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } Ty::Bool }
            "upper" | "lower" | "trim" | "uppercase" | "lowercase" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } Ty::Str }
            "to_int" | "toInt" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } Ty::Int }
            "contains" | "starts_with" | "ends_with" => { if args.len() != 1 { self.fail(format!("`{}` takes 1 arg", mname)); } want_str1(self, &args[0], mname); Ty::Bool }
            "find" => { if args.len() != 1 { self.fail("`find` takes 1 arg".into()); } want_str1(self, &args[0], mname); Ty::Int }
            "replace" => { if args.len() != 2 { self.fail("`replace` takes 2 args".into()); } want_str1(self, &args[0], mname); want_str1(self, &args[1], mname); Ty::Str }
            "split" => { if args.len() != 1 { self.fail("`split` takes 1 arg".into()); } want_str1(self, &args[0], mname); Ty::List(Box::new(Ty::Str)) }
            "substring" => {
                if args.len() != 2 { self.fail("`substring` takes 2 args (start, end)".into()); }
                for a in args { let t = self.check_expr(a); if t != Ty::Int { self.fail(format!("`substring` args must be i64, got `{}`", t.show())); } }
                Ty::Str
            }
            other => { self.fail(format!("unknown string method `{}`", other)); Ty::Int }
        }
    }

    fn check_expr(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::NamedArg(_, inner) => self.check_expr(inner),
            Expr::StmtBlock(st, t) => { self.check_stmts(st); self.check_expr(t) }
            Expr::TryCatch(texpr, evar, handler) => {
                let tt = self.check_expr(texpr);
                let (ok, err) = match &tt { Ty::Result(o, e) => ((**o).clone(), (**e).clone()), _ => { self.fail(format!("`try` needs a Result, got `{}`", tt.show())); (Ty::Int, Ty::Int) } };
                let prev = self.vars.insert(evar.clone(), (err, false));
                let ht = self.check_expr(handler);
                match prev { Some(p) => { self.vars.insert(evar.clone(), p); }, None => { self.vars.remove(evar); } }
                if !self.assignable(&ht, &ok) && !self.assignable(&ok, &ht) { self.fail(format!("`catch` result `{}` vs `try` value `{}`", ht.show(), ok.show())); }
                ok
            }
        Expr::ResultOp(kind, recv, lam) => {
                let rt = self.check_expr(recv);
                let lt = self.check_expr(lam);
                match (&rt, &lt) {
                    (Ty::Result(ok, err), Ty::Fn(a, r)) => {
                        if !self.assignable(a, ok) && !self.assignable(ok, a) { self.fail("Result combinator lambda arg must match the Ok type".into()); }
                        if *kind == 0 { return Ty::Result(r.clone(), err.clone()); }
                        else { return (**r).clone(); }
                    }
                    (Ty::Result(ok, err), other) => { self.fail(format!("Result combinator needs a lambda, got `{}`", other.show())); return Ty::Result(ok.clone(), err.clone()); }
                    (other, _) => { self.fail(format!("Result combinator on non-Result `{}`", other.show())); Ty::Int }
                }
            }
            Expr::Await(inner) => {
                // `await f(args)` — result is the async function's declared return type.
                if let Expr::Call(name, args) = &**inner {
                    for a in args { self.check_expr(a); }
                    if let Some((_, ret)) = self.sigs.get(name).cloned() { return ret; }
                    return Ty::Int;
                }
                self.check_expr(inner)
            }
            Expr::IsType(x, t) => {
                self.check_expr(x);
                match t {
                    Ty::Struct(n) => {
                        if !self.structs.contains_key(n) && !self.enums.contains_key(n) {
                            self.fail(format!("`is` unknown type `{}`", n));
                        }
                    }
                    other => self.fail(format!("`is` expects a class/struct/enum type, got `{}`", other.show())),
                }
                Ty::Bool
            }
            Expr::Int(_) => Ty::Int,
            Expr::Str(_) => Ty::Str,
            Expr::Bool(_) => Ty::Bool,
            Expr::Null => Ty::Nullable(Box::new(Ty::Int)), // `null` has type `T?` for any T; we model as i64?
            Expr::Var(n) => match self.vars.get(n) {
                Some((t, _)) => t.clone(),
                None => { self.fail(format!("unknown variable `{}`", n)); Ty::Int }
            },
            Expr::Neg(x) => { let t = self.check_expr(x); if !self.is_numeric(&t) { self.fail(format!("unary `-` on non-integer `{}`", t.show())); } t }
            Expr::Not(x) => { let t = self.check_expr(x); if t != Ty::Bool { self.fail(format!("unary `!` on non-bool `{}`", t.show())); } Ty::Bool }
            Expr::Bin(op, a, b) => {
                let ta = self.check_expr(a); let tb = self.check_expr(b);
                match op.as_str() {
                    "+" | "-" | "*" | "/" | "%" => {
                        // allow string concatenation with `+`
                        if op == "+" && ta == Ty::Str && tb == Ty::Str { return Ty::Str; }
                        // list concatenation: [T] + [T] -> [T]
                        if op == "+" {
                            if let (Ty::List(a), Ty::List(b)) = (&ta, &tb) {
                                if self.assignable(a, b) || self.assignable(b, a) { return Ty::List(a.clone()); }
                                self.fail(format!("cannot concat `{}` and `{}`", ta.show(), tb.show()));
                            }
                        }
                        if !(self.is_numeric(&ta) && self.is_numeric(&tb)) {
                            self.fail(format!("cannot apply `{}` to `{}` and `{}`", op, ta.show(), tb.show()));
                        }
                        // a bounded numeric T stays T (so `x + x` : T); i64 stays i64
                        if ta == Ty::Int && tb == Ty::Int { Ty::Int } else {
                            match (&ta, &tb) { (Ty::Param(_), _) => ta.clone(), (_, Ty::Param(_)) => tb.clone(), _ => Ty::Int }
                        }
                    }
                    "==" | "!=" | "<" | ">" | "<=" | ">=" => {
                        if !self.cmp_compat(&ta, &tb) {
                            self.fail(format!("cannot compare `{}` with `{}`", ta.show(), tb.show()));
                        }
                        Ty::Bool
                    }
                    "&&" | "||" => {
                        if ta != Ty::Bool || tb != Ty::Bool { self.fail(format!("`{}` needs bool operands", op)); }
                        Ty::Bool
                    }
                    _ => Ty::Void,
                }
            }
            Expr::ListLit(items) => {
                let elem = if let Some(first) = items.first() { self.check_expr(first) } else { Ty::Int };
                for it in items.iter().skip(1) {
                    let t = self.check_expr(it);
                    if !self.assignable(&t, &elem) && !self.assignable(&elem, &t) {
                        self.fail(format!("list elements must share a type: `{}` vs `{}`", elem.show(), t.show()));
                    }
                }
                Ty::List(Box::new(elem))
            }
            Expr::Index(coll, idx) => {
                let ct = self.check_expr(coll);
                let it = self.check_expr(idx);
                match ct {
                    Ty::Map(k, v) => { if !self.assignable(&it, &k) { self.fail(format!("map key `{}` vs `{}`", it.show(), k.show())); } *v }
                    _ => { if it != Ty::Int { self.fail(format!("index must be i64, got `{}`", it.show())); }
                        match ct { Ty::List(elem) => *elem, other => { self.fail(format!("cannot index non-list `{}`", other.show())); Ty::Int } } }
                }
            }
            Expr::Call(name, args) if name == "__pair" => {
                if args.len() != 2 { self.fail("pair literal needs 2 elements".into()); }
                let a = self.check_expr(&args[0]);
                let b = self.check_expr(&args[1]);
                Ty::Pair(Box::new(a), Box::new(b))
            }
            // Cross-domain messaging on the shared EarthVM runtime (send to a domain id; recv blocks
            // until a message arrives). Both are plain i64 at the surface.
            Expr::Call(name, args) if name == "send" => {
                if args.len() != 2 { self.fail("`send(to, v)` takes 2 args".into()); }
                self.check_expr(&args[0]); self.check_expr(&args[1]); Ty::Int
            }
            Expr::Call(name, args) if name == "recv" => {
                if !args.is_empty() { self.fail("`recv()` takes no args".into()); }
                Ty::Int
            }
            Expr::Call(name, args) if name == "len" => {
                if args.len() != 1 { self.fail("`len` takes exactly 1 argument".into()); }
                let t = self.check_expr(&args[0]);
                match t { Ty::List(_) | Ty::Str | Ty::Map(..) => {}, other => self.fail(format!("`len` needs a list, map or string, got `{}`", other.show())) }
                Ty::Int
            }
            Expr::Call(name, args) if name == "print" || name == "println" => {
                if args.len() != 1 { self.fail(format!("`{}` takes 1 arg in expression position", name)); }
                self.check_expr(&args[0]);
                Ty::Void
            }
            Expr::Call(name, args) if name == "mapOf" => {
                if args.len() % 2 != 0 { self.fail("`mapOf` takes an even number of args (k, v, ...)".into()); }
                let mut kt = Ty::Int; let mut vt = Ty::Int;
                for i in 0..args.len() {
                    let t = self.check_expr(&args[i]);
                    if i % 2 == 0 { if i == 0 { kt = t; } else if !self.assignable(&t, &kt) && !self.assignable(&kt, &t) { self.fail("`mapOf` key types differ".into()); } }
                    else { if i == 1 { vt = t; } else if !self.assignable(&t, &vt) && !self.assignable(&vt, &t) { self.fail("`mapOf` value types differ".into()); } }
                }
                Ty::Map(Box::new(kt), Box::new(vt))
            }
            Expr::Call(name, args) => {
                // Data-class positional construction: `Point(1, 2)`.
                if let Some(fields) = self.data_classes.get(name).cloned() {
                    if fields.len() != args.len() { self.fail(format!("`{}` expects {} field(s), got {}", name, fields.len(), args.len())); }
                    for (i, a) in args.iter().enumerate() {
                        let at = self.check_expr(a);
                        if let Some((_, ft)) = fields.get(i) { if !self.assignable(&at, ft) { self.fail(format!("field {} of `{}`: expected `{}`, got `{}`", i + 1, name, ft.show(), at.show())); } }
                    }
                    return Ty::Struct(name.clone());
                }
                // Calling a function-valued variable?  f(arg)
                if let Some((fty, _)) = self.vars.get(name).cloned() {
                    match &fty {
                        Ty::Fn(pty, rty) => {
                            if args.len() != 1 { self.fail(format!("`{}` is a function value; call it with 1 arg", name)); }
                            let at = self.check_expr(&args[0]);
                            if !self.assignable(&at, pty) { self.fail(format!("arg to `{}`: expected `{}`, got `{}`", name, pty.show(), at.show())); }
                            return (**rty).clone();
                        }
                        Ty::Fn2(pa, pb, rty) => {
                            if args.len() != 2 { self.fail(format!("`{}` is a 2-arg function value; call it with 2 args", name)); }
                            for (i, pt) in [pa, pb].iter().enumerate() { let at = self.check_expr(&args[i]); if !self.assignable(&at, pt) { self.fail(format!("arg to `{}` type mismatch", name)); } }
                            return (**rty).clone();
                        }
                        Ty::FnN(ps, rty) => {
                            if args.len() != ps.len() { self.fail(format!("`{}` expects {} arg(s)", name, ps.len())); }
                            for (i, a) in args.iter().enumerate() { let at = self.check_expr(a); if !self.assignable(&at, &ps[i]) { self.fail(format!("arg to `{}` type mismatch", name)); } }
                            return (**rty).clone();
                        }
                        _ => {}
                    }
                }
                let (ps, ret) = match self.sigs.get(name).cloned() {
                    Some(x) => x,
                    // unknown => external (linked module)
                    None => { for a in args { self.check_expr(a); } return Ty::Int; }
                };
                // Generator function: calling it collects yields into a list of i64.
                let is_gen_call = self.gens.contains_key(name);
                if is_gen_call {
                    if ps.len() != args.len() { self.fail(format!("`{}` expects {} args", name, ps.len())); }
                    for (i, a) in args.iter().enumerate() { let at = self.check_expr(a); if let Some(pt) = ps.get(i) { if !self.assignable(&at, pt) { self.fail(format!("arg {} of `{}` mismatch", i+1, name)); } } }
                    return Ty::List(Box::new(Ty::Int));
                }
                if ps.len() != args.len() {
                    self.fail(format!("`{}` expects {} args, got {}", name, ps.len(), args.len()));
                }
                let mut sub: BTreeMap<String, Ty> = BTreeMap::new();
                for (i, a) in args.iter().enumerate() {
                    let at = self.check_expr(a);
                    if let Some(pt) = ps.get(i) {
                        if !self.assignable(&at, pt) {
                            self.fail(format!("arg {} of `{}`: expected `{}`, got `{}`", i + 1, name, pt.show(), at.show()));
                        }
                        unify_param(pt, &at, &mut sub);
                    }
                }
                subst_ty(&ret, &sub)
            }
            Expr::If(cond, a, b) => {
                let ct = self.check_expr(cond);
                if ct != Ty::Bool { self.fail(format!("`if` condition must be bool, got `{}`", ct.show())); }
                let ta = self.check_expr(a);
                let tb = self.check_expr(b);
                if self.assignable(&tb, &ta) { ta }
                else if self.assignable(&ta, &tb) { tb }
                else { self.fail(format!("`if` branches have incompatible types `{}` vs `{}`", ta.show(), tb.show())); ta }
            }
            Expr::Elvis(a, b) => {
                let ta = self.check_expr(a);
                let tb = self.check_expr(b);
                let inner = match &ta { Ty::Nullable(i) => (**i).clone(), other => other.clone() };
                if self.assignable(&tb, &inner) { inner }
                else if self.assignable(&inner, &tb) { tb } // default is T? (chained elvis) -> T?
                else { self.fail(format!("elvis `?:` default `{}` vs value `{}`", tb.show(), inner.show())); inner }
            }
            Expr::SafeMethod(recv, mname, args) => {
                let rt = self.check_expr(recv);
                // receiver may be T? of a str; unwrap one level for the method check
                let base = match &rt { Ty::Nullable(i) => (**i).clone(), other => other.clone() };
                if base != Ty::Str {
                    self.fail(format!("safe-call `?.` method `{}` needs a str receiver, got `{}`", mname, rt.show()));
                }
                // reuse string-method checks by delegating through a synthetic check
                let ret = self.check_string_method(mname, args);
                Ty::Nullable(Box::new(ret))
            }
            Expr::When(subj, arms) => {
                let st = self.check_expr(subj);
                let mut result: Option<Ty> = None;
                // sealed exhaustiveness: gather the tested subtypes, and whether an `else` exists.
                let mut covered: alloc::vec::Vec<String> = alloc::vec::Vec::new();
                let mut has_else = false;
                for (cond, body) in arms {
                    match cond {
                        Some(c) => {
                            if let Expr::IsType(_, Ty::Struct(tn)) = c {
                                // type-test arm: `is Sub`; validate the type name exists.
                                if !self.structs.contains_key(tn) && !self.enums.contains_key(tn) {
                                    self.fail(format!("`is` unknown type `{}`", tn));
                                }
                                covered.push(tn.clone());
                            } else {
                                let ct = self.check_expr(c);
                                if !self.assignable(&ct, &st) && !self.assignable(&st, &ct) {
                                    self.fail(format!("`when` arm value `{}` cannot match subject `{}`", ct.show(), st.show()));
                                }
                            }
                        }
                        None => has_else = true,
                    }
                    let bt = self.check_expr(body);
                    match &result {
                        None => result = Some(bt),
                        Some(rt) => {
                            if self.assignable(&bt, rt) { }
                            else if self.assignable(rt, &bt) { result = Some(bt); }
                            else { self.fail(format!("`when` arms have incompatible types `{}` vs `{}`", rt.show(), bt.show())); }
                        }
                    }
                }
                // Exhaustiveness (when there is no `else`):
                //  - sealed: every descendant must be covered by an `is` arm.
                //  - enum: every variant must be covered by a `Color.VARIANT` arm.
                if !has_else {
                    // Determine whether the subject is an exhaustively-checkable type (sealed or enum).
                    let is_checkable = matches!(&st, Ty::Struct(sn) if self.sealed.contains_key(sn) || self.enums.contains_key(sn));
                    if !is_checkable {
                        self.fail("`when`-expression needs an `else` arm".into());
                    }
                    if let Ty::Struct(sn) = &st {
                        if let Some(desc) = self.sealed.get(sn).cloned() {
                            for d in &desc {
                                if !covered.contains(d) {
                                    self.fail(format!("non-exhaustive `when` on sealed `{}`: missing `is {}` (add it or an `else`)", sn, d));
                                }
                            }
                        }
                        if let Some((_, vs)) = self.enums.get(sn).cloned() {
                            let mut vcovered: alloc::vec::Vec<String> = alloc::vec::Vec::new();
                            for (cond, _) in arms {
                                if let Some(Expr::Field(recv, var)) = cond {
                                    if let Expr::Var(en) = &**recv { if en == sn { vcovered.push(var.clone()); } }
                                }
                            }
                            for (v, _) in vs.iter() {
                                if !vcovered.contains(v) {
                                    self.fail(format!("non-exhaustive `when` on enum `{}`: missing `{}.{}` (add it or an `else`)", sn, sn, v));
                                }
                            }
                        }
                    }
                }
                result.unwrap_or(Ty::Void)
            }
            Expr::WhenCond(arms, els) => {
                let mut result: Option<Ty> = None;
                let mut consider = |ck: &mut Checker, bt: Ty, result: &mut Option<Ty>| {
                    match result {
                        None => *result = Some(bt),
                        Some(rt) => { if ck.assignable(&bt, rt) {} else if ck.assignable(rt, &bt) { *result = Some(bt); } else { ck.fail(format!("`when` arms have incompatible types `{}` vs `{}`", rt.show(), bt.show())); } }
                    }
                };
                for (c, body) in arms {
                    let ct = self.check_expr(c);
                    if ct != Ty::Bool { self.fail(format!("`when {{}}` condition must be bool, got `{}`", ct.show())); }
                    let bt = self.check_expr(body);
                    consider(self, bt, &mut result);
                }
                let et = self.check_expr(els);
                consider(self, et, &mut result);
                result.unwrap_or(Ty::Void)
            }
            Expr::StructLit(name, fields) => {
                let def = match self.structs.get(name).cloned() {
                    Some(d) => d,
                    None => { self.fail(format!("unknown struct `{}`", name)); return Ty::Struct(name.clone()); }
                };
                // every declared field must be provided exactly once, with the right type
                for (fname, fty) in &def {
                    match fields.iter().find(|(n, _)| n == fname) {
                        Some((_, e)) => {
                            let et = self.check_expr(e);
                            if !self.assignable(&et, fty) { self.fail(format!("field `{}` of `{}`: expected `{}`, got `{}`", fname, name, fty.show(), et.show())); }
                        }
                        None => self.fail(format!("missing field `{}` in `{}` literal", fname, name)),
                    }
                }
                for (n, e) in fields { if !def.iter().any(|(d, _)| d == n) { self.fail(format!("unknown field `{}` in `{}`", n, name)); } self.check_expr(e); }
                Ty::Struct(name.clone())
            }
        Expr::Method(recv, mname, args) => {
                // Enum companion-style access: `Color.values()` / `Color.entries` return [Color].
                if (mname == "values" || mname == "entries") && args.is_empty() {
                    if let Expr::Var(n) = &**recv {
                        if self.enums.contains_key(n) { return Ty::List(Box::new(Ty::Struct(n.clone()))); }
                    }
                }
                let rt = self.check_expr(recv);
                // Scope functions: `recv.let { x -> .. }` and `recv.also { x -> .. }`.
                if mname == "let" || mname == "also" {
                    if args.len() != 1 { self.fail(format!("`{}` takes 1 lambda", mname)); }
                    // Bind the lambda parameter to the receiver's type, then check its body.
                    if let Expr::Lambda(params, body) = &args[0] {
                        let mut prevs = alloc::vec::Vec::new();
                        let mutable = mname == "also";
                        for p in params.iter() { prevs.push((p.clone(), self.vars.insert(p.clone(), (rt.clone(), mutable)))); }
                        let bt = self.check_expr(body);
                        for (p, prev) in prevs.into_iter().rev() { match prev { Some(x) => { self.vars.insert(p, x); }, None => { self.vars.remove(&p); } } }
                        return if mname == "let" { bt } else { rt.clone() };
                    }
                    let at = self.check_expr(&args[0]);
                    match &at {
                        Ty::Fn(a, r) => { if !self.assignable(&rt, a) && !self.assignable(a, &rt) { self.fail(format!("`{}` lambda arg must match receiver `{}`", mname, rt.show())); } return if mname == "let" { (**r).clone() } else { rt.clone() }; }
                        other => { self.fail(format!("`{}` needs a lambda, got `{}`", mname, other.show())); return rt.clone(); }
                    }
                }
                // `takeIf` / `takeUnless`: recv.takeIf { p -> .. } -> recv if p(recv) else null.
                if mname == "takeIf" || mname == "takeUnless" {
                    if args.len() != 1 { self.fail(format!("`{}` takes 1 lambda", mname)); }
                    if let Expr::Lambda(params, body) = &args[0] {
                        let mut prevs = alloc::vec::Vec::new();
                        for p in params.iter() { prevs.push((p.clone(), self.vars.insert(p.clone(), (rt.clone(), false)))); }
                        let bt = self.check_expr(body);
                        for (p, prev) in prevs.into_iter().rev() { match prev { Some(x) => { self.vars.insert(p, x); }, None => { self.vars.remove(&p); } } }
                        if bt != Ty::Bool { self.fail(format!("`{}` lambda must return bool", mname)); }
                        return Ty::Nullable(Box::new(rt.clone()));
                    }
                    let at = self.check_expr(&args[0]);
                    if let Ty::Fn(_, r) = &at { if **r != Ty::Bool { self.fail(format!("`{}` lambda must return bool", mname)); } }
                    return Ty::Nullable(Box::new(rt.clone()));
                }
                // List higher-order methods take a lambda argument.
                if let Ty::List(elem) = &rt {
                    let elem = (**elem).clone();
                    match mname.as_str() {
                        "map" | "filter" | "forEach" => {
                            if args.len() != 1 { self.fail(format!("`{}` takes 1 lambda argument", mname)); }
                            // Bind the lambda parameter to the element type so method calls on it
                            // (e.g. `xs.map { s -> s.uppercase() }`) resolve.
                            if let Expr::Lambda(lparams, lbody) = &args[0] {
                                let mut prevs = alloc::vec::Vec::new();
                                for lp in lparams.iter() { prevs.push((lp.clone(), self.vars.insert(lp.clone(), (elem.clone(), false)))); }
                                let bt = self.check_expr(lbody);
                                for (lp, prev) in prevs.into_iter().rev() { match prev { Some(x) => { self.vars.insert(lp, x); }, None => { self.vars.remove(&lp); } } }
                                return match mname.as_str() {
                                    "map" => Ty::List(Box::new(bt)),
                                    "filter" => { if bt != Ty::Bool { self.fail("`filter` lambda must return bool".into()); } Ty::List(Box::new(elem)) }
                                    _ => Ty::Void,
                                };
                            }
                            let at = self.check_expr(&args[0]);
                            match &at {
                                Ty::Fn(a, r) => {
                                    if **a != elem { self.fail(format!("`{}` lambda must take `{}`, got `{}`", mname, elem.show(), a.show())); }
                                    match mname.as_str() {
                                        "map" => return Ty::List(r.clone()),
                                        "filter" => { if **r != Ty::Bool { self.fail(format!("`filter` lambda must return bool, got `{}`", r.show())); } return Ty::List(Box::new(elem)); }
                                        _ => return Ty::Void, // forEach
                                    }
                                }
                                other => { self.fail(format!("`{}` needs a lambda, got `{}`", mname, other.show())); return Ty::Int; }
                            }
                        }
                        "len" | "size" => { if !args.is_empty() { self.fail("`len()` takes no args".into()); } return Ty::Int; }
                        "first" | "last" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } return Ty::Nullable(Box::new(elem)); }
                        "isEmpty" | "is_empty" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } return Ty::Bool; }
                        "isNotEmpty" | "is_not_empty" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } return Ty::Bool; }
                        "any" | "all" => {
                            if args.len() != 1 { self.fail(format!("`{}` takes 1 lambda", mname)); }
                            let at = self.check_expr(&args[0]);
                            match &at {
                                Ty::Fn(a, r) => { if **a != elem { self.fail(format!("`{}` lambda must take `{}`", mname, elem.show())); } if **r != Ty::Bool { self.fail(format!("`{}` lambda must return bool", mname)); } }
                                other => self.fail(format!("`{}` needs a lambda, got `{}`", mname, other.show())),
                            }
                            return Ty::Bool;
                        }
                        "flatMap" => {
                            if args.len() != 1 { self.fail("`flatMap` takes 1 lambda".into()); }
                            let at = self.check_expr(&args[0]);
                            match &at {
                                Ty::Fn(a, r) => { if **a != elem { self.fail(format!("`flatMap` lambda must take `{}`", elem.show())); }
                                    match &**r { Ty::List(inner) => return Ty::List(inner.clone()), other => { self.fail(format!("`flatMap` lambda must return a list, got `{}`", other.show())); return Ty::List(Box::new(elem)); } } }
                                other => { self.fail(format!("`flatMap` needs a lambda, got `{}`", other.show())); return Ty::Int; }
                            }
                        }
                        "distinct" => { if !args.is_empty() { self.fail("`distinct()` takes no args".into()); } return Ty::List(Box::new(elem)); }
                        "indexOf" => { if args.len() != 1 { self.fail("`indexOf(x)` takes 1 arg".into()); } let at = self.check_expr(&args[0]); if !self.assignable(&at, &elem) { self.fail(format!("`indexOf` arg `{}` vs [{}]", at.show(), elem.show())); } return Ty::Int; }
                        "take" | "drop" => { if args.len() != 1 { self.fail(format!("`{}`(n) takes 1 arg", mname)); } let at = self.check_expr(&args[0]); if at != Ty::Int { self.fail(format!("`{}` needs an i64", mname)); } return Ty::List(Box::new(elem)); }
                        "zip" => {
                            if args.len() != 1 { self.fail("`zip(other)` takes 1 list".into()); }
                            let ot = self.check_expr(&args[0]);
                            match ot { Ty::List(other) => return Ty::List(Box::new(Ty::Pair(Box::new(elem.clone()), other))), other => { self.fail(format!("`zip` needs a list, got `{}`", other.show())); return Ty::List(Box::new(elem)); } }
                        }
                        "sortedBy" => {
                            if args.len() != 1 { self.fail("`sortedBy(f)` takes 1 lambda".into()); }
                            let at = self.check_expr(&args[0]);
                            if let Ty::Fn(a, _) = &at { if **a != elem { self.fail(format!("`sortedBy` lambda must take `{}`", elem.show())); } }
                            else { self.fail("`sortedBy` needs a lambda".into()); }
                            return Ty::List(Box::new(elem.clone()));
                        }
                        "sortedByDescending" | "sorted_by_descending" => {
                            if args.len() != 1 { self.fail("`sortedByDescending(f)` takes 1 lambda".into()); }
                            let at = self.check_expr(&args[0]);
                            if let Ty::Fn(a, _) = &at { if **a != elem { self.fail(format!("`sortedByDescending` lambda must take `{}`", elem.show())); } }
                            else { self.fail("`sortedByDescending` needs a lambda".into()); }
                            return Ty::List(Box::new(elem.clone()));
                        }
                        "zipWithNext" | "zip_with_next" => {
                            if !args.is_empty() { self.fail("`zipWithNext()` takes no args".into()); }
                            return Ty::List(Box::new(Ty::Pair(Box::new(elem.clone()), Box::new(elem.clone()))));
                        }
                        "flatten" => {
                            if !args.is_empty() { self.fail("`flatten()` takes no args".into()); }
                            match &elem { Ty::List(inner) => return Ty::List(inner.clone()),
                                other => { self.fail(format!("`flatten` needs a list of lists, got [{}]", other.show())); return Ty::List(Box::new(elem.clone())); } }
                        }
                        "zipWith" => {
                            if args.len() != 2 { self.fail("`zipWith(other, f)` takes 2 args".into()); }
                            let ot = self.check_expr(&args[0]);
                            let ft = self.check_expr(&args[1]);
                            let oth = match ot { Ty::List(o) => o, other => { self.fail(format!("`zipWith` needs a list, got `{}`", other.show())); Box::new(Ty::Int) } };
                            match &ft {
                                Ty::Fn2(a, b, r) => { if !self.assignable(&elem, a) || !self.assignable(&oth, b) { self.fail("`zipWith` lambda arg types mismatch".into()); } return Ty::List(r.clone()); }
                                other => { self.fail(format!("`zipWith` needs a 2-arg lambda, got `{}`", other.show())); return Ty::List(Box::new(Ty::Int)); }
                            }
                        }

                        "groupBy" => {
                            if args.len() != 1 { self.fail("`groupBy` takes 1 lambda".into()); }
                            let at = self.check_expr(&args[0]);
                            match &at {
                                Ty::Fn(a, r) => { if **a != elem { self.fail(format!("`groupBy` lambda must take `{}`", elem.show())); }
                                    return Ty::Map(r.clone(), Box::new(Ty::List(Box::new(elem)))); }
                                other => { self.fail(format!("`groupBy` needs a lambda, got `{}`", other.show())); return Ty::Int; }
                            }
                        }
                        "associateBy" => {
                            if args.len() != 1 { self.fail("`associateBy` takes 1 lambda".into()); }
                            let at = self.check_expr(&args[0]);
                            match &at {
                                Ty::Fn(a, r) => { if **a != elem { self.fail(format!("`associateBy` lambda must take `{}`", elem.show())); }
                                    return Ty::Map(r.clone(), Box::new(elem)); }
                                other => { self.fail(format!("`associateBy` needs a lambda, got `{}`", other.show())); return Ty::Int; }
                            }
                        }
                        "associateWith" => {
                            // Map<T, V> keyed by the element, value = lambda(elem).
                            if args.len() != 1 { self.fail("`associateWith` takes 1 lambda".into()); }
                            let at = self.check_expr(&args[0]);
                            match &at {
                                Ty::Fn(a, r) => { if **a != elem { self.fail(format!("`associateWith` lambda must take `{}`", elem.show())); }
                                    return Ty::Map(Box::new(elem.clone()), r.clone()); }
                                other => { self.fail(format!("`associateWith` needs a lambda, got `{}`", other.show())); return Ty::Int; }
                            }
                        }
                        "associate" => {
                            // Map<K, V> from a lambda(elem) -> (K, V) [a pair].
                            if args.len() != 1 { self.fail("`associate` takes 1 lambda".into()); }
                            let at = self.check_expr(&args[0]);
                            match &at {
                                Ty::Fn(a, r) => { if **a != elem { self.fail(format!("`associate` lambda must take `{}`", elem.show())); }
                                    match &**r { Ty::Pair(k, v) => return Ty::Map(k.clone(), v.clone()), other => { self.fail(format!("`associate` lambda must return a pair, got `{}`", other.show())); return Ty::Int; } } }
                                other => { self.fail(format!("`associate` needs a lambda, got `{}`", other.show())); return Ty::Int; }
                            }
                        }
                        "chunked" => {
                            if args.len() != 1 { self.fail("`chunked(n)` takes 1 arg".into()); }
                            let n = self.check_expr(&args[0]);
                            if n != Ty::Int { self.fail("`chunked` size must be i64".into()); }
                            return Ty::List(Box::new(Ty::List(Box::new(elem.clone()))));
                        }
                        "windowed" => {
                            if args.len() != 1 { self.fail("`windowed(n)` takes 1 arg".into()); }
                            let n = self.check_expr(&args[0]);
                            if n != Ty::Int { self.fail("`windowed` size must be i64".into()); }
                            return Ty::List(Box::new(Ty::List(Box::new(elem.clone()))));
                        }
                        "fold" => {
                            if args.len() != 2 { self.fail("`fold(init, f)` takes 2 args".into()); }
                            let init_t = self.check_expr(&args[0]);
                            let at = self.check_expr(&args[1]);
                            match &at {
                                Ty::Fn2(a, b, r) => {
                                    // f: (Acc, T) -> Acc
                                    if !self.assignable(&init_t, a) { self.fail(format!("`fold` init `{}` vs acc `{}`", init_t.show(), a.show())); }
                                    if **b != elem { self.fail(format!("`fold` lambda 2nd arg must be `{}`, got `{}`", elem.show(), b.show())); }
                                    if !self.assignable(r, &init_t) && !self.assignable(&init_t, r) { self.fail(format!("`fold` result `{}` vs init `{}`", r.show(), init_t.show())); }
                                    return init_t;
                                }
                                other => { self.fail(format!("`fold` needs a 2-arg lambda (acc, x), got `{}`", other.show())); return init_t; }
                            }
                        }
                        "count" => {
                            if args.is_empty() { return Ty::Int; } // count() = len
                            if args.len() != 1 { self.fail("`count(pred)` takes 0 or 1 lambda".into()); }
                            let at = self.check_expr(&args[0]);
                            match &at { Ty::Fn(a, r) => { if **a != elem { self.fail(format!("`count` lambda must take `{}`", elem.show())); } if **r != Ty::Bool { self.fail("`count` lambda must return bool".into()); } } other => { self.fail(format!("`count` needs a lambda, got `{}`", other.show())); } }
                            return Ty::Int;
                        }
                        _ => { self.fail(format!("unknown list method `{}`", mname)); return Ty::Int; }
                    }
                }
                if matches!(rt, Ty::Int | Ty::Bool) && (mname == "toString" || mname == "to_string") {
                    if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); }
                    return Ty::Str;
                }
                // Struct method: `S_m(self, ...)`, including inherited methods (walk the chain).
                if let Ty::Struct(sname) = &rt {
                    // `p.copy()` — an equal copy; keeps the receiver type.
                    if mname == "copy" && self.data_classes.contains_key(sname) {
                        // Named/partial copy: validate each named arg against the field type.
                        let fields = self.data_classes.get(sname).cloned().unwrap_or_default();
                        let mut seen_ok = true;
                        for a in args {
                            match a {
                                Expr::NamedArg(n, v) => {
                                    let ft = fields.iter().find(|(f, _)| f == n).map(|(_, t)| t.clone());
                                    match ft {
                                        Some(ft) => { let at = self.check_expr(v); if !self.assignable(&at, &ft) { self.fail(format!("copy `{}`: expected `{}`, got `{}`", n, ft.show(), at.show())); } }
                                        None => { self.fail(format!("`{}` has no field `{}`", sname, n)); seen_ok = false; }
                                    }
                                }
                                other => { let _ = self.check_expr(other); }
                            }
                        }
                        let _ = seen_ok;
                        return rt.clone();
                    }
                    let mut mangled: Option<String> = None;
                    for t in struct_chain(sname, &self.parents) {
                        let cand = alloc::format!("{}_{}", t, mname);
                        if self.sigs.contains_key(&cand) { mangled = Some(cand); break; }
                    }
                    let mangled = mangled.unwrap_or_else(|| alloc::format!("{}_{}", sname, mname));
                    if let Some((ps, ret)) = self.sigs.get(&mangled).cloned() {
                        // ps[0] is `self`; the call args map to ps[1..].
                        let want = ps.len() - 1;
                        if args.len() != want { self.fail(format!("`.{}` expects {} arg(s)", mname, want)); }
                        for (i, a) in args.iter().enumerate() {
                            let at = self.check_expr(a);
                            if let Some(pt) = ps.get(i + 1) { if !self.assignable(&at, pt) { self.fail(format!("arg {} of `{}`: expected `{}`, got `{}`", i + 1, mname, pt.show(), at.show())); } }
                        }
                        return ret;
                    }
                }
                // Extension function: `recv.name(args)` where `fun Recv.name(...)` exists.
                // Extension for a String receiver: allow when the name isn't a builtin str method.
                if rt == Ty::Str && self.exts.contains_key(mname) && !is_builtin_method(mname) {
                    if let Some((recv_ty, ret_ty, mangled)) = self.exts.get(mname).and_then(|v| pick_ext(v.as_slice(), &rt)) {
                        if self.assignable(&rt, &recv_ty) {
                            if let Some((ps, _)) = self.sigs.get(&mangled).cloned() {
                                let want = ps.len() - 1;
                                if args.len() != want { self.fail(format!("`.{}` expects {} arg(s)", mname, want)); }
                                for (i, a) in args.iter().enumerate() {
                                    let at = self.check_expr(a);
                                    if let Some(pt) = ps.get(i + 1) { if !self.assignable(&at, pt) { self.fail(format!("arg {} of `{}`: expected `{}`, got `{}`", i + 1, mname, pt.show(), at.show())); } }
                                }
                                return ret_ty;
                            }
                        }
                    }
                }
                if rt != Ty::Str {
                    if let Some((recv_ty, ret_ty, mangled)) = self.exts.get(mname).and_then(|v| pick_ext(v.as_slice(), &rt)) {
                        if self.assignable(&rt, &recv_ty) {
                            // arg types from the mangled fn signature: ps[0] is self.
                            if let Some((ps, _)) = self.sigs.get(&mangled).cloned() {
                                let want = ps.len() - 1;
                                if args.len() != want { self.fail(format!("`.{}` expects {} arg(s)", mname, want)); }
                                for (i, a) in args.iter().enumerate() {
                                    let at = self.check_expr(a);
                                    if let Some(pt) = ps.get(i + 1) { if !self.assignable(&at, pt) { self.fail(format!("arg {} of `{}`: expected `{}`, got `{}`", i + 1, mname, pt.show(), at.show())); } }
                                }
                                return ret_ty;
                            }
                        }
                    }
                    // Result methods: isOk() / isErr() / okOr(default) / unwrapOr(default).
                    if let Ty::Result(ok, err) = &rt {
                        match mname.as_str() {
                            "map" => {
                                if args.len() != 1 { self.fail("`map(f)` takes 1 lambda".into()); }
                                let at = self.check_expr(&args[0]);
                                match &at { Ty::Fn(a, r) => { if !self.assignable(a, ok) && !self.assignable(ok, a) { self.fail("Result.map lambda arg must match Ok type".into()); } return Ty::Result(r.clone(), err.clone()); }
                                    other => { self.fail(format!("Result.map needs a lambda, got `{}`", other.show())); return Ty::Result(ok.clone(), err.clone()); } }
                            }
                            "andThen" => {
                                if args.len() != 1 { self.fail("`andThen(f)` takes 1 lambda".into()); }
                                let at = self.check_expr(&args[0]);
                                match &at { Ty::Fn(a, r) => { if !self.assignable(a, ok) && !self.assignable(ok, a) { self.fail("Result.andThen lambda arg must match Ok type".into()); } return (**r).clone(); }
                                    other => { self.fail(format!("Result.andThen needs a lambda, got `{}`", other.show())); return Ty::Result(ok.clone(), err.clone()); } }
                            }
                            "isOk" => { if !args.is_empty() { self.fail("`isOk()` takes no args".into()); } return Ty::Bool; }
                            "isErr" => { if !args.is_empty() { self.fail("`isErr()` takes no args".into()); } return Ty::Bool; }
                            "okOr" | "unwrapOr" | "getOrElse" => {
                                if args.len() != 1 { self.fail(format!("`{}(default)` takes 1 arg", mname)); }
                                let dt = self.check_expr(&args[0]);
                                if !self.assignable(&dt, ok) && !self.assignable(ok, &dt) { self.fail(format!("`{}` default `{}` vs ok `{}`", mname, dt.show(), ok.show())); }
                                return (**ok).clone();
                            }
                            _ => {}
                        }
                    }
                    // Map methods: containsKey(k) / getOrDefault(k, default) / getOrNull(k).
                    if let Ty::Map(k, v) = &rt {
                        match mname.as_str() {
                            // Kotlin: Map.size == Map.entries.size (also `len()` for family consistency).
                            "size" | "len" | "count" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } return Ty::Int; }
                            "isEmpty" | "is_empty" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } return Ty::Bool; }
                            "isNotEmpty" | "is_not_empty" => { if !args.is_empty() { self.fail(format!("`{}()` takes no args", mname)); } return Ty::Bool; }
                            "containsKey" => { if args.len() != 1 { self.fail("`containsKey(k)` takes 1 arg".into()); } let at = self.check_expr(&args[0]); if !self.assignable(&at, k) { self.fail(format!("`containsKey` key `{}` vs `{}`", at.show(), k.show())); } return Ty::Bool; }
                            "getOrDefault" => { if args.len() != 2 { self.fail("`getOrDefault(k, d)` takes 2 args".into()); } let _kt = self.check_expr(&args[0]); let dt = self.check_expr(&args[1]); if !self.assignable(&dt, v) && !self.assignable(v, &dt) { self.fail("`getOrDefault` default type mismatch".into()); } return (**v).clone(); }
                            "getOrNull" => { if args.len() != 1 { self.fail("`getOrNull(k)` takes 1 arg".into()); } self.check_expr(&args[0]); return Ty::Nullable(v.clone()); }
                            _ => {}
                        }
                    }
                    self.fail(format!("method `{}` is only defined on str or list, got `{}`", mname, rt.show()));
                }
                self.check_string_method(mname, args)
            }
            Expr::Interp(parts) => {
                for part in parts {
                    match part {
                        StrPart::Lit(_) => {}
                        StrPart::Name(n) => {
                            match self.vars.get(n).cloned() {
                                Some((t, _)) => { if !matches!(t, Ty::Int | Ty::Bool | Ty::Str) { self.fail(format!("cannot interpolate `{}` of type `{}`", n, t.show())); } }
                                None => self.fail(format!("unknown variable `{}` in string", n)),
                            }
                        }
                        StrPart::Expr(e) => {
                            let t = self.check_expr(e);
                            if !matches!(t, Ty::Int | Ty::Bool | Ty::Str) { self.fail(format!("cannot interpolate a `{}` value", t.show())); }
                        }
                    }
                }
                Ty::Str
            }
            Expr::DispatchMethod(recv, _m, args, cands) => {
                let _rt = self.check_expr(recv);
                // All candidates must agree on signature; use the first.
                let mut ret = Ty::Int;
                if let Some((_, mangled)) = cands.first() {
                    if let Some((ps, r)) = self.sigs.get(mangled).cloned() {
                        ret = r;
                        let want = ps.len() - 1;
                        if args.len() != want { self.fail(format!("method expects {} arg(s), got {}", want, args.len())); }
                        for (i, a) in args.iter().enumerate() { let at = self.check_expr(a); if let Some(pt) = ps.get(i + 1) { if !self.assignable(&at, pt) { self.fail(format!("arg {} type mismatch", i + 1)); } } }
                    }
                }
                ret
            }
            Expr::Field(recv, fname) => {
                // Enum variant literal: `Color.RED` (recv is a bare enum name).
                if let Expr::Var(n) = &**recv {
                    if let Some((_params, vs)) = self.enums.get(n).cloned() {
                        if !vs.iter().any(|(v, _)| v == fname) { self.fail(format!("enum `{}` has no variant `{}`", n, fname)); }
                        return Ty::Struct(n.clone());
                    }
                }
                let rt = self.check_expr(recv);
                // Destructuring component: `__compN` -> the Nth component of the receiver.
                if let Some(idx) = fname.strip_prefix("__comp").and_then(|x| x.parse::<usize>().ok()) {
                    return match &rt {
                        Ty::Pair(a, b) => if idx == 0 { *a.clone() } else { *b.clone() },
                        Ty::List(t) => *t.clone(),
                        Ty::Struct(sn) => {
                            let flds = self.structs.get(sn).cloned().unwrap_or_default();
                            match flds.get(idx) { Some((_, t)) => t.clone(), None => { self.fail(format!("destructuring `{}` has no component {}", sn, idx)); Ty::Int } }
                        }
                        other => { self.fail(format!("cannot destructure `{}`", other.show())); Ty::Int }
                    };
                }
                match rt {
                    Ty::Map(k, v) => match fname.as_str() {
                        "keys" => Ty::List(k),
                        "values" => Ty::List(v),
                        // Kotlin-style properties on a map.
                        "size" | "count" => Ty::Int,
                        "isEmpty" | "isNotEmpty" => Ty::Bool,
                        other => { self.fail(format!("map has no field `{}` (use keys/values/size/isEmpty)", other)); Ty::Int }
                    },
                    Ty::Pair(a, b) => match fname.as_str() {
                        "first" => *a,
                        "second" => *b,
                        other => { self.fail(format!("pair has no field `{}` (use first/second)", other)); Ty::Int }
                    },
                    // Enum instance members: .name (str) / .ordinal (i64) / constructor params.
                    Ty::Struct(sname) if self.enums.contains_key(&sname) => {
                        match fname.as_str() {
                            "name" => Ty::Str,
                            "ordinal" => Ty::Int,
                            other => {
                                let params = self.enums.get(&sname).map(|(p, _)| p.clone()).unwrap_or_default();
                                match params.iter().find(|(n, _)| n == other).map(|(_, t)| t.clone()) {
                                    Some(t) => t,
                                    None => { self.fail(format!("enum `{}` has no property `{}`", sname, other)); Ty::Int }
                                }
                            }
                        }
                    }
                    Ty::Struct(sname) => {
                        if fname == "__type" { Ty::Str } // hidden runtime type tag
                        else { match self.structs.get(&sname).and_then(|fs| fs.iter().find(|(n, _)| n == fname)).cloned() {
                            Some((_, fty)) => fty,
                            None => { self.fail(format!("struct `{}` has no field `{}`", sname, fname)); Ty::Int }
                        } }
                    },
                    // Kotlin-style properties on lists.
                    Ty::List(_) => match fname.as_str() {
                        "size" | "count" => Ty::Int,
                        "isEmpty" | "isNotEmpty" => Ty::Bool,
                        other => { self.fail(format!("list has no field `{}` (use size/isEmpty, or a method)", other)); Ty::Int }
                    },
                    Ty::Str => match fname.as_str() {
                        "length" => Ty::Int,
                        "isEmpty" | "isNotEmpty" => Ty::Bool,
                        other => { self.fail(format!("str has no field `{}`", other)); Ty::Int }
                    },
                    other => { self.fail(format!("field access on non-struct `{}`", other.show())); Ty::Int }
                }
            }
            Expr::EnumLit(ename, _, _, _, _) => Ty::Struct(ename.clone()),
            Expr::ClosureFn(..) => Ty::Fn(Box::new(Ty::Int), Box::new(Ty::Int)),
            Expr::Lambda(params, body) => {
                let mut prevs = alloc::vec::Vec::new();
                for p in params.iter() { prevs.push((p.clone(), self.vars.insert(p.clone(), (Ty::Int, false)))); }
                let bt = self.check_expr(body);
                for (p, prev) in prevs.into_iter().rev() { match prev { Some(x) => { self.vars.insert(p, x); }, None => { self.vars.remove(&p); } } }
                match params.len() {
                    1 => Ty::Fn(Box::new(Ty::Int), Box::new(bt)),
                    2 => Ty::Fn2(Box::new(Ty::Int), Box::new(Ty::Int), Box::new(bt)),
                    n => Ty::FnN(alloc::vec![Ty::Int; n], Box::new(bt)),
                }
            }
            Expr::Ok(x) => { let t = self.check_expr(x); Ty::Result(Box::new(t), Box::new(Ty::Str)) }
            Expr::Err(x) => { let t = self.check_expr(x); Ty::Result(Box::new(Ty::Int), Box::new(t)) }
            Expr::Try(x) => {
                let t = self.check_expr(x);
                match t {
                    Ty::Result(ok, _err) => {
                        if !self.cur_ret.is_result() {
                            self.fail("`?` used in a function whose return type is not a Result".into());
                        }
                        *ok
                    }
                    other => { self.fail(format!("`?` applied to non-Result `{}`", other.show())); Ty::Int }
                }
            }
        }
    }

    fn check_stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts { self.check_stmt(s); if self.err.is_some() { return; } }
    }

    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Val { name, ty, init, mutable } => {
                let it = self.check_expr(init);
                let declared = match ty {
                    Some(t) => {
                        // An empty list literal `[]` is polymorphic: it fits any `[T]` declared type.
                        let empty_list_ok = matches!(init, Expr::ListLit(items) if items.is_empty())
                            && matches!(t, Ty::List(_));
                        // `T?` accepts `null`; otherwise types must match exactly.
                        let ok = empty_list_ok || self.assignable(&it, t)
                            || (matches!(init, Expr::Null) && matches!(t, Ty::Nullable(_)))
                            || (*t == Ty::Nullable(Box::new(it.clone())) && matches!(init, Expr::Null));
                        if !ok { self.fail(format!("cannot assign `{}` to `{}` of type `{}`", it.show(), name, t.show())); }
                        t.clone()
                    }
                    None => it.clone(), // type inference: the binding takes the initializer's type
                };
                self.vars.insert(name.clone(), (declared, *mutable));
            }
            Stmt::Assign(name, e) => {
                let t = self.check_expr(e);
                match self.vars.get(name).cloned() {
                    Some((decl, true)) if self.assignable(&t, &decl) => {}
                    Some((decl, true)) => self.fail(format!("cannot assign `{}` to `var {}` of type `{}`", t.show(), name, decl.show())),
                    Some((_, false)) => self.fail(format!("cannot reassign `{}`: it is a `val` (immutable); declare it `var` to allow reassignment", name)),
                    None => self.fail(format!("assignment to unknown variable `{}`", name)),
                }
            }
            Stmt::IndexSet(name, idx, val) => {
                let it = self.check_expr(idx);
                if it != Ty::Int { self.fail(format!("index must be i64, got `{}`", it.show())); }
                let vt = self.check_expr(val);
                match self.vars.get(name).cloned() {
                    Some((Ty::List(elem), true)) => {
                        if !self.assignable(&vt, &elem) {
                            self.fail(format!("cannot store `{}` into [{}] element", vt.show(), elem.show()));
                        }
                    }
                    Some((Ty::List(_), false)) => self.fail(format!("cannot mutate `{}` list: it is a `val`; declare it `var`", name)),
                    Some((Ty::Map(k, v), mutb)) => {
                        if !mutb { self.fail(format!("cannot mutate `{}` map: it is a `val`; declare it `var`", name)); }
                        if !self.assignable(&it, &k) { self.fail(format!("map key `{}` vs `{}`", it.show(), k.show())); }
                        if !self.assignable(&vt, &v) { self.fail(format!("map value `{}` vs `{}`", vt.show(), v.show())); }
                    }
                    Some((other, _)) => self.fail(format!("cannot index-assign to `{}` of type `{}`", name, other.show())),
                    None => self.fail(format!("assignment to unknown variable `{}`", name)),
                }
            }
            Stmt::FieldSet(name, field, val) => {
                let vt = self.check_expr(val);
                match self.vars.get(name).cloned() {
                    Some((Ty::Struct(sname), true)) => {
                        match self.structs.get(&sname).and_then(|fs| fs.iter().find(|(n, _)| n == field)).cloned() {
                            Some((_, fty)) => if !self.assignable(&vt, &fty) { self.fail(format!("field `{}` of `{}`: expected `{}`, got `{}`", field, sname, fty.show(), vt.show())); },
                            None => self.fail(format!("struct `{}` has no field `{}`", sname, field)),
                        }
                    }
                    Some((Ty::Struct(_), false)) => self.fail(format!("cannot mutate `{}`: it is a `val`; declare it `var`", name)),
                    Some((other, _)) => self.fail(format!("field-assign on non-struct `{}`", other.show())),
                    None => self.fail(format!("assignment to unknown variable `{}`", name)),
                }
            }
            Stmt::Return(e) => {
                let t = self.check_expr(e);
                if !self.assignable(&t, &self.cur_ret) {
                    self.fail(format!("return type `{}` does not match declared `{}`", t.show(), self.cur_ret.show()));
                }
            }
            Stmt::Print(e) => { self.check_expr(e); }
            Stmt::ExprStmt(e) => { self.check_expr(e); }
            Stmt::Block(stmts) => { self.check_stmts(stmts); }
            Stmt::Yield(e) => { self.check_expr(e); }
            Stmt::Break | Stmt::Continue => {}
            Stmt::If { cond, then, els } => {
                let ct = self.check_expr(cond);
                if ct != Ty::Bool { self.fail(format!("`if` condition must be bool, got `{}`", ct.show())); }
                // null narrowing: `if x != null { ... }` narrows x from T? to T inside `then`.
                let mut narrowed: Vec<(String, Option<(Ty, bool)>)> = Vec::new();
                if let Expr::Bin(op, a, b) = cond {
                    if op == "!=" {
                        let var = match (&**a, &**b) {
                            (Expr::Var(v), Expr::Null) | (Expr::Null, Expr::Var(v)) => Some(v.clone()),
                            _ => None,
                        };
                        if let Some(v) = var {
                            if let Some((Ty::Nullable(inner), mutbl)) = self.vars.get(&v).cloned() {
                                narrowed.push((v.clone(), Some((*inner.clone(), mutbl))));
                                self.vars.insert(v, (*inner, mutbl));
                            }
                        }
                    }
                }
                self.check_stmts(then);
                // restore narrowing before checking else
                for (v, orig) in narrowed.drain(..).rev() { if let Some(t) = orig { self.vars.insert(v, t); } }
                self.check_stmts(els);
            }
            Stmt::While { cond, body } => {
                let ct = self.check_expr(cond);
                if ct != Ty::Bool { self.fail(format!("`while` condition must be bool, got `{}`", ct.show())); }
                self.check_stmts(body);
            }
            Stmt::Repeat { count, body } => {
                let ct = self.check_expr(count);
                if ct != Ty::Int { self.fail(format!("`repeat` count must be i64, got `{}`", ct.show())); }
                let prev = self.vars.insert("it".to_string(), (Ty::Int, false));
                self.check_stmts(body);
                match prev { Some(p) => { self.vars.insert("it".to_string(), p); }, None => { self.vars.remove("it"); } }
            }
            Stmt::ForIn { var, list, body } => {
                let lt = self.check_expr(list);
                let elem = match lt {
                    Ty::List(e) => *e,
                    other => { self.fail(format!("`for ... in` needs a list, got `{}`", other.show())); Ty::Int }
                };
                let prev = self.vars.insert(var.clone(), (elem, false));
                self.check_stmts(body);
                // restore any prior binding of the same name
                match prev { Some(p) => { self.vars.insert(var.clone(), p); }, None => { self.vars.remove(var); } }
            }
            Stmt::Repeat { count, body } => {
                let ct = self.check_expr(count);
                if ct != Ty::Int { self.fail(format!("`repeat` count must be i64, got `{}`", ct.show())); }
                let prev = self.vars.insert("it".to_string(), (Ty::Int, false));
                self.check_stmts(body);
                match prev { Some(p) => { self.vars.insert("it".to_string(), p); }, None => { self.vars.remove("it"); } }
            }
            Stmt::ForRange { var, lo, hi, step, body, .. } => {
                for (e, w) in [(lo, "start"), (hi, "end")] {
                    let t = self.check_expr(e);
                    if t != Ty::Int { self.fail(format!("`for {}..{}` bounds must be i64, got `{}` in {}", var, var, t.show(), w)); }
                }
                if let Some(e) = step { let t = self.check_expr(e); if t != Ty::Int { self.fail(format!("`step` must be i64, got `{}`", t.show())); } }
                let prev = self.vars.insert(var.clone(), (Ty::Int, false));
                self.check_stmts(body);
                match prev { Some(p) => { self.vars.insert(var.clone(), p); }, None => { self.vars.remove(var); } }
            }
        }
    }
}


/// Split each struct's `: A, B, ...` bases into a single parent (a struct) + interface set.
/// Returns parent map (child -> parent). Errors on multiple parents.
fn classify_parents(struct_defs: &[StructDef], iface_names: &BTreeMap<String, ()>) -> Result<BTreeMap<String, String>, String> {
    let struct_names: BTreeMap<String, ()> = struct_defs.iter().map(|s| (s.name.clone(), ())).collect();
    let mut parents: BTreeMap<String, String> = BTreeMap::new();
    for sd in struct_defs {
        for b in &sd.implements {
            if struct_names.contains_key(b) {
                if parents.insert(sd.name.clone(), b.clone()).is_some() {
                    return Err(format!("struct `{}` cannot extend more than one parent", sd.name));
                }
            } else if !iface_names.contains_key(b) {
                return Err(format!("struct `{}` references unknown type `{}`", sd.name, b));
            }
        }
    }
    Ok(parents)
}

/// Ancestor chain of `name`, nearest first: [name, parent, grandparent, ...].
fn struct_chain(name: &str, parents: &BTreeMap<String, String>) -> alloc::vec::Vec<String> {
    let mut v = alloc::vec::Vec::new();
    let mut cur = Some(name.to_string());
    while let Some(c) = cur {
        v.push(c.clone());
        cur = parents.get(&c).cloned();
    }
    v
}

/// Effective fields of each struct: inherited parent fields first, then its own.
/// Errors on duplicate fields across the chain and on inheritance cycles.
fn effective_fields(struct_defs: &[StructDef], parents: &BTreeMap<String, String>) -> Result<BTreeMap<String, alloc::vec::Vec<(String, Ty)>>, String> {
    fn own(sd: &[StructDef], n: &str) -> alloc::vec::Vec<(String, Ty)> {
        sd.iter().find(|s| s.name == n).map(|s| s.fields.clone()).unwrap_or_default()
    }
    let mut out = BTreeMap::new();
    for sd in struct_defs {
        let chain = struct_chain(&sd.name, parents);
        // cycle guard: a chain longer than the number of structs must repeat a name.
        if chain.len() > struct_defs.len() + 1 { return Err(format!("inheritance cycle involving `{}`", sd.name)); }
        let mut fields: alloc::vec::Vec<(String, Ty)> = alloc::vec::Vec::new();
        for n in chain.iter().rev() {
            for (fname, fty) in own(struct_defs, n) {
                if fields.iter().any(|(x, _)| x == &fname) {
                    return Err(format!("struct `{}` redeclares inherited field `{}`", sd.name, fname));
                }
                fields.push((fname, fty));
            }
        }
        out.insert(sd.name.clone(), fields);
    }
    Ok(out)
}

/// For each struct, the methods it exposes (own or inherited), mapped to the mangled function
/// that applies. Result: method short-name -> [(struct_name, mangled_fn)] (one per struct).
fn resolve_method_map(struct_defs: &[StructDef], parents: &BTreeMap<String, String>, funcs: &[Func]) -> BTreeMap<String, alloc::vec::Vec<(String, String)>> {
    // own methods per struct
    let mut own: BTreeMap<String, alloc::vec::Vec<(String, String)>> = BTreeMap::new();
    for f in funcs {
        if let Some((first, Ty::Struct(sname))) = f.params.first() {
            if first == "self" {
                if let Some((_, short)) = f.name.split_once('_') {
                    own.entry(sname.clone()).or_default().push((short.to_string(), f.name.clone()));
                }
            }
        }
    }
    let _ = struct_defs;
    let mut out: BTreeMap<String, alloc::vec::Vec<(String, String)>> = BTreeMap::new();
    for sd in struct_defs {
        let chain = struct_chain(&sd.name, parents);
        let mut seen: alloc::vec::Vec<String> = alloc::vec::Vec::new();
        for t in chain.iter() {
            if let Some(ms) = own.get(t) {
                for (m, mangled) in ms {
                    if !seen.contains(m) { seen.push(m.clone()); out.entry(m.clone()).or_default().push((sd.name.clone(), mangled.clone())); }
                }
            }
        }
    }
    out
}


/// Unify a declared param type (possibly containing `Ty::Param`) against an actual argument
/// type, recording inferred bindings into `sub`.
fn unify_param(decl: &Ty, actual: &Ty, sub: &mut BTreeMap<String, Ty>) {
    match (decl, actual) {
        (Ty::Param(name), a) => { if !matches!(a, Ty::Param(_)) { sub.entry(name.clone()).or_insert(a.clone()); } }
        (Ty::List(d), Ty::List(a)) => unify_param(d, a, sub),
        (Ty::Nullable(d), Ty::Nullable(a)) => unify_param(d, a, sub),
        (Ty::Nullable(d), a) => unify_param(d, a, sub),
        (Ty::Fn(d1, d2), Ty::Fn(a1, a2)) => { unify_param(d1, a1, sub); unify_param(d2, a2, sub); }
        (Ty::Fn2(d1, d2, d3), Ty::Fn2(a1, a2, a3)) => { unify_param(d1, a1, sub); unify_param(d2, a2, sub); unify_param(d3, a3, sub); }
        _ => {}
    }
}

/// Substitute inferred type bindings into a type (recursively).
fn subst_ty(t: &Ty, sub: &BTreeMap<String, Ty>) -> Ty {
    match t {
        Ty::Param(n) => sub.get(n).cloned().unwrap_or_else(|| t.clone()),
        Ty::List(x) => Ty::List(Box::new(subst_ty(x, sub))),
        Ty::Nullable(x) => Ty::Nullable(Box::new(subst_ty(x, sub))),
        Ty::Result(a, b) => Ty::Result(Box::new(subst_ty(a, sub)), Box::new(subst_ty(b, sub))),
        Ty::Fn(a, b) => Ty::Fn(Box::new(subst_ty(a, sub)), Box::new(subst_ty(b, sub))),
        Ty::Fn2(a, b, r) => Ty::Fn2(Box::new(subst_ty(a, sub)), Box::new(subst_ty(b, sub)), Box::new(subst_ty(r, sub))),
        Ty::Pair(a, b) => Ty::Pair(Box::new(subst_ty(a, sub)), Box::new(subst_ty(b, sub))),
        Ty::Map(k, v) => Ty::Map(Box::new(subst_ty(k, sub)), Box::new(subst_ty(v, sub))),
        _ => t.clone(),
    }
}


/// `data` toString(): build a string `Point(x=1, y=2)` via interpolation.
fn data_to_string(name: &str, fields: &[(String, Ty)]) -> Func {
    // Build parts: "Name(", then for each field `f=`, the field value, then ", " between.
    let mut parts: alloc::vec::Vec<StrPart> = alloc::vec::Vec::new();
    parts.push(StrPart::Lit(alloc::format!("{}(", name)));
    for (i, (f, _)) in fields.iter().enumerate() {
        if i > 0 { parts.push(StrPart::Lit(", ".to_string())); }
        parts.push(StrPart::Lit(alloc::format!("{}=", f)));
        parts.push(StrPart::Expr(Box::new(Expr::Field(Box::new(Expr::Var("self".to_string())), f.clone()))));
    }
    parts.push(StrPart::Lit(")".to_string()));
    Func {
        name: alloc::format!("{}_toString", name),
        params: alloc::vec![("self".to_string(), Ty::Struct(name.to_string()))],
        ret: Ty::Str,
        body: alloc::vec![Stmt::Return(Expr::Interp(parts))],
        bounds: BTreeMap::new(),
        is_gen: false,
        is_async: false,
        defaults: Vec::new(),
        ext_recv: None,
    }
}

/// `data` copy(): `copy(x = ..., y = ...)` with every field defaulting to `self.field`.
/// Modelled as a method taking all fields positionally plus a `__copy` marker; callers use
/// `.copy()` / `.copy(f = v)` handled at the call site (see checker/lowering).
fn data_copy(name: &str, fields: &[(String, Ty)]) -> Func {
    // copy(<all fields in order>) -> Name { f1: arg1, ... }
    let mut params: alloc::vec::Vec<(String, Ty)> = alloc::vec![("self".to_string(), Ty::Struct(name.to_string()))];
    for (f, t) in fields { params.push((f.clone(), t.clone())); }
    let mut lit_fields: alloc::vec::Vec<(String, Expr)> = alloc::vec::Vec::new();
    for (f, _) in fields { lit_fields.push((f.clone(), Expr::Var(f.clone()))); }
    Func {
        name: alloc::format!("{}_copy", name),
        params,
        ret: Ty::Struct(name.to_string()),
        body: alloc::vec![Stmt::Return(Expr::StructLit(name.to_string(), lit_fields))],
        bounds: BTreeMap::new(),
        is_gen: false,
        is_async: false,
        defaults: Vec::new(),
        ext_recv: None,
    }
}



/// Set of names that resolve to builtin/struct methods and must take priority over extensions.
fn is_builtin_method(name: &str) -> bool {
    matches!(name,
        "len" | "first" | "last"
        | "isEmpty" | "is_empty" | "count" | "map" | "filter" | "forEach"
        | "upper" | "lower" | "trim" | "uppercase" | "lowercase" | "find" | "replace"
        | "split" | "starts_with" | "ends_with" | "substring" | "to_int" | "toString" | "to_string"
        | "size" | "zip" | "zipWithNext" | "zip_with_next" | "isNotEmpty" | "is_not_empty"
        | "distinct" | "flatMap" | "groupBy" | "associateBy" | "associateWith" | "associate" | "chunked" | "windowed" | "flatten" | "zipWith" | "indexOf" | "take" | "drop"
        | "sortedBy" | "sortedByDescending" | "sorted_by_descending")
}

/// Extension functions: short-name -> (receiver type, return type, mangled fn name).
fn build_ext_map(funcs: &[Func]) -> BTreeMap<String, alloc::vec::Vec<(Ty, Ty, String)>> {
    let mut m: BTreeMap<String, alloc::vec::Vec<(Ty, Ty, String)>> = BTreeMap::new();
    for f in funcs {
        if let Some(recv_ty) = &f.ext_recv {
            // mangled form: __ext_<tytag>_<short>
            if let Some(rest) = f.name.strip_prefix("__ext_") {
                // drop the leading tytag segment (up to the first '_') to recover the short name
                let short = rest.splitn(2, '_').nth(1).unwrap_or(rest).to_string();
                m.entry(short).or_default().push((recv_ty.clone(), f.ret.clone(), f.name.clone()));
            }
        }
    }
    m
}

/// Pick the extension whose receiver best matches `recv` (exact, else assignable), from a list.
fn pick_ext(list: &[(Ty, Ty, String)], recv: &Ty) -> Option<(Ty, Ty, String)> {
    for (rt, ret, m) in list { if rt == recv { return Some((rt.clone(), ret.clone(), m.clone())); } }
    for (rt, ret, m) in list { if types_compat(recv, rt) { return Some((rt.clone(), ret.clone(), m.clone())); } }
    None
}


/// Object member map: object name -> (val members by name -> (declared type?, init expr)).
fn build_object_map(objects: &[ObjectDef]) -> BTreeMap<String, BTreeMap<String, (Option<Ty>, Expr)>> {
    let mut m = BTreeMap::new();
    for o in objects {
        let mut vals = BTreeMap::new();
        for (n, t, e) in &o.vals { vals.insert(n.clone(), (t.clone(), e.clone())); }
        m.insert(o.name.clone(), vals);
    }
    m
}

/// Rewrite `Config.x` / `Config.m(...)` for object singletons:
/// `Config.val` -> the val's initializer expression (inlined);
/// `Config.method(args)` -> `Call(__obj_Config_method, args)`;
/// `Config.other(...)` with unknown member is left to the checker to error.
fn rewrite_object_expr(e: &mut Expr, objs: &BTreeMap<String, BTreeMap<String, (Option<Ty>, Expr)>>) {
    // Recurse first (bottom-up).
    match e {
        Expr::Bin(_, a, b) => { rewrite_object_expr(a, objs); rewrite_object_expr(b, objs); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) => rewrite_object_expr(a, objs),
        Expr::Elvis(a, b) => { rewrite_object_expr(a, objs); rewrite_object_expr(b, objs); }
        Expr::StmtBlock(st, t) => { rewrite_object_stmts(st, objs); rewrite_object_expr(t, objs); }
        Expr::Call(_, args) => { for a in args { rewrite_object_expr(a, objs); } }
        Expr::Await(a) => rewrite_object_expr(a, objs),
        Expr::ResultOp(_, r, l) => { rewrite_object_expr(r, objs); rewrite_object_expr(l, objs); }
        Expr::TryCatch(t, _, h) => { rewrite_object_expr(t, objs); rewrite_object_expr(h, objs); }
        Expr::ListLit(items) => { for a in items { rewrite_object_expr(a, objs); } }
        Expr::Index(a, b) => { rewrite_object_expr(a, objs); rewrite_object_expr(b, objs); }
        Expr::If(c, a, b) => { rewrite_object_expr(c, objs); rewrite_object_expr(a, objs); rewrite_object_expr(b, objs); }
        Expr::When(subj, arms) => { rewrite_object_expr(subj, objs); for (c, b) in arms { if let Some(c) = c { rewrite_object_expr(c, objs); } rewrite_object_expr(b, objs); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { rewrite_object_expr(c, objs); rewrite_object_expr(b, objs); } rewrite_object_expr(els, objs); }
        Expr::StructLit(_, fields) => { for (_, v) in fields { rewrite_object_expr(v, objs); } }
        Expr::Field(a, _) => rewrite_object_expr(a, objs),
        Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { rewrite_object_expr(a, objs); for x in args { rewrite_object_expr(x, objs); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { rewrite_object_expr(x, objs); } } }
        Expr::Lambda(_, body) => rewrite_object_expr(body, objs),
        Expr::NamedArg(_, inner) => rewrite_object_expr(inner, objs),
        _ => {}
    }
    // Now rewrite object member access at this node.
    let obj_name = match e {
        Expr::Field(recv, _) => match &**recv { Expr::Var(n) if objs.contains_key(n) => Some(n.clone()), _ => None },
        Expr::Method(recv, _, _) => match &**recv { Expr::Var(n) if objs.contains_key(n) => Some(n.clone()), _ => None },
        _ => None,
    };
    if let Some(on) = obj_name {
        let members = objs.get(&on).cloned().unwrap_or_default();
        match e {
            Expr::Field(_, fname) => {
                if let Some((_, init)) = members.get(fname).cloned() {
                    *e = init;
                }
            }
            Expr::Method(_, mname, args) => {
                let mangled = alloc::format!("__obj_{}_{}", on, mname);
                let callargs = args.clone();
                *e = Expr::Call(mangled, callargs);
            }
            _ => {}
        }
    }
}
fn rewrite_object_stmts(stmts: &mut Vec<Stmt>, objs: &BTreeMap<String, BTreeMap<String, (Option<Ty>, Expr)>>) {
    for st in stmts.iter_mut() {
        match st {
            Stmt::Val { init, .. } => rewrite_object_expr(init, objs),
            Stmt::Assign(_, e) | Stmt::FieldSet(_, _, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) => rewrite_object_expr(e, objs),
            Stmt::IndexSet(_, a, b) => { rewrite_object_expr(a, objs); rewrite_object_expr(b, objs); }
            Stmt::If { cond, then, els } => { rewrite_object_expr(cond, objs); rewrite_object_stmts(then, objs); rewrite_object_stmts(els, objs); }
            Stmt::While { cond, body } => { rewrite_object_expr(cond, objs); rewrite_object_stmts(body, objs); }
            Stmt::Repeat { count, body } => { rewrite_object_expr(count, objs); rewrite_object_stmts(body, objs); }
            Stmt::ForIn { list, body, .. } => { rewrite_object_expr(list, objs); rewrite_object_stmts(body, objs); }
            Stmt::ForRange { lo, hi, step, body, .. } => { rewrite_object_expr(lo, objs); rewrite_object_expr(hi, objs); if let Some(s) = step { rewrite_object_expr(s, objs); } rewrite_object_stmts(body, objs); }
            Stmt::Block(b) => rewrite_object_stmts(b, objs),
            Stmt::Yield(e) => rewrite_object_expr(e, objs),
            Stmt::Break | Stmt::Continue => {}
        }
    }
}

/// Map of function name -> (param names, per-param defaults) for default/named-arg filling.
fn build_defaults(funcs: &[Func]) -> BTreeMap<String, (Vec<String>, Vec<Option<Expr>>)> {
    let mut m = BTreeMap::new();
    for f in funcs {
        // methods (mangled `S_m`) keep their own entry too; harmless.
        let names: Vec<String> = f.params.iter().map(|(n, _)| n.clone()).collect();
        m.insert(f.name.clone(), (names, f.defaults.clone()));
    }
    m
}

/// Normalize a call's arguments to full positional form: reorder named args into their
/// parameter positions and fill any omitted params from their defaults.
fn normalize_call_args(name: &str, args: &[Expr], defs: &BTreeMap<String, (Vec<String>, Vec<Option<Expr>>)>) -> Result<alloc::vec::Vec<Expr>, String> {
    let (names, defaults) = match defs.get(name) {
        Some(x) => x.clone(),
        None => return Ok(args.to_vec()), // unknown/external: leave as-is
    };
    let n = names.len();
    let mut slots: alloc::vec::Vec<Option<Expr>> = alloc::vec![None; n];
    let mut pos = 0usize;
    let mut saw_named = false;
    for a in args {
        match a {
            Expr::NamedArg(nm, v) => {
                saw_named = true;
                match names.iter().position(|x| x == nm) {
                    Some(idx) => {
                        if slots[idx].is_some() { return Err(format!("duplicate argument `{}` in call to `{}`", nm, name)); }
                        slots[idx] = Some((**v).clone());
                    }
                    None => return Err(format!("`{}` has no parameter `{}`", name, nm)),
                }
            }
            other => {
                if saw_named { return Err(format!("positional argument after named argument in call to `{}`", name)); }
                if pos >= n { return Err(format!("too many arguments in call to `{}`", name)); }
                slots[pos] = Some(other.clone());
                pos += 1;
            }
        }
    }
    let mut out = alloc::vec::Vec::with_capacity(n);
    for i in 0..n {
        match slots[i].take() {
            Some(e) => out.push(e),
            None => match defaults.get(i).and_then(|d| d.clone()) {
                Some(d) => out.push(d),
                None => return Err(format!("missing argument `{}` in call to `{}`", names[i], name)),
            },
        }
    }
    Ok(out)
}

/// Rewrite every `Call` so its args are fully positional with defaults filled in.
fn normalize_calls_expr(e: &mut Expr, defs: &BTreeMap<String, (Vec<String>, Vec<Option<Expr>>)>) -> Result<(), String> {
    // recurse first
    match e {
        Expr::Bin(_, a, b) => { normalize_calls_expr(a, defs)?; normalize_calls_expr(b, defs)?; }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) => normalize_calls_expr(a, defs)?,
        Expr::Elvis(a, b) => { normalize_calls_expr(a, defs)?; normalize_calls_expr(b, defs)?; }
        Expr::StmtBlock(st, t) => { normalize_calls_stmts(st, defs)?; normalize_calls_expr(t, defs)?; }
        Expr::ListLit(items) => { for a in items { normalize_calls_expr(a, defs)?; } }
        Expr::Index(a, b) => { normalize_calls_expr(a, defs)?; normalize_calls_expr(b, defs)?; }
        Expr::If(c, a, b) => { normalize_calls_expr(c, defs)?; normalize_calls_expr(a, defs)?; normalize_calls_expr(b, defs)?; }
        Expr::When(subj, arms) => { normalize_calls_expr(subj, defs)?; for (c, b) in arms { if let Some(c) = c { normalize_calls_expr(c, defs)?; } normalize_calls_expr(b, defs)?; } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { normalize_calls_expr(c, defs)?; normalize_calls_expr(b, defs)?; } normalize_calls_expr(els, defs)?; }
        Expr::StructLit(_, fields) => { for (_, v) in fields { normalize_calls_expr(v, defs)?; } }
        Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { normalize_calls_expr(a, defs)?; for x in args { normalize_calls_expr(x, defs)?; } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { normalize_calls_expr(x, defs)?; } } }
        Expr::Lambda(_, body) => normalize_calls_expr(body, defs)?,
        Expr::NamedArg(_, inner) => normalize_calls_expr(inner, defs)?,
        _ => {}
    }
    if let Expr::Call(name, args) = e {
        for a in args.iter_mut() { normalize_calls_expr(a, defs)?; }
        let newargs = normalize_call_args(name, args, defs)?;
        *args = newargs;
    }
    Ok(())
}
fn normalize_calls_stmts(stmts: &mut Vec<Stmt>, defs: &BTreeMap<String, (Vec<String>, Vec<Option<Expr>>)>) -> Result<(), String> {
    for st in stmts.iter_mut() {
        match st {
            Stmt::Val { init, .. } => normalize_calls_expr(init, defs)?,
            Stmt::Assign(_, e) | Stmt::FieldSet(_, _, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) => normalize_calls_expr(e, defs)?,
            Stmt::IndexSet(_, a, b) => { normalize_calls_expr(a, defs)?; normalize_calls_expr(b, defs)?; }
            Stmt::If { cond, then, els } => { normalize_calls_expr(cond, defs)?; normalize_calls_stmts(then, defs)?; normalize_calls_stmts(els, defs)?; }
            Stmt::While { cond, body } => { normalize_calls_expr(cond, defs)?; normalize_calls_stmts(body, defs)?; }
            Stmt::Repeat { count, body } => { normalize_calls_expr(count, defs)?; normalize_calls_stmts(body, defs)?; }
            Stmt::ForIn { list, body, .. } => { normalize_calls_expr(list, defs)?; normalize_calls_stmts(body, defs)?; }
            Stmt::ForRange { lo, hi, step, body, .. } => { normalize_calls_expr(lo, defs)?; normalize_calls_expr(hi, defs)?; if let Some(s) = step { normalize_calls_expr(s, defs)?; } normalize_calls_stmts(body, defs)?; }
            Stmt::Block(b) => normalize_calls_stmts(b, defs)?,
            Stmt::Yield(e) => normalize_calls_expr(e, defs)?,
            Stmt::Break | Stmt::Continue => {}
        }
    }
    Ok(())
}


/// Implicit std source, parsed ahead of every program. Collection/utility functions that CAN
/// be written in Jade live here (industrial-grade: the std is language-level, not VM builtins).
/// Only container primitives (len/index/get/set/append/slice) stay as compiler intrinsics.
/// The `std` module source (type `import std` or the implicit default).
const STD_SRC: &str = r#"
fun [i64].total() -> i64 { return self.fold(0) { acc, x -> acc + x } }
fun [i64].sum() -> i64 { var out = 0
  for x in self { out = out + x }
  return out }
fun [i64].average() -> i64 { val n = self.len()
  if n == 0 { return 0 } else { return self.total() / n } }
fun [i64].product() -> i64 { return self.fold(1) { acc, x -> acc * x } }
fun [i64].has(v: i64) -> bool { for x in self { if x == v { return true } }
  return false }
fun [i64].contains(v: i64) -> bool { return self.has(v) }
fun [i64].sumBy(fn1: (i64) -> i64) -> i64 { return self.fold(0) { acc, x -> acc + fn1(x) } }
fun [i64].anyMatch(pred: (i64) -> bool) -> bool { for x in self { if pred(x) { return true } }
  return false }
fun [str].join(sep: str) -> str { var out = ""
  var first = true
  for x in self { if !first { out = out + sep }
    out = out + x
    first = false }
  return out }
fun [i64].join(sep: str) -> str { var out = ""
  var first = true
  for x in self { if !first { out = out + sep }
    out = out + x.toString()
    first = false }
  return out }
fun [i64].sorted() -> [i64] { var r: [i64] = []
  for x in self { r = r + [x] }
  var n = r.len()
  var i = 1
  while i < n { var j = i
    while j > 0 && r[j-1] > r[j] { val tmp = r[j-1]
      r[j-1] = r[j]
      r[j] = tmp
      j = j - 1 }
    i = i + 1 }
  return r }
fun [i64].reversed() -> [i64] { var r: [i64] = []
  var i = self.len() - 1
  while i >= 0 { r = r + [self[i]]
    i = i - 1 }
  return r }
fun abs(x: i64) -> i64 { if x < 0 { return 0 - x } else { return x } }
fun min(a: i64, b: i64) -> i64 { if a < b { return a } else { return b } }
fun max(a: i64, b: i64) -> i64 { if a > b { return a } else { return b } }
"#;

/// The `math` module (opt-in via `import math`): extra integer math helpers in Jade.
const MATH_SRC: &str = r#"
fun gcd(a: i64, b: i64) -> i64 { var x = abs(a)
  var y = abs(b)
  while y != 0 { val t = y
    y = x % y
    x = t }
  return x }
fun clamp(x: i64, lo: i64, hi: i64) -> i64 { if x < lo { return lo } else { if x > hi { return hi } else { return x } } }
"#;



/// The `collections` module (opt-in via `import collections`): extra higher-order list operators
/// written in Jade on top of the std primitives.
const COLLECTIONS_SRC: &str = r#"
struct Partition { yes: [i64], no: [i64] }
fun [i64].scan(init: i64, f: (i64, i64) -> i64) -> [i64] { var acc = init
  var out: [i64] = []
  for x in self { acc = f(acc, x)
    out = out + [acc] }
  return out }
fun [i64].takeWhile(pred: (i64) -> bool) -> [i64] { var out: [i64] = []
  var go = true
  for x in self { if go { if pred(x) { out = out + [x] } else { go = false } } }
  return out }
fun [i64].dropWhile(pred: (i64) -> bool) -> [i64] { var out: [i64] = []
  var go = true
  for x in self { if go { if !pred(x) { go = false
    out = out + [x] } } else { out = out + [x] } }
  return out }
fun [i64].partition(pred: (i64) -> bool) -> Partition { var yes: [i64] = []
  var no: [i64] = []
  for x in self { if pred(x) { yes = yes + [x] } else { no = no + [x] } }
  return Partition { yes: yes, no: no } }
fun [i64].countBy(pred: (i64) -> bool) -> i64 { var c = 0
  for x in self { if pred(x) { c = c + 1 } }
  return c }
fun [i64].sumOf(g: (i64) -> i64) -> i64 { return self.fold(0) { a, x -> a + g(x) } }
fun [i64].minBy(key: (i64) -> i64) -> i64 { if self.len() == 0 { return 0 }
  var best = self[0]
  var bestk = key(self[0])
  for x in self { val k = key(x)
    if k < bestk { bestk = k
      best = x } }
  return best }
fun [i64].maxBy(key: (i64) -> i64) -> i64 { if self.len() == 0 { return 0 }
  var best = self[0]
  var bestk = key(self[0])
  for x in self { val k = key(x)
    if k > bestk { bestk = k
      best = x } }
  return best }
fun [i64].countIf(pred: (i64) -> bool) -> i64 { return self.countBy(pred) }
fun [i64].sortedDescending() -> [i64] { var r: [i64] = []
  for x in self { r = r + [x] }
  var i = 1
  while i < r.len() { var j = i
    while j > 0 && r[j-1] < r[j] { val t = r[j-1]
      r[j-1] = r[j]
      r[j] = t
      j = j - 1 }
    i = i + 1 }
  return r }
"#;



/// The `strings` module (opt-in via `import strings`): extra string helpers in Jade.
const STRINGS_SRC: &str = r#"
fun String.isBlank() -> bool { return self.trim() == "" }
fun String.capitalize() -> str { if self.len() == 0 { return self } else { return self.substring(0, 1).uppercase() + self.substring(1, self.len()) } }
fun String.repeatTimes(n: i64) -> str { var out = ""
  var i = 0
  while i < n { out = out + self
    i = i + 1 }
  return out }
fun String.padStart(width: i64) -> str { var out = self
  while out.len() < width { out = " " + out }
  return out }
fun String.padEnd(width: i64) -> str { var out = self
  while out.len() < width { out = out + " " }
  return out }
"#;

/// The available std modules (name -> Jade source). `std` is imported implicitly; others must
/// be requested with `import <name>`. This is the language-level standard library: everything a
/// module provides is ordinary Jade source (extension functions / helpers), not VM builtins.
fn std_modules() -> alloc::vec::Vec<(&'static str, &'static str)> {
    alloc::vec![("std", STD_SRC), ("math", MATH_SRC), ("collections", COLLECTIONS_SRC), ("strings", STRINGS_SRC)]
}

/// Validate requested module names against the known modules.
fn validate_imports(imports: &[String]) -> Result<(), String> {
    let known: alloc::vec::Vec<&str> = std_modules().iter().map(|(n, _)| *n).collect();
    for i in imports { if !known.iter().any(|k| k == i) { return Err(format!("unknown module `{}` (available: std)", i)); } }
    Ok(())
}

/// Concatenate the requested module sources plus the always-on `std`.
fn modules_source(imports: &[String]) -> alloc::string::String {
    let mods = std_modules();
    let mut wanted: alloc::vec::Vec<&str> = alloc::vec!["std"];
    for i in imports { if !wanted.iter().any(|w| w == i) { wanted.push(i.as_str()); } }
    let mut out = alloc::string::String::new();
    for (name, src) in &mods { if wanted.iter().any(|w| w == name) { out.push_str(src); out.push('\n'); } }
    out
}



/// Best-effort static type of a receiver expression, using a local env of known variable types.
fn infer_recv_ty(e: &Expr, env: &BTreeMap<String, Ty>, structs: &BTreeMap<String, alloc::vec::Vec<(String, Ty)>>, gens: &BTreeMap<String, Ty>) -> Option<Ty> {
    match e {
        Expr::Int(_) => Some(Ty::Int),
        Expr::Str(_) => Some(Ty::Str),
        Expr::Bool(_) => Some(Ty::Bool),
        Expr::Var(n) => env.get(n).cloned(),
        Expr::ListLit(items) => {
            let et = items.first().and_then(|x| infer_recv_ty(x, env, structs, gens)).unwrap_or(Ty::Int);
            Some(Ty::List(Box::new(et)))
        }
        Expr::Field(recv, f) => {
            if let Some(Ty::Struct(sn)) = infer_recv_ty(recv, env, structs, gens) {
                structs.get(&sn).and_then(|fs| fs.iter().find(|(n, _)| n == f)).map(|(_, t)| t.clone())
            } else { None }
        }
        Expr::Index(recv, _) => match infer_recv_ty(recv, env, structs, gens) {
            Some(Ty::List(t)) => Some(*t),
            Some(Ty::Map(_, v)) => Some(*v),
            _ => None,
        },
        Expr::Method(recv2, m, _) if m == "groupBy" || m == "associateBy" || m == "associateWith" || m == "associate" => {
            let _ = recv2;
            match m.as_str() {
                "groupBy" => Some(Ty::Map(Box::new(Ty::Int), Box::new(Ty::List(Box::new(Ty::Int))))),
                // associate/associateWith produce Map<K,V> with unknown key/value here -> i64.
                _ => Some(Ty::Map(Box::new(Ty::Int), Box::new(Ty::Int))),
            }
        }
        // chunked/windowed return a list of lists, so `.size` on the result is recognized.
        // sortedBy/sortedByDescending return a list of the receiver's element type.
        Expr::Method(recv2, m, _) if m == "sortedBy" || m == "sortedByDescending" || m == "sorted_by_descending" => {
            match infer_recv_ty(recv2, env, structs, gens) {
                Some(Ty::List(t)) => Some(Ty::List(t)),
                _ => Some(Ty::List(Box::new(Ty::Int))),
            }
        }
        Expr::Method(recv2, m, _) if m == "chunked" || m == "windowed" => {
            let et = match infer_recv_ty(recv2, env, structs, gens) {
                Some(Ty::List(t)) => *t,
                _ => Ty::Int,
            };
            Some(Ty::List(Box::new(Ty::List(Box::new(et)))))
        }
        // zipWithNext -> [(T,T)] pairs.
        Expr::Method(recv2, m, _) if m == "zipWithNext" || m == "zip_with_next" => {
            let et = match infer_recv_ty(recv2, env, structs, gens) {
                Some(Ty::List(t)) => *t,
                _ => Ty::Int,
            };
            Some(Ty::List(Box::new(Ty::Pair(Box::new(et.clone()), Box::new(et)))))
        }
        Expr::Bin(op, a, b) if op == "+" => match (infer_recv_ty(a, env, structs, gens), infer_recv_ty(b, env, structs, gens)) {
            (Some(Ty::List(x)), Some(Ty::List(_))) => Some(Ty::List(x)),
            _ => None,
        },
        Expr::Ok(x) => Some(Ty::Result(Box::new(infer_recv_ty(x, env, structs, gens).unwrap_or(Ty::Int)), Box::new(Ty::Str))),
        // Result combinator result chains as a Result (map/andThen can be applied again).
        Expr::ResultOp(..) => Some(Ty::Result(Box::new(Ty::Int), Box::new(Ty::Int))),
        Expr::Err(_) => Some(Ty::Result(Box::new(Ty::Int), Box::new(Ty::Str))),
        Expr::StructLit(n, _) => Some(Ty::Struct(n.clone())),
        Expr::Call(n, _) if structs.contains_key(n) => Some(Ty::Struct(n.clone())),
        // Generator call (mangled `__gen_*`): returns a collected [i64] of its yields.
        Expr::Call(n, _) if gens.contains_key(n) => Some(gens.get(n).cloned().unwrap_or(Ty::Int)),
        Expr::Call(n, args) if n.ends_with("_copy") => args.first().and_then(|a| infer_recv_ty(a, env, structs, gens)),
        // prelude list helpers (mangled `__ext_*`) that return [i64]: infer from the receiver.
        Expr::Call(n, args) if n.starts_with("__ext_") => {
            let rest = &n["__ext_".len()..];
            let short = rest.splitn(2, '_').nth(1).unwrap_or(rest);
            let list_ret = matches!(short, "reversed" | "sorted" | "distinct" | "take" | "drop");
            if list_ret { Some(Ty::List(Box::new(Ty::Int))) }
            // Unknown user extension: if its receiver arg is a list, assume it returns a list of
            // the same element type (covers `[i64].srt() -> [i64]` style helpers).
            else {
                match args.first().and_then(|a| infer_recv_ty(a, env, structs, gens)) {
                    Some(Ty::List(t)) => Some(Ty::List(t)),
                    _ => None,
                }
            }
        }
        Expr::Method(recv2, m, _) if m == "copy" || m == "also" => infer_recv_ty(recv2, env, structs, gens),
        Expr::Method(recv2, m, margs) => {
            if m == "zip" {
                return Some(Ty::List(Box::new(Ty::Pair(Box::new(Ty::Int), Box::new(Ty::Int)))));
            }
            // `.map { p -> body }`: element type = body's type, param p bound to the source element.
            if m == "map" {
                if let Some(Expr::Lambda(params, body)) = margs.first() {
                    let elem = match infer_recv_ty(recv2, env, structs, gens) { Some(Ty::List(t)) => Some(*t), _ => None };
                    let mut inner = env.clone();
                    if let Some(t) = elem.clone() { for p in params.iter() { inner.insert(p.clone(), t.clone()); } }
                    let bt = infer_recv_ty(body, &inner, structs, gens).unwrap_or(Ty::Int);
                    return Some(Ty::List(Box::new(bt)));
                }
            }
            // String / conversion methods have known result types.
            if let Some(Ty::Str) = infer_recv_ty(recv2, env, structs, gens) {
                return match m.as_str() {
                    "uppercase" | "lowercase" | "upper" | "lower" | "trim" | "substring" | "replace" => Some(Ty::Str),
                    "len" | "find" | "to_int" => Some(Ty::Int),
                    "starts_with" | "ends_with" | "contains" => Some(Ty::Bool),
                    "split" => Some(Ty::List(Box::new(Ty::Str))),
                    _ => None,
                };
            }
            if (m == "toString" || m == "to_string") { return Some(Ty::Str); }
            let list_ret = matches!(m.as_str(), "map" | "filter" | "sorted" | "reversed" | "distinct" | "take" | "drop" | "flatMap");
            if list_ret {
                Some(Ty::List(Box::new(Ty::Int)))
            } else if let Some(Ty::List(_t)) = infer_recv_ty(recv2, env, structs, gens) {
                None
            } else { None }
        }
        _ => None,
    }
}

/// Type-aware extension rewrite: `recv.m(args)` -> `Call(__ext_m, recv, args)` ONLY when the
/// receiver's inferred type is assignable to the extension's declared receiver type. This keeps
/// a prelude `[i64].sum` from hijacking a struct's own `sum()`.
fn rewrite_ext_typed_stmts(stmts: &mut Vec<Stmt>, env: &mut BTreeMap<String, Ty>, exts: &BTreeMap<String, alloc::vec::Vec<(Ty, Ty, String)>>, structs: &BTreeMap<String, alloc::vec::Vec<(String, Ty)>>, gens: &BTreeMap<String, Ty>) {
    for st in stmts.iter_mut() { rewrite_ext_typed_stmt(st, env, exts, structs, gens); }
}
fn rewrite_ext_typed_stmt(st: &mut Stmt, env: &mut BTreeMap<String, Ty>, exts: &BTreeMap<String, alloc::vec::Vec<(Ty, Ty, String)>>, structs: &BTreeMap<String, alloc::vec::Vec<(String, Ty)>>, gens: &BTreeMap<String, Ty>) {
    match st {
        Stmt::Val { name, ty, init, .. } => {
            rewrite_ext_typed_expr(init, env, exts, structs, gens);
            let t = ty.clone().or_else(|| infer_recv_ty(init, env, structs, gens));
            if let Some(t) = t { env.insert(name.clone(), t); }
        }
        Stmt::Assign(_, e) | Stmt::FieldSet(_, _, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) => rewrite_ext_typed_expr(e, env, exts, structs, gens),
        Stmt::IndexSet(_, a, b) => { rewrite_ext_typed_expr(a, env, exts, structs, gens); rewrite_ext_typed_expr(b, env, exts, structs, gens); }
        Stmt::If { cond, then, els } => { rewrite_ext_typed_expr(cond, env, exts, structs, gens);
            let mut e2 = env.clone(); rewrite_ext_typed_stmts(then, &mut e2, exts, structs, gens);
            let mut e3 = env.clone(); rewrite_ext_typed_stmts(els, &mut e3, exts, structs, gens); }
        Stmt::While { cond, body } => { rewrite_ext_typed_expr(cond, env, exts, structs, gens); let mut e2 = env.clone(); rewrite_ext_typed_stmts(body, &mut e2, exts, structs, gens); }
        Stmt::Repeat { count, body } => { rewrite_ext_typed_expr(count, env, exts, structs, gens); let mut e2 = env.clone(); rewrite_ext_typed_stmts(body, &mut e2, exts, structs, gens); }
        Stmt::ForIn { var, list, body } => { rewrite_ext_typed_expr(list, env, exts, structs, gens); let mut e2 = env.clone();
            if let Some(Ty::List(t)) = infer_recv_ty(list, env, structs, gens) { e2.insert(var.clone(), *t); }
            rewrite_ext_typed_stmts(body, &mut e2, exts, structs, gens); }
        Stmt::ForRange { lo, hi, step, body, .. } => { rewrite_ext_typed_expr(lo, env, exts, structs, gens); rewrite_ext_typed_expr(hi, env, exts, structs, gens); if let Some(s) = step { rewrite_ext_typed_expr(s, env, exts, structs, gens); } let mut e2 = env.clone(); rewrite_ext_typed_stmts(body, &mut e2, exts, structs, gens); }
        Stmt::Block(b) => rewrite_ext_typed_stmts(b, env, exts, structs, gens),
        Stmt::Yield(e) => rewrite_ext_typed_expr(e, env, exts, structs, gens),
        Stmt::Break | Stmt::Continue => {}
    }
}
fn rewrite_ext_typed_expr(e: &mut Expr, env: &mut BTreeMap<String, Ty>, exts: &BTreeMap<String, alloc::vec::Vec<(Ty, Ty, String)>>, structs: &BTreeMap<String, alloc::vec::Vec<(String, Ty)>>, gens: &BTreeMap<String, Ty>) {
    // Kotlin-style collection properties: rewrite `.size`/`.length`/`.isEmpty`/`.isNotEmpty` on a
    // list/map/str receiver into the equivalent zero-arg method, BEFORE struct-field handling (so a
    // struct field that happens to be named `size` is untouched — the receiver type disambiguates).
    if let Expr::Field(recv, fname) = e {
        let prop_method = match fname.as_str() {
            "size" | "length" | "isEmpty" | "isNotEmpty" => Some(fname.clone()),
            _ => None,
        };
        if let Some(m) = prop_method {
            let rt = infer_recv_ty(recv, env, structs, gens);
            let is_coll = matches!(rt, Some(Ty::List(_)) | Some(Ty::Map(..)) | Some(Ty::Str));
            if is_coll {
                let recv_e = (**recv).clone();
                let mnorm = if m == "length" { "len".to_string() } else { m };
                *e = Expr::Method(Box::new(recv_e), mnorm, Vec::new());
            }
        }
    }
    match e {
        Expr::Method(recv, mname, args) => {
            rewrite_ext_typed_expr(recv, env, exts, structs, gens);
            // For scope functions (let/also), bind the lambda parameter to the receiver's inferred
            // type INSIDE the body so method calls on it (e.g. `xs.let { l -> l.sum() }`) resolve.
            if (mname == "let" || mname == "also") && args.len() == 1 {
                let rt = infer_recv_ty(recv, env, structs, gens);
                if let Some(Expr::Lambda(params, body)) = args.first_mut() {
                    let mut inner = env.clone();
                    if let Some(t) = rt.clone() { for p in params.iter() { inner.insert(p.clone(), t.clone()); } }
                    rewrite_ext_typed_expr(body, &mut inner, exts, structs, gens);
                }
            } else if matches!(mname.as_str(), "map" | "filter" | "forEach") && args.len() == 1 {
                // Bind the lambda param to the list element type for the body rewrite.
                let et = match infer_recv_ty(recv, env, structs, gens) { Some(Ty::List(t)) => Some(*t), _ => None };
                if let Some(Expr::Lambda(params, body)) = args.first_mut() {
                    let mut inner = env.clone();
                    if let Some(t) = et.clone() { for p in params.iter() { inner.insert(p.clone(), t.clone()); } }
                    rewrite_ext_typed_expr(body, &mut inner, exts, structs, gens);
                }
            } else {
                for a in args.iter_mut() { rewrite_ext_typed_expr(a, env, exts, structs, gens); }
            }
            if !is_builtin_method(mname) {
            if let Some(list) = exts.get(mname).cloned() {
                let rt = infer_recv_ty(recv, env, structs, gens);
                if let Some((_recv_ty, _, mangled)) = rt.as_ref().and_then(|t| pick_ext(list.as_slice(), t)) {
                    let recv_e = (**recv).clone();
                    let mut callargs = alloc::vec![recv_e];
                    callargs.extend(args.iter().cloned());
                    *e = Expr::Call(mangled, callargs);
                    return;
                }
            }
            }
        }
        Expr::Bin(_, a, b) => { rewrite_ext_typed_expr(a, env, exts, structs, gens); rewrite_ext_typed_expr(b, env, exts, structs, gens); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) => rewrite_ext_typed_expr(a, env, exts, structs, gens),
        Expr::Elvis(a, b) => { rewrite_ext_typed_expr(a, env, exts, structs, gens); rewrite_ext_typed_expr(b, env, exts, structs, gens); }
        Expr::StmtBlock(st, t) => { rewrite_ext_typed_stmts(st, env, exts, structs, gens); rewrite_ext_typed_expr(t, env, exts, structs, gens); }
        Expr::Call(_, args) => { for a in args { rewrite_ext_typed_expr(a, env, exts, structs, gens); } }
        Expr::Await(a) => rewrite_ext_typed_expr(a, env, exts, structs, gens),
        Expr::ResultOp(_, r, l) => { rewrite_ext_typed_expr(r, env, exts, structs, gens); rewrite_ext_typed_expr(l, env, exts, structs, gens); }
        Expr::TryCatch(t, v, h) => { rewrite_ext_typed_expr(t, env, exts, structs, gens); let mut e2 = env.clone(); e2.insert(v.clone(), Ty::Int); rewrite_ext_typed_expr(h, &mut e2, exts, structs, gens); }
        Expr::ListLit(items) => { for a in items { rewrite_ext_typed_expr(a, env, exts, structs, gens); } }
        Expr::Index(a, b) => { rewrite_ext_typed_expr(a, env, exts, structs, gens); rewrite_ext_typed_expr(b, env, exts, structs, gens); }
        Expr::If(c, a, b) => { rewrite_ext_typed_expr(c, env, exts, structs, gens); rewrite_ext_typed_expr(a, env, exts, structs, gens); rewrite_ext_typed_expr(b, env, exts, structs, gens); }
        Expr::When(subj, arms) => { rewrite_ext_typed_expr(subj, env, exts, structs, gens); for (c, b) in arms { if let Some(c) = c { rewrite_ext_typed_expr(c, env, exts, structs, gens); } rewrite_ext_typed_expr(b, env, exts, structs, gens); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { rewrite_ext_typed_expr(c, env, exts, structs, gens); rewrite_ext_typed_expr(b, env, exts, structs, gens); } rewrite_ext_typed_expr(els, env, exts, structs, gens); }
        Expr::StructLit(_, fields) => { for (_, v) in fields { rewrite_ext_typed_expr(v, env, exts, structs, gens); } }
        Expr::SafeMethod(a, _, args) => { rewrite_ext_typed_expr(a, env, exts, structs, gens); for x in args { rewrite_ext_typed_expr(x, env, exts, structs, gens); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { rewrite_ext_typed_expr(x, env, exts, structs, gens); } } }
        Expr::Lambda(_, body) => rewrite_ext_typed_expr(body, env, exts, structs, gens),
        Expr::NamedArg(_, inner) => rewrite_ext_typed_expr(inner, env, exts, structs, gens),
        _ => {}
    }
}
/// Loose type compatibility: exact, or both lists of compat element, or Int/Param.
fn types_compat(a: &Ty, b: &Ty) -> bool {
    if a == b { return true; }
    match (a, b) {
        (Ty::List(x), Ty::List(y)) => types_compat(x, y),
        (Ty::Param(_), _) | (_, Ty::Param(_)) => true,
        _ => false,
    }
}


/// Type-aware struct-method rewrite. Only rewrites `recv.m(args)` to `Struct_m(recv, ...)` when the
/// receiver's inferred type is a struct whose inheritance chain defines `m`; otherwise leaves the
/// call (so list/str builtins with the same name are not hijacked).
fn rewrite_struct_methods_typed_stmts(stmts: &mut Vec<Stmt>, env: &mut BTreeMap<String, Ty>, own_methods: &BTreeMap<String, alloc::vec::Vec<(String, String)>>, parents: &BTreeMap<String, String>, structs: &BTreeMap<String, alloc::vec::Vec<(String, Ty)>>, gens: &BTreeMap<String, Ty>) {
    for st in stmts.iter_mut() { rewrite_struct_methods_typed_stmt(st, env, own_methods, parents, structs, gens); }
}
fn rewrite_struct_methods_typed_stmt(st: &mut Stmt, env: &mut BTreeMap<String, Ty>, own: &BTreeMap<String, alloc::vec::Vec<(String, String)>>, parents: &BTreeMap<String, String>, structs: &BTreeMap<String, alloc::vec::Vec<(String, Ty)>>, gens: &BTreeMap<String, Ty>) {
    match st {
        Stmt::Val { name, ty, init, .. } => {
            rewrite_struct_methods_typed_expr(init, env, own, parents, structs, gens);
            let t = ty.clone().or_else(|| infer_recv_ty(init, env, structs, gens));
            if let Some(t) = t { env.insert(name.clone(), t); }
        }
        Stmt::Assign(_, e) | Stmt::FieldSet(_, _, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) => rewrite_struct_methods_typed_expr(e, env, own, parents, structs, gens),
        Stmt::IndexSet(_, a, b) => { rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(b, env, own, parents, structs, gens); }
        Stmt::If { cond, then, els } => { rewrite_struct_methods_typed_expr(cond, env, own, parents, structs, gens);
            let mut e2 = env.clone(); rewrite_struct_methods_typed_stmts(then, &mut e2, own, parents, structs, gens);
            let mut e3 = env.clone(); rewrite_struct_methods_typed_stmts(els, &mut e3, own, parents, structs, gens); }
        Stmt::While { cond, body } => { rewrite_struct_methods_typed_expr(cond, env, own, parents, structs, gens); let mut e2 = env.clone(); rewrite_struct_methods_typed_stmts(body, &mut e2, own, parents, structs, gens); }
        Stmt::Repeat { count, body } => { rewrite_struct_methods_typed_expr(count, env, own, parents, structs, gens); let mut e2 = env.clone(); rewrite_struct_methods_typed_stmts(body, &mut e2, own, parents, structs, gens); }
        Stmt::ForIn { var, list, body } => { rewrite_struct_methods_typed_expr(list, env, own, parents, structs, gens); let mut e2 = env.clone();
            if let Some(Ty::List(t)) = infer_recv_ty(list, env, structs, gens) { e2.insert(var.clone(), *t); }
            rewrite_struct_methods_typed_stmts(body, &mut e2, own, parents, structs, gens); }
        Stmt::ForRange { lo, hi, step, body, .. } => { rewrite_struct_methods_typed_expr(lo, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(hi, env, own, parents, structs, gens); if let Some(s) = step { rewrite_struct_methods_typed_expr(s, env, own, parents, structs, gens); } let mut e2 = env.clone(); rewrite_struct_methods_typed_stmts(body, &mut e2, own, parents, structs, gens); }
        Stmt::Block(b) => rewrite_struct_methods_typed_stmts(b, env, own, parents, structs, gens),
        Stmt::Yield(e) => rewrite_struct_methods_typed_expr(e, env, own, parents, structs, gens),
        Stmt::Break | Stmt::Continue => {}
    }
}
fn rewrite_struct_methods_typed_expr(e: &mut Expr, env: &mut BTreeMap<String, Ty>, own: &BTreeMap<String, alloc::vec::Vec<(String, String)>>, parents: &BTreeMap<String, String>, structs: &BTreeMap<String, alloc::vec::Vec<(String, Ty)>>, gens: &BTreeMap<String, Ty>) {
    match e {
        Expr::Method(recv, m, args) => {
            rewrite_struct_methods_typed_expr(recv, env, own, parents, structs, gens);
            for a in args.iter_mut() { rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); }
            // Result combinator: `recv.map{}/andThen{}` when the receiver is a Result.
            if (m == "map" || m == "andThen") && args.len() == 1 {
                if let Some(Ty::Result(_, _)) = infer_recv_ty(recv, env, structs, gens) {
                    let kind = if m == "map" { 0u8 } else { 1u8 };
                    let r = (**recv).clone();
                    let l = args[0].clone();
                    *e = Expr::ResultOp(kind, Box::new(r), Box::new(l));
                    return;
                }
            }
            // Determine if the receiver is a struct that defines m somewhere in its chain.
            let rt = infer_recv_ty(recv, env, structs, gens);
            let mut chosen: Option<String> = None;
            if let Some(Ty::Struct(sn)) = &rt {
                for t in struct_chain(sn, parents) {
                    if let Some(ms) = own.get(&t) {
                        if let Some((_, mangled)) = ms.iter().find(|(mm, _)| mm == m) { chosen = Some(mangled.clone()); break; }
                    }
                }
            }
            if let Some(mangled) = chosen {
                let recv_e = (**recv).clone();
                let mut callargs = alloc::vec![recv_e];
                callargs.extend(args.iter().cloned());
                *e = Expr::Call(mangled, callargs);
            }
        }
        Expr::Bin(_, a, b) => { rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(b, env, own, parents, structs, gens); }
        Expr::Field(recv, fname) => {
            rewrite_struct_methods_typed_expr(recv, env, own, parents, structs, gens);
            if let Some(idx) = fname.strip_prefix("__comp").and_then(|x| x.parse::<usize>().ok()) {
                // Resolve the component to a real field: Pair -> first/second, struct -> field[idx].
                match infer_recv_ty(recv, env, structs, gens) {
                    Some(Ty::Pair(_, _)) => { *fname = if idx == 0 { "first".to_string() } else { "second".to_string() }; }
                    Some(Ty::Struct(sn)) => {
                        let flds: alloc::vec::Vec<String> = struct_chain(&sn, parents).iter().flat_map(|t| structs.get(t).cloned().unwrap_or_default().into_iter().map(|(n, _)| n)).collect();
                        // Use effective field order of the struct itself.
                        let eff = structs.get(&sn).cloned().unwrap_or_default();
                        if let Some((n, _)) = eff.get(idx) { *fname = n.clone(); }
                        let _ = flds;
                    }
                    _ => {}
                }
            }
        }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) => rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens),
        Expr::Elvis(a, b) => { rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(b, env, own, parents, structs, gens); }
        Expr::StmtBlock(st, t) => { rewrite_struct_methods_typed_stmts(st, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(t, env, own, parents, structs, gens); }
        Expr::Call(_, args) => { for a in args { rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); } }
        Expr::Await(a) => rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens),
        Expr::ResultOp(_, r, l) => { rewrite_struct_methods_typed_expr(r, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(l, env, own, parents, structs, gens); }
        Expr::TryCatch(t, v, h) => { rewrite_struct_methods_typed_expr(t, env, own, parents, structs, gens); let mut e2 = env.clone(); e2.insert(v.clone(), Ty::Int); rewrite_struct_methods_typed_expr(h, &mut e2, own, parents, structs, gens); }
        Expr::ListLit(items) => { for a in items { rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); } }
        Expr::Index(a, b) => { rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(b, env, own, parents, structs, gens); }
        Expr::If(c, a, b) => { rewrite_struct_methods_typed_expr(c, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(b, env, own, parents, structs, gens); }
        Expr::When(subj, arms) => { rewrite_struct_methods_typed_expr(subj, env, own, parents, structs, gens); for (c, b) in arms { if let Some(c) = c { rewrite_struct_methods_typed_expr(c, env, own, parents, structs, gens); } rewrite_struct_methods_typed_expr(b, env, own, parents, structs, gens); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { rewrite_struct_methods_typed_expr(c, env, own, parents, structs, gens); rewrite_struct_methods_typed_expr(b, env, own, parents, structs, gens); } rewrite_struct_methods_typed_expr(els, env, own, parents, structs, gens); }
        Expr::StructLit(_, fields) => { for (_, v) in fields { rewrite_struct_methods_typed_expr(v, env, own, parents, structs, gens); } }
        Expr::SafeMethod(a, _, args) => { rewrite_struct_methods_typed_expr(a, env, own, parents, structs, gens); for x in args { rewrite_struct_methods_typed_expr(x, env, own, parents, structs, gens); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { rewrite_struct_methods_typed_expr(x, env, own, parents, structs, gens); } } }
        Expr::Lambda(_, body) => rewrite_struct_methods_typed_expr(body, env, own, parents, structs, gens),
        Expr::NamedArg(_, inner) => rewrite_struct_methods_typed_expr(inner, env, own, parents, structs, gens),
        _ => {}
    }
}

/// Per-struct own methods map: struct name -> [(short, mangled)].
fn own_methods_map(funcs: &[Func]) -> BTreeMap<String, alloc::vec::Vec<(String, String)>> {
    let mut own: BTreeMap<String, alloc::vec::Vec<(String, String)>> = BTreeMap::new();
    for f in funcs {
        if let Some((first, Ty::Struct(sname))) = f.params.first() {
            if first == "self" {
                if let Some((_, short)) = f.name.split_once('_') { own.entry(sname.clone()).or_default().push((short.to_string(), f.name.clone())); }
            }
        }
    }
    own
}



/// A short, stable tag for a receiver type, used to disambiguate extension-function mangled names
/// so same-named extensions on different receivers don't collide.
fn ty_tag(t: &Ty) -> String {
    match t {
        Ty::Int => "i".into(),
        Ty::Bool => "b".into(),
        Ty::Str => "s".into(),
        Ty::List(e) => alloc::format!("l{}", ty_tag(e)),
        Ty::Struct(n) => alloc::format!("r{}", n),
        Ty::Nullable(e) => alloc::format!("o{}", ty_tag(e)),
        Ty::Result(a, b) => alloc::format!("R{}_ {}", ty_tag(a), ty_tag(b)),
        Ty::Map(k, v) => alloc::format!("M{}_{}", ty_tag(k), ty_tag(v)),
        Ty::Pair(a, b) => alloc::format!("P{}_{}", ty_tag(a), ty_tag(b)),
        Ty::Fn(a, b) => alloc::format!("F{}_{}", ty_tag(a), ty_tag(b)),
        Ty::Fn2(a, b, r) => alloc::format!("G{}_{}_{}", ty_tag(a), ty_tag(b), ty_tag(r)),
        Ty::FnN(ps, r) => { let mut s = String::from("N"); for p in ps { s.push_str(&ty_tag(p)); s.push('_'); } s.push_str(&ty_tag(r)); s }
        Ty::Param(n) => alloc::format!("T{}", n),
        Ty::Void => "v".into(),
    }
}


// ---------- Scalar reference capture via boxing ----------
// A `var` scalar assigned inside a lambda must be shared by reference. Since lists are cell-backed
// (captured by reference), we box such a scalar into a 1-element list and rewrite reads/writes:
//   var c = init        ->  var c = [init]
//   c (read)            ->  c[0]
//   c = e               ->  c[0] = e
// Only names that are BOTH a `var` scalar declaration and assigned somewhere inside a lambda are boxed.

fn collect_var_scalar_decls(stmts: &[Stmt], out: &mut alloc::vec::Vec<String>) {
    for s in stmts {
        match s {
            Stmt::Val { name, ty, mutable, init } if *mutable => {
                // scalar = not a list/struct/map by type OR by initializer shape.
                let by_ty_list = matches!(ty, Some(Ty::List(_)) | Some(Ty::Struct(_)) | Some(Ty::Map(..)));
                let by_init = matches!(init, Expr::ListLit(_) | Expr::StructLit(..));
                if !by_ty_list && !by_init { out.push(name.clone()); }
            }
            Stmt::Block(b) => collect_var_scalar_decls(b, out),
            Stmt::If { then, els, .. } => { collect_var_scalar_decls(then, out); collect_var_scalar_decls(els, out); }
            Stmt::While { body, .. } | Stmt::Repeat { body, .. } | Stmt::ForIn { body, .. } | Stmt::ForRange { body, .. } => collect_var_scalar_decls(body, out),
            _ => {}
        }
    }
}
fn collect_assigned_in_lambdas(stmts: &[Stmt], out: &mut alloc::vec::Vec<String>) {
    for s in stmts {
        match s {
            Stmt::Val { init, .. } => collect_assigned_in_lambdas_expr(init, out),
            Stmt::Assign(_, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) | Stmt::Yield(e) | Stmt::FieldSet(_, _, e) => collect_assigned_in_lambdas_expr(e, out),
            Stmt::IndexSet(_, a, b) => { collect_assigned_in_lambdas_expr(a, out); collect_assigned_in_lambdas_expr(b, out); }
            Stmt::Block(b) => collect_assigned_in_lambdas(b, out),
            Stmt::If { cond, then, els } => { collect_assigned_in_lambdas_expr(cond, out); collect_assigned_in_lambdas(then, out); collect_assigned_in_lambdas(els, out); }
            Stmt::While { cond, body } => { collect_assigned_in_lambdas_expr(cond, out); collect_assigned_in_lambdas(body, out); }
            Stmt::Repeat { count, body } => { collect_assigned_in_lambdas_expr(count, out); collect_assigned_in_lambdas(body, out); }
            Stmt::ForIn { list, body, .. } => { collect_assigned_in_lambdas_expr(list, out); collect_assigned_in_lambdas(body, out); }
            Stmt::ForRange { lo, hi, step, body, .. } => { collect_assigned_in_lambdas_expr(lo, out); collect_assigned_in_lambdas_expr(hi, out); if let Some(s) = step { collect_assigned_in_lambdas_expr(s, out); } collect_assigned_in_lambdas(body, out); }
            _ => {}
        }
    }
}
fn collect_assigned_in_lambdas_expr(e: &Expr, out: &mut alloc::vec::Vec<String>) {
    match e {
        Expr::Lambda(_, body) | Expr::StmtBlock(_, body) => {
            // everything assigned inside this lambda body counts
            collect_assigned_names(body, match e { Expr::StmtBlock(st, _) => AttrBody::Stmts(st), _ => AttrBody::Expr(body) }, out);
        }
        Expr::Bin(_, a, b) => { collect_assigned_in_lambdas_expr(a, out); collect_assigned_in_lambdas_expr(b, out); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) | Expr::Await(a) => collect_assigned_in_lambdas_expr(a, out),
        Expr::Elvis(a, b) => { collect_assigned_in_lambdas_expr(a, out); collect_assigned_in_lambdas_expr(b, out); }
        Expr::ResultOp(_, r, l) => { collect_assigned_in_lambdas_expr(r, out); collect_assigned_in_lambdas_expr(l, out); }
        Expr::TryCatch(t, _, h) => { collect_assigned_in_lambdas_expr(t, out); collect_assigned_in_lambdas_expr(h, out); }
        Expr::Call(_, args) => { for a in args { collect_assigned_in_lambdas_expr(a, out); } }
        Expr::ListLit(items) => { for a in items { collect_assigned_in_lambdas_expr(a, out); } }
        Expr::Index(a, b) => { collect_assigned_in_lambdas_expr(a, out); collect_assigned_in_lambdas_expr(b, out); }
        Expr::If(c, a, b) => { collect_assigned_in_lambdas_expr(c, out); collect_assigned_in_lambdas_expr(a, out); collect_assigned_in_lambdas_expr(b, out); }
        Expr::When(subj, arms) => { collect_assigned_in_lambdas_expr(subj, out); for (c, b) in arms { if let Some(c) = c { collect_assigned_in_lambdas_expr(c, out); } collect_assigned_in_lambdas_expr(b, out); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { collect_assigned_in_lambdas_expr(c, out); collect_assigned_in_lambdas_expr(b, out); } collect_assigned_in_lambdas_expr(els, out); }
        Expr::StructLit(_, f) => { for (_, v) in f { collect_assigned_in_lambdas_expr(v, out); } }
        Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { collect_assigned_in_lambdas_expr(a, out); for x in args { collect_assigned_in_lambdas_expr(x, out); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { collect_assigned_in_lambdas_expr(x, out); } } }
        Expr::NamedArg(_, inner) => collect_assigned_in_lambdas_expr(inner, out),
        _ => {}
    }
}
enum AttrBody<'a> { Stmts(&'a alloc::vec::Vec<Stmt>), Expr(&'a Expr) }
fn collect_assigned_names(body: &Expr, _b: AttrBody, out: &mut alloc::vec::Vec<String>) {
    // Walk an expression body collecting `Assign(name)` targets and IndexSet base names.
    fn walk_expr(e: &Expr, out: &mut alloc::vec::Vec<String>) {
        match e {
            Expr::StmtBlock(st, t) => { for s in st { walk_stmt(s, out); } walk_expr(t, out); }
            Expr::Bin(_, a, b) => { walk_expr(a, out); walk_expr(b, out); }
            Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) | Expr::Await(a) => walk_expr(a, out),
            Expr::Elvis(a, b) => { walk_expr(a, out); walk_expr(b, out); }
            Expr::ResultOp(_, r, l) => { walk_expr(r, out); walk_expr(l, out); }
            Expr::TryCatch(t, _, h) => { walk_expr(t, out); walk_expr(h, out); }
            Expr::Call(_, args) => { for a in args { walk_expr(a, out); } }
            Expr::ListLit(items) => { for a in items { walk_expr(a, out); } }
            Expr::Index(a, b) => { walk_expr(a, out); walk_expr(b, out); }
            Expr::If(c, a, b) => { walk_expr(c, out); walk_expr(a, out); walk_expr(b, out); }
            Expr::When(subj, arms) => { walk_expr(subj, out); for (c, b) in arms { if let Some(c) = c { walk_expr(c, out); } walk_expr(b, out); } }
            Expr::WhenCond(arms, els) => { for (c, b) in arms { walk_expr(c, out); walk_expr(b, out); } walk_expr(els, out); }
            Expr::StructLit(_, f) => { for (_, v) in f { walk_expr(v, out); } }
            Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { walk_expr(a, out); for x in args { walk_expr(x, out); } }
            Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { walk_expr(x, out); } } }
            Expr::NamedArg(_, inner) => walk_expr(inner, out),
            Expr::Lambda(_, body) => walk_expr(body, out),
            _ => {}
        }
    }
    fn walk_stmt(s: &Stmt, out: &mut alloc::vec::Vec<String>) {
        match s {
            Stmt::Assign(n, e) => { out.push(n.clone()); walk_expr(e, out); }
            Stmt::Val { init, .. } => walk_expr(init, out),
            Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) | Stmt::Yield(e) | Stmt::FieldSet(_, _, e) => walk_expr(e, out),
            Stmt::IndexSet(n, a, b) => { out.push(n.clone()); walk_expr(a, out); walk_expr(b, out); }
            Stmt::Block(b) => for x in b { walk_stmt(x, out); },
            Stmt::If { cond, then, els } => { walk_expr(cond, out); for x in then { walk_stmt(x, out); } for x in els { walk_stmt(x, out); } }
            Stmt::While { cond, body } => { walk_expr(cond, out); for x in body { walk_stmt(x, out); } }
            Stmt::Repeat { count, body } => { walk_expr(count, out); for x in body { walk_stmt(x, out); } }
            Stmt::ForIn { list, body, .. } => { walk_expr(list, out); for x in body { walk_stmt(x, out); } }
            Stmt::ForRange { lo, hi, step, body, .. } => { walk_expr(lo, out); walk_expr(hi, out); if let Some(s) = step { walk_expr(s, out); } for x in body { walk_stmt(x, out); } }
            _ => {}
        }
    }
    // `body` is the lambda's body expression (which may itself be a StmtBlock).
    walk_expr(body, out);
    let _ = _b;
}


/// Collect names referenced (read via `Var`) anywhere inside a lambda body. Used to box captured
/// `var` scalars so a mutation after the closure is created is observed (reference capture).
fn collect_read_in_lambdas(stmts: &[Stmt], out: &mut alloc::vec::Vec<String>) {
    fn walk_stmts(stmts: &[Stmt], out: &mut alloc::vec::Vec<String>) {
        for s in stmts { walk_stmt(s, out); }
    }
    fn walk_stmt(s: &Stmt, out: &mut alloc::vec::Vec<String>) {
        match s {
            Stmt::Val { init, .. } => walk_expr(init, out),
            Stmt::Assign(_, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) | Stmt::Yield(e) | Stmt::FieldSet(_, _, e) => walk_expr(e, out),
            Stmt::IndexSet(_, a, b) => { walk_expr(a, out); walk_expr(b, out); }
            Stmt::Block(b) => walk_stmts(b, out),
            Stmt::If { cond, then, els } => { walk_expr(cond, out); walk_stmts(then, out); walk_stmts(els, out); }
            Stmt::While { cond, body } => { walk_expr(cond, out); walk_stmts(body, out); }
            Stmt::Repeat { count, body } => { walk_expr(count, out); walk_stmts(body, out); }
            Stmt::ForIn { list, body, .. } => { walk_expr(list, out); walk_stmts(body, out); }
            Stmt::ForRange { lo, hi, step, body, .. } => { walk_expr(lo, out); walk_expr(hi, out); if let Some(x)=step { walk_expr(x, out);} walk_stmts(body, out); }
            _ => {}
        }
    }
    fn walk_expr(e: &Expr, out: &mut alloc::vec::Vec<String>) {
        match e {
            Expr::Var(n) => out.push(n.clone()),
            Expr::Lambda(_, body) => walk_expr(body, out),
            Expr::StmtBlock(st, t) => { walk_stmts(st, out); walk_expr(t, out); }
            Expr::Bin(_, a, b) => { walk_expr(a, out); walk_expr(b, out); }
            Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) | Expr::Await(a) => walk_expr(a, out),
            Expr::Elvis(a, b) => { walk_expr(a, out); walk_expr(b, out); }
            Expr::ResultOp(_, r, l) => { walk_expr(r, out); walk_expr(l, out); }
            Expr::TryCatch(t, _, h) => { walk_expr(t, out); walk_expr(h, out); }
            Expr::Call(_, args) => { for a in args { walk_expr(a, out); } }
            Expr::ListLit(items) => { for a in items { walk_expr(a, out); } }
            Expr::Index(a, b) => { walk_expr(a, out); walk_expr(b, out); }
            Expr::If(c, a, b) => { walk_expr(c, out); walk_expr(a, out); walk_expr(b, out); }
            Expr::When(subj, arms) => { walk_expr(subj, out); for (c, b) in arms { if let Some(c)=c { walk_expr(c, out);} walk_expr(b, out); } }
            Expr::WhenCond(arms, els) => { for (c, b) in arms { walk_expr(c, out); walk_expr(b, out); } walk_expr(els, out); }
            Expr::StructLit(_, f) => { for (_, v) in f { walk_expr(v, out); } }
            Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { walk_expr(a, out); for x in args { walk_expr(x, out); } }
            Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { walk_expr(x, out); } } }
            Expr::NamedArg(_, inner) => walk_expr(inner, out),
            _ => {}
        }
    }
    // Only descend into lambdas.
    for s in stmts { walk_only_lambdas_stmt(s, out); }
    fn walk_only_lambdas_stmt(s: &Stmt, out: &mut alloc::vec::Vec<String>) {
        match s {
            Stmt::Val { init, .. } => walk_only_lambdas_expr(init, out),
            Stmt::Assign(_, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) | Stmt::Yield(e) | Stmt::FieldSet(_, _, e) => walk_only_lambdas_expr(e, out),
            Stmt::IndexSet(_, a, b) => { walk_only_lambdas_expr(a, out); walk_only_lambdas_expr(b, out); }
            Stmt::Block(b) => for x in b { walk_only_lambdas_stmt(x, out); },
            Stmt::If { cond, then, els } => { walk_only_lambdas_expr(cond, out); for x in then { walk_only_lambdas_stmt(x, out); } for x in els { walk_only_lambdas_stmt(x, out); } }
            Stmt::While { cond, body } => { walk_only_lambdas_expr(cond, out); for x in body { walk_only_lambdas_stmt(x, out); } }
            Stmt::Repeat { count, body } => { walk_only_lambdas_expr(count, out); for x in body { walk_only_lambdas_stmt(x, out); } }
            Stmt::ForIn { list, body, .. } => { walk_only_lambdas_expr(list, out); for x in body { walk_only_lambdas_stmt(x, out); } }
            Stmt::ForRange { lo, hi, step, body, .. } => { walk_only_lambdas_expr(lo, out); walk_only_lambdas_expr(hi, out); if let Some(x)=step { walk_only_lambdas_expr(x, out);} for x in body { walk_only_lambdas_stmt(x, out); } }
            _ => {}
        }
    }
    fn walk_only_lambdas_expr(e: &Expr, out: &mut alloc::vec::Vec<String>) {
        match e {
            Expr::Lambda(_, body) => walk_expr(body, out),
            Expr::StmtBlock(st, t) => { for s in st { walk_only_lambdas_stmt(s, out); } walk_only_lambdas_expr(t, out); }
            Expr::Bin(_, a, b) => { walk_only_lambdas_expr(a, out); walk_only_lambdas_expr(b, out); }
            Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) | Expr::Await(a) => walk_only_lambdas_expr(a, out),
            Expr::Elvis(a, b) => { walk_only_lambdas_expr(a, out); walk_only_lambdas_expr(b, out); }
            Expr::ResultOp(_, r, l) => { walk_only_lambdas_expr(r, out); walk_only_lambdas_expr(l, out); }
            Expr::TryCatch(t, _, h) => { walk_only_lambdas_expr(t, out); walk_only_lambdas_expr(h, out); }
            Expr::Call(_, args) => { for a in args { walk_only_lambdas_expr(a, out); } }
            Expr::ListLit(items) => { for a in items { walk_only_lambdas_expr(a, out); } }
            Expr::Index(a, b) => { walk_only_lambdas_expr(a, out); walk_only_lambdas_expr(b, out); }
            Expr::If(c, a, b) => { walk_only_lambdas_expr(c, out); walk_only_lambdas_expr(a, out); walk_only_lambdas_expr(b, out); }
            Expr::When(subj, arms) => { walk_only_lambdas_expr(subj, out); for (c, b) in arms { if let Some(c)=c { walk_only_lambdas_expr(c, out);} walk_only_lambdas_expr(b, out); } }
            Expr::WhenCond(arms, els) => { for (c, b) in arms { walk_only_lambdas_expr(c, out); walk_only_lambdas_expr(b, out); } walk_only_lambdas_expr(els, out); }
            Expr::StructLit(_, f) => { for (_, v) in f { walk_only_lambdas_expr(v, out); } }
            Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { walk_only_lambdas_expr(a, out); for x in args { walk_only_lambdas_expr(x, out); } }
            Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { walk_only_lambdas_expr(x, out); } } }
            Expr::NamedArg(_, inner) => walk_only_lambdas_expr(inner, out),
            _ => {}
        }
    }
}

/// Rewrite reads/writes of `boxed` names to `name[0]`; and box their `var` declarations into lists.
fn box_scalars_stmts(stmts: &mut alloc::vec::Vec<Stmt>, boxed: &alloc::vec::Vec<String>) {
    if boxed.is_empty() { return; }
    for s in stmts.iter_mut() { box_scalars_stmt(s, boxed); }
}
fn box_scalars_stmt(s: &mut Stmt, boxed: &alloc::vec::Vec<String>) {
    match s {
        Stmt::Val { name, mutable, init, .. } => {
            box_scalars_expr(init, boxed);
            if *mutable && boxed.contains(name) {
                // var c = init  -> var c = [init]
                let old = core::mem::replace(init, Expr::Int(0));
                *init = Expr::ListLit(alloc::vec![old]);
            }
        }
        Stmt::Assign(n, e) => {
            box_scalars_expr(e, boxed);
            if boxed.contains(n) {
                let name = n.clone();
                let val = core::mem::replace(e, Expr::Int(0));
                *s = Stmt::IndexSet(name, Expr::Int(0), val);
            }
        }
        Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) | Stmt::Yield(e) | Stmt::FieldSet(_, _, e) => box_scalars_expr(e, boxed),
        Stmt::IndexSet(_, a, b) => { box_scalars_expr(a, boxed); box_scalars_expr(b, boxed); }
        Stmt::Block(b) => box_scalars_stmts(b, boxed),
        Stmt::If { cond, then, els } => { box_scalars_expr(cond, boxed); box_scalars_stmts(then, boxed); box_scalars_stmts(els, boxed); }
        Stmt::While { cond, body } => { box_scalars_expr(cond, boxed); box_scalars_stmts(body, boxed); }
        Stmt::Repeat { count, body } => { box_scalars_expr(count, boxed); box_scalars_stmts(body, boxed); }
        Stmt::ForIn { list, body, .. } => { box_scalars_expr(list, boxed); box_scalars_stmts(body, boxed); }
        Stmt::ForRange { lo, hi, step, body, .. } => { box_scalars_expr(lo, boxed); box_scalars_expr(hi, boxed); if let Some(x) = step { box_scalars_expr(x, boxed); } box_scalars_stmts(body, boxed); }
        _ => {}
    }
}
fn box_scalars_expr(e: &mut Expr, boxed: &alloc::vec::Vec<String>) {
    match e {
        Expr::Var(n) => { if boxed.contains(n) { let nm = n.clone(); *e = Expr::Index(Box::new(Expr::Var(nm)), Box::new(Expr::Int(0))); } }
        Expr::Bin(_, a, b) => { box_scalars_expr(a, boxed); box_scalars_expr(b, boxed); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) | Expr::Await(a) => box_scalars_expr(a, boxed),
        Expr::Elvis(a, b) => { box_scalars_expr(a, boxed); box_scalars_expr(b, boxed); }
        Expr::ResultOp(_, r, l) => { box_scalars_expr(r, boxed); box_scalars_expr(l, boxed); }
        Expr::TryCatch(t, _, h) => { box_scalars_expr(t, boxed); box_scalars_expr(h, boxed); }
        Expr::Call(_, args) => { for a in args { box_scalars_expr(a, boxed); } }
        Expr::ListLit(items) => { for a in items { box_scalars_expr(a, boxed); } }
        Expr::Index(a, b) => { box_scalars_expr(a, boxed); box_scalars_expr(b, boxed); }
        Expr::If(c, a, b) => { box_scalars_expr(c, boxed); box_scalars_expr(a, boxed); box_scalars_expr(b, boxed); }
        Expr::When(subj, arms) => { box_scalars_expr(subj, boxed); for (c, b) in arms { if let Some(c) = c { box_scalars_expr(c, boxed); } box_scalars_expr(b, boxed); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { box_scalars_expr(c, boxed); box_scalars_expr(b, boxed); } box_scalars_expr(els, boxed); }
        Expr::StructLit(_, f) => { for (_, v) in f { box_scalars_expr(v, boxed); } }
        Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { box_scalars_expr(a, boxed); for x in args { box_scalars_expr(x, boxed); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { box_scalars_expr(x, boxed); } } }
        Expr::Lambda(_, body) => box_scalars_expr(body, boxed),
        Expr::StmtBlock(st, t) => { box_scalars_stmts(st, boxed); box_scalars_expr(t, boxed); }
        Expr::NamedArg(_, inner) => box_scalars_expr(inner, boxed),
        _ => {}
    }
}

/// Does a statement list contain a `yield` (directly or nested)? Marks generator functions.
fn stmts_have_yield(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| match s {
        Stmt::Yield(_) => true,
        Stmt::Block(b) => stmts_have_yield(b),
        Stmt::If { then, els, .. } => stmts_have_yield(then) || stmts_have_yield(els),
        Stmt::While { body, .. } | Stmt::Repeat { body, .. } | Stmt::ForIn { body, .. } | Stmt::ForRange { body, .. } => stmts_have_yield(body),
        _ => false,
    })
}

/// Type-check a Jade program. Returns `Err(TypeError)` if any rule is violated.
pub fn check(src: &str) -> Result<(), TypeError> {
    let mut p = P { t: lex(src).map_err(TypeError)?, i: 0, type_params: Vec::new(), type_bounds: BTreeMap::new(), no_is: false, imports: Vec::new(), async_next: false };
    let (mut enum_defs, mut interface_defs, mut struct_defs, mut object_defs, mut funcs) = p.parse_program().map_err(TypeError)?;
    validate_imports(&p.imports).map_err(TypeError)?;
    // Inject the imported modules' source (std is always included).
    {
        let modsrc = modules_source(&p.imports);
        let mut pp = P { t: lex(&modsrc).map_err(TypeError)?, i: 0, type_params: Vec::new(), type_bounds: BTreeMap::new(), no_is: false, imports: Vec::new(), async_next: false };
        let (mut me, mut mi, mut ms, mut mo, mut pfuncs) = pp.parse_program().map_err(TypeError)?;
        let user_names: alloc::vec::Vec<String> = funcs.iter().map(|f| f.name.clone()).collect();
        pfuncs.retain(|f| !user_names.contains(&f.name));
        pfuncs.append(&mut funcs);
        funcs = pfuncs;
        // Merge module top-level types (structs/enums/interfaces/objects) defined by imports.
        let have: alloc::vec::Vec<String> = struct_defs.iter().map(|s| s.name.clone()).collect();
        for sd in ms.drain(..) { if !have.contains(&sd.name) { struct_defs.push(sd); } }
        let he: alloc::vec::Vec<String> = enum_defs.iter().map(|e| e.name.clone()).collect();
        for ed in me.drain(..) { if !he.contains(&ed.name) { enum_defs.push(ed); } }
        let hi: alloc::vec::Vec<String> = interface_defs.iter().map(|i| i.name.clone()).collect();
        for id in mi.drain(..) { if !hi.contains(&id.name) { interface_defs.push(id); } }
        object_defs.append(&mut mo);
    }
    let iface_names: BTreeMap<String, ()> = interface_defs.iter().map(|i| (i.name.clone(), ())).collect();
    let parents = classify_parents(&struct_defs, &iface_names).map_err(TypeError)?;
    let structs = effective_fields(&struct_defs, &parents).map_err(TypeError)?;
    // Interface conformance: every `struct X : I` must expose each method of I
    // (own or inherited from a parent).
    {
        let ifaces: BTreeMap<String, &InterfaceDef> = interface_defs.iter().map(|i| (i.name.clone(), i)).collect();
        let method_map = resolve_method_map(&struct_defs, &parents, &funcs);
        for sd in &struct_defs {
            for iname in &sd.implements {
                let iface = match ifaces.get(iname) { Some(i) => i, None => continue };
                for (m, _args, _ret) in &iface.methods {
                    let have = method_map.get(m).map(|v| v.iter().any(|(s, _)| s == &sd.name)).unwrap_or(false);
                    if !have { return Err(TypeError(format!("struct `{}` does not implement `{}::{}`", sd.name, iname, m))); }
                }
            }
        }
    }
    // Mirror the lowering rewrites so the checker sees the same Call forms: extension calls
    // become `Call(__ext_name, ...)`, then defaults/named args are normalized into positional.
    let mut funcs = funcs;
    {
        let objs = build_object_map(&object_defs);
        if !objs.is_empty() { for f in funcs.iter_mut() { rewrite_object_stmts(&mut f.body, &objs); } }
    }
    let rets: BTreeMap<String, Ty> = funcs.iter().map(|f| (f.name.clone(), if f.is_gen { Ty::List(Box::new(Ty::Int)) } else { f.ret.clone() })).collect();
    let gens_names = rets.clone();
    {
        let exts = build_ext_map(&funcs);
        if !exts.is_empty() {
            let efields = effective_fields(&struct_defs, &parents).map_err(TypeError)?;
            for f in funcs.iter_mut() {
                let mut env: BTreeMap<String, Ty> = f.params.iter().map(|(n, t)| (n.clone(), t.clone())).collect();
                rewrite_ext_typed_stmts(&mut f.body, &mut env, &exts, &efields, &gens_names);
            }
        }
    }
    let defs = build_defaults(&funcs);
    for f in funcs.iter_mut() {
        normalize_calls_stmts(&mut f.body, &defs).map_err(TypeError)?;
    }
    let mut sigs = BTreeMap::new();
    for f in &funcs {
        if sigs.contains_key(&f.name) { return Err(TypeError(format!("duplicate function `{}`", f.name))); }
        sigs.insert(f.name.clone(), (f.params.iter().map(|(_, t)| t.clone()).collect(), f.ret.clone()));
    }
    let enums: BTreeMap<String, (alloc::vec::Vec<(String, Ty)>, alloc::vec::Vec<(String, alloc::vec::Vec<Expr>)>)> = enum_defs.iter().map(|e| (e.name.clone(), (e.params.clone(), e.variants.clone()))).collect();
    let data_classes: BTreeMap<String, alloc::vec::Vec<(String, Ty)>> = struct_defs.iter().filter(|s| s.is_data).map(|s| (s.name.clone(), s.fields.clone())).collect();
    let exts = build_ext_map(&funcs);
    // Sealed hierarchies: collect the transitive descendants of each sealed base.
    let mut sealed: BTreeMap<String, alloc::vec::Vec<String>> = BTreeMap::new();
    for sd in &struct_defs {
        if sd.is_sealed {
            let mut desc: alloc::vec::Vec<String> = alloc::vec::Vec::new();
            for other in &struct_defs {
                if other.name == sd.name { continue; }
                // is `other` a (transitive) subclass of sd.name?
                let chain = struct_chain(&other.name, &parents);
                if chain.len() > 1 && chain.iter().skip(1).any(|a| a == &sd.name) { desc.push(other.name.clone()); }
            }
            sealed.insert(sd.name.clone(), desc);
        }
    }
    let gens: BTreeMap<String, Ty> = funcs.iter().map(|f| (f.name.clone(), if f.is_gen { Ty::List(Box::new(Ty::Int)) } else { f.ret.clone() })).collect();
    let gen_only: BTreeMap<String, Ty> = funcs.iter().filter(|f| f.is_gen).map(|f| (f.name.clone(), Ty::List(Box::new(Ty::Int)))).collect();
    let mut ck = Checker { sigs, bounds: BTreeMap::new(), enums, data_classes, exts, gens: gen_only, sealed, structs, parents, cur_ret: Ty::Void, vars: BTreeMap::new(), err: None };
    for f in &funcs {
        ck.vars.clear();
        for (n, t) in &f.params { ck.vars.insert(n.clone(), (t.clone(), false)); }
        ck.cur_ret = f.ret.clone();
        ck.bounds = f.bounds.clone();
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() {
            return Err(TypeError(format!("in function `{}`: {}", f.name, e)));
        }
    }
    Ok(())
}

// ---------------- Language plugin impl (see src/plugin.rs) ----------------

/// Jade as a `Language` plugin: static typing + `T?` + Result/`?`, on a typed evaluator.

/// Run on the SSA pipeline (check + lower_ssa + ssa::Interp) — one engine, no private VM.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    let prog = lower_ssa(src)?;
    crate::ssa::Interp::run_program(&prog).map_err(|e| format!("{}", e))
}

pub struct JadeLang;

impl crate::plugin::Language for JadeLang {
    fn name(&self) -> &'static str { "jade" }
    fn ext(&self) -> &'static str { "jad" }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        crate::plugin::RuntimeSpec { gc: crate::managed::GcPolicy::MarkSweep, kind: crate::plugin::ExecKind::TypedEvaluator }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        check(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
    }
    fn lower_ssa(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        lower_ssa(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn lower(&self, _src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        // Jade's full semantics (T?, Result/?, null narrowing) live in the typed evaluator;
        // the shared-IR lowering covers a subset. For now the plugin reports it via run_typed.
        Err(crate::plugin::LangError::new(crate::plugin::Phase::Lower, "jade runs on its typed evaluator (see run_typed)"))
    }
    fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, crate::plugin::LangError> {
        run(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Runtime, e))
    }
}

/// Factory used by the registry.
pub fn plugin() -> alloc::boxed::Box<dyn crate::plugin::Language> { alloc::boxed::Box::new(JadeLang) }

// ---------------- Unified lowering: Jade AST -> canonical SSA IR ----------------
//
// Jade lowers to the ONE SSA IR. Result/`?` is modeled with the family Result builtins:
// `Ok(e)`/`Err(e)` build a Result value; `expr?` checks `IsErr` and, on Err, returns the
// Result from the enclosing function (matching the evaluator's propagation), else unwraps.

use crate::ir::B;
use crate::ssa::{BinOp, CollOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

fn jssa_expr(b: &mut Sb, e: &Expr, fns: &alloc::collections::BTreeMap<String, u16>) -> Result<Reg, String> {
    Ok(match e {
        Expr::NamedArg(_, inner) => jssa_expr(b, inner, fns)?,
        Expr::StmtBlock(st, t) => { jssa_stmts(b, st, fns).map_err(|e| format!("{}", e))?; jssa_expr(b, t, fns)? }
        Expr::TryCatch(texpr, evar, handler) => {
            let t = jssa_expr(b, texpr, fns)?;
            let is_ok = b.builtin(B::IsOk, &[t], STy::Bool);
            let z = b.const_i64(0);
            let out = b.ref_new(z);
            let evar = evar.clone();
            b.if_else(is_ok,
                move |br| { let v = br.builtin(B::OkVal, &[t], STy::I64); br.ref_set(out, v); Ok(()) },
                move |br| { let e = br.builtin(B::ErrVal, &[t], STy::I64); br.define(&evar, e); let h = jssa_expr(br, handler, fns).map_err(crate::ssa::SsaError::Msg)?; br.ref_set(out, h); Ok(()) },
            ).map_err(|e| format!("{}", e))?;
            b.ref_get(out)
        }
        Expr::ResultOp(kind, recv, lam) => {
            let r = jssa_expr(b, recv, fns)?;
            let fv = jssa_expr(b, lam, fns)?;
            let is_ok = b.builtin(B::IsOk, &[r], STy::Bool);
            let z = b.const_i64(0);
            let out = b.ref_new(z);
            let is_map = *kind == 0;
            b.if_else(is_ok,
                move |br| {
                    let v = br.builtin(B::OkVal, &[r], STy::I64);
                    let nv = br.call_ind(fv, v);
                    let res = if is_map { br.builtin(B::OkNew, &[nv], STy::Unit) } else { nv };
                    br.ref_set(out, res); Ok(())
                },
                move |br| { br.ref_set(out, r); Ok(()) },
            ).map_err(|e| format!("{}", e))?;
            b.ref_get(out)
        }
        Expr::Await(inner) => {
            // `await f(args)` -> spawn f(args) as a task, then await its result.
            if let Expr::Call(name, args) = &**inner {
                let mut regs = Vec::new();
                for a in args { regs.push(jssa_expr(b, a, fns)?); }
                if let Some(fi) = fns.get(name) {
                    let h = b.spawn_task(*fi, &regs);
                    b.await_task(h)
                } else { jssa_expr(b, inner, fns)? }
            } else { jssa_expr(b, inner, fns)? }
        }
        Expr::IsType(x, t) => {
            // Runtime type test: compare the value's `__type` tag (structs/enums) to the name,
            // or its `__enum` tag (enum instances) to the enum name.
            let r = jssa_expr(b, x, fns)?;
            let want = match t { Ty::Struct(n) => n.clone(), other => other.show() };
            let tag = b.const_str(&want);
            let ty = b.field_get(r, "__type");
            b.bin(BinOp::Eq, ty, tag)
        }
        Expr::Int(i) => b.const_i64(*i),
        Expr::Str(s) => b.const_str(s),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Null => b.const_null(),
        Expr::Var(n) => b.load(n).map_err(|e| format!("{}", e))?,
        Expr::Neg(x) => { let a = jssa_expr(b, x, fns)?; b.neg(a) }
        Expr::Not(x) => { let a = jssa_expr(b, x, fns)?; b.not(a) }
        Expr::ClosureFn(fi, caps) => {
            let mut cregs = Vec::new();
            for c in caps { cregs.push(b.load(c).map_err(|e| format!("{}", e))?); }
            b.make_closure(*fi, &cregs)
        }
        Expr::Lambda(param, body) => {
            // Fallback: a lambda that reached lowering un-lifted is lowered inline as a
            // no-capture closure is impossible without a lift pass; error clearly.
            let _ = (param, body);
            return Err("jade ssa: lambda not lifted (internal)".into());
        }
        Expr::Ok(x) => { let a = jssa_expr(b, x, fns)?; b.builtin(B::OkNew, &[a], STy::Unit) }
        Expr::Err(x) => { let a = jssa_expr(b, x, fns)?; b.builtin(B::ErrNew, &[a], STy::Unit) }
        Expr::Try(x) => {
            let r = jssa_expr(b, x, fns)?;
            // if IsErr(r) { return r } else { unwrap(r) }
            let is_err = b.builtin(B::IsErr, &[r], STy::Bool);
            // capture r in a slot so both arms see it
            b.define("__try", r);
            // We need the value AFTER the branch; use if_else with a merge reg.
            let is_err2 = is_err;
            let mut merged: Option<Reg> = None;
            b.if_else(
                is_err2,
                |bb| { let rv = bb.load("__try").map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?; bb.ret(rv); Ok(()) },
                |bb| { let rv = bb.load("__try").map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?; let u = bb.builtin(B::Unwrap, &[rv], STy::I64); bb.define("__try", u); Ok(()) },
            ).map_err(|e| format!("{}", e))?;
            merged = Some(b.load("__try").map_err(|e| format!("{}", e))?);
            merged.unwrap()
        }
        Expr::Bin(op, x, y) => {
            // Short-circuit `&&`/`||`: evaluate the left operand first, then branch and only
            // evaluate the right operand when needed (Kotlin/Java semantics). The result is
            // held in a ref cell so both branches agree on one value.
            if op == "&&" || op == "||" {
                let is_and = op == "&&";
                let a = jssa_expr(b, x, fns)?;
                let init = b.const_bool(!is_and);
                let out = b.ref_new(init);
                let x2 = (**x).clone(); let _ = x2;
                let y2 = (**y).clone();
                let a2 = a;
                b.if_else(a2,
                    |br| {
                        // left TRUTHY: && -> evaluate right; || -> true (short-circuit, skip right)
                        if is_and {
                            let r = jssa_expr(br, &y2, fns).map_err(crate::ssa::SsaError::Msg)?;
                            br.ref_set(out, r); Ok(())
                        } else { let t = br.const_bool(true); br.ref_set(out, t); Ok(()) }
                    },
                    |br| {
                        // left FALSY: && -> false (short-circuit, skip right); || -> evaluate right
                        if is_and { let f = br.const_bool(false); br.ref_set(out, f); Ok(()) }
                        else {
                            let r = jssa_expr(br, &y2, fns).map_err(crate::ssa::SsaError::Msg)?;
                            br.ref_set(out, r); Ok(())
                        }
                    }).map_err(|e| format!("{}", e))?;
                return Ok(b.ref_get(out));
            }
            let a = jssa_expr(b, x, fns)?;
            let c = jssa_expr(b, y, fns)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge,
                o => return Err(format!("jade ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        Expr::If(cond, a, bb_) => {
            let c = jssa_expr(b, cond, fns)?;
            // Evaluate both arms into a shared result cell.
            let z = b.const_i64(0);
            let out = b.ref_new(z);
            let a2 = (**a).clone(); let b2 = (**bb_).clone();
            b.if_else(c,
                |br| { let r = jssa_expr(br, &a2, fns).map_err(crate::ssa::SsaError::Msg)?; br.ref_set(out, r); Ok(()) },
                |br| { let r = jssa_expr(br, &b2, fns).map_err(crate::ssa::SsaError::Msg)?; br.ref_set(out, r); Ok(()) },
            ).map_err(|e| format!("{}", e))?;
            b.ref_get(out)
        }
        Expr::When(subj, arms) => {
            let sv = jssa_expr(b, subj, fns)?;
            let z = b.const_i64(0);
            let out = b.ref_new(z);
            jssa_when(b, sv, arms, 0, out, fns)?;
            b.ref_get(out)
        }
        Expr::WhenCond(arms, els) => {
            let z = b.const_i64(0);
            let out = b.ref_new(z);
            jssa_whencond(b, arms, els, 0, out, fns)?;
            b.ref_get(out)
        }
        Expr::DispatchMethod(recv, mname, args, cands) => {
            let recv_r = jssa_expr(b, recv, fns)?;
            let ty = b.field_get(recv_r, "__type");
            let z = b.const_i64(0);
            let out = b.ref_new(z);
            // Build arg registers once (excluding recv).
            let mut argregs: alloc::vec::Vec<Reg> = Vec::new();
            for a in args { argregs.push(jssa_expr(b, a, fns)?); }
            let _ = mname;
            jssa_dispatch(b, ty, recv_r, &argregs, cands, 0, out, fns)?;
            b.ref_get(out)
        }
        Expr::StructLit(sname, fields) => {
            let mut fs: alloc::vec::Vec<(&str, Reg)> = alloc::vec::Vec::new();
            let mut vals: alloc::vec::Vec<(alloc::string::String, Reg)> = alloc::vec::Vec::new();
            for (n, e) in fields { let r = jssa_expr(b, e, fns)?; vals.push((n.clone(), r)); }
            // hidden runtime type tag so interface dispatch can pick the concrete method
            let tag = b.const_str(sname);
            vals.push(("__type".to_string(), tag));
            for (n, r) in &vals { fs.push((n.as_str(), *r)); }
            b.new_rec(&fs)
        }
        Expr::EnumLit(ename, variant, ord, params, vargs) => {
            let name_r = b.const_str(variant);
            let ord_r = b.const_i64(*ord);
            let ty_r = b.const_str(ename);
            let mut fs: alloc::vec::Vec<(alloc::string::String, Reg)> = alloc::vec::Vec::new();
            fs.push(("name".to_string(), name_r));
            fs.push(("ordinal".to_string(), ord_r));
            fs.push(("__type".to_string(), ty_r));
            for (p, a) in params.iter().zip(vargs.iter()) {
                let r = jssa_expr(b, a, fns)?;
                fs.push((p.clone(), r));
            }
            let refs: alloc::vec::Vec<(&str, Reg)> = fs.iter().map(|(n, r)| (n.as_str(), *r)).collect();
            b.new_rec(&refs)
        }
        Expr::Field(recv, fname) => {
            let r = jssa_expr(b, recv, fns)?;
            match fname.as_str() {
                "keys" => b.builtin(B::Keys, &[r], STy::Unit),
                "values" => b.builtin(B::Values, &[r], STy::Unit),
                _ => b.field_get(r, fname),
            }
        }
        Expr::Elvis(a, dflt) => {
            // Real null (distinct from Int(0)): if a == null -> dflt else a.
            let av = jssa_expr(b, a, fns)?;
            let nul = b.const_null();
            let is_null = b.bin(BinOp::Eq, av, nul);
            let z = b.const_i64(0);
            let out = b.ref_new(z);
            let dflt2 = (**dflt).clone();
            b.if_else(is_null,
                |br| { let r = jssa_expr(br, &dflt2, fns).map_err(crate::ssa::SsaError::Msg)?; br.ref_set(out, r); Ok(()) },
                |br| { br.ref_set(out, av); Ok(()) },
            ).map_err(|e| format!("{}", e))?;
            b.ref_get(out)
        }
        Expr::SafeMethod(recv, mname, sargs) => {
            let r = jssa_expr(b, recv, fns)?;
            let nul = b.const_null();
            let is_null = b.bin(BinOp::Eq, r, nul);
            let z = b.const_i64(0);
            let out = b.ref_new(z);
            let mname2 = mname.clone(); let sargs2 = sargs.clone();
            b.if_else(is_null,
                |br| { let nullv = br.const_null(); br.ref_set(out, nullv); Ok(()) },
                |br| {
                    // receiver non-null: compute the method normally
                    let res = jssa_method(br, r, &mname2, &sargs2, fns).map_err(crate::ssa::SsaError::Msg)?;
                    br.ref_set(out, res); Ok(())
                },
            ).map_err(|e| format!("{}", e))?;
            b.ref_get(out)
        }
        Expr::Method(recv, mname, args) => {
            let r = jssa_expr(b, recv, fns)?;
            if mname == "let" {
                let fv = jssa_expr(b, &args[0], fns)?;
                return Ok(b.call_ind(fv, r));
            }
            if mname == "also" {
                let fv = jssa_expr(b, &args[0], fns)?;
                let _ = b.call_ind(fv, r);
                return Ok(r);
            }
            if mname == "takeIf" || mname == "takeUnless" {
                // if pred(recv) [xor takeUnless] then recv else null
                let fv = jssa_expr(b, &args[0], fns)?;
                let cond = b.call_ind(fv, r);
                let is_unless = mname == "takeUnless";
                let keep = if is_unless { let t = b.const_bool(true); b.bin(BinOp::Sub, t, cond) } else { cond };
                let nul = b.const_null();
                let out = b.ref_new(nul);
                b.if_else(keep,
                    move |br| { br.ref_set(out, r); Ok(()) },
                    move |br| { let n = br.const_null(); br.ref_set(out, n); Ok(()) },
                ).map_err(|e| format!("{}", e))?;
                return Ok(b.ref_get(out));
            }
            if mname == "toString" || mname == "to_string" { return Ok(b.builtin(B::Str, &[r], STy::Str)); }
            if mname == "to_int" { return Ok(b.builtin(B::StrToInt, &[r], STy::I64)); }
            // Result methods: isOk()/isErr()/okOr(default)/unwrapOr(default).
            if mname == "isOk" { return Ok(b.builtin(B::IsOk, &[r], STy::Bool)); }
            if mname == "isErr" { return Ok(b.builtin(B::IsErr, &[r], STy::Bool)); }
            if mname == "okOr" || mname == "unwrapOr" || mname == "getOrElse" { let d = jssa_expr(b, &args[0], fns)?; return Ok(b.builtin(B::UnwrapOr, &[r, d], STy::I64)); }
            // List higher-order methods: map/filter/forEach over a lambda.
            if mname == "first" || mname == "last" {
                // first()/last(): element at 0 / len-1, or null (0) when empty.
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let empty = b.bin(BinOp::Le, len, zero);
                let z = b.const_i64(0);
                let out = b.ref_new(z);
                let is_last = mname == "last";
                b.if_else(empty,
                    |br| { let nv = br.const_null(); br.ref_set(out, nv); Ok(()) },
                    |br| {
                        let idx = if is_last { let one = br.const_i64(1); br.bin(BinOp::Sub, len, one) } else { br.const_i64(0) };
                        let elem = br.coll_op(CollOp::ListGet, &[r, idx]);
                        br.ref_set(out, elem); Ok(())
                    }).map_err(|e| format!("{}", e))?;
                b.ref_get(out)
            } else if mname == "isEmpty" || mname == "is_empty" {
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                b.bin(BinOp::Eq, len, zero)
            } else if mname == "count" {
                if args.is_empty() {
                    b.coll_op(CollOp::Len, &[r])
                } else {
                    let fv = jssa_expr(b, &args[0], fns)?;
                    let len = b.coll_op(CollOp::Len, &[r]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let cnt = b.ref_new(zero);
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(CollOp::ListGet, &[r, i]);
                            let res = bb.call_ind(fv, elem);
                            bb.if_else(res,
                                |c| { let cu = c.ref_get(cnt); let one = c.const_i64(1); let nu = c.bin(BinOp::Add, cu, one); c.ref_set(cnt, nu); Ok(()) },
                                |_| Ok(()))?;
                            let one = bb.const_i64(1);
                            let ni = bb.bin(BinOp::Add, i, one);
                            bb.ref_set(icell, ni);
                            Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    b.ref_get(cnt)
                }
            } else if mname == "len" || mname == "size" {
                b.coll_op(CollOp::Len, &[r])
            } else if mname == "isNotEmpty" || mname == "is_not_empty" {
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                b.bin(BinOp::Gt, len, zero)
            } else if mname == "zip" {
                let other = jssa_expr(b, &args[0], fns)?;
                let len_a = b.coll_op(CollOp::Len, &[r]);
                let len_b = b.coll_op(CollOp::Len, &[other]);
                // n = min(len_a, len_b)
                let lt = b.bin(BinOp::Lt, len_a, len_b);
                let nc = b.ref_new(len_b);
                b.if_else(lt, |c| { c.ref_set(nc, len_a); Ok(()) }, |c| { c.ref_set(nc, len_b); Ok(()) }).map_err(|e| format!("{}", e))?;
                let n = b.ref_get(nc);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(CollOp::NewList, &[]);
                let list_a = r; let list_b = other;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, n)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let ea = bb.coll_op(CollOp::ListGet, &[list_a, i]);
                        let eb = bb.coll_op(CollOp::ListGet, &[list_b, i]);
                        let pair = bb.new_rec(&[("first", ea), ("second", eb)]);
                        bb.builtin(B::Append, &[acc, pair], STy::Unit);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                acc
            } else if mname == "zipWithNext" || mname == "zip_with_next" {
                // pairs (self[i], self[i+1]) for i in 0..len-1
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(CollOp::NewList, &[]);
                let list = r;
                b.while_loop(
                    |bb| {
                        let i = bb.ref_get(icell);
                        let one = bb.const_i64(1);
                        let lim = bb.bin(BinOp::Sub, len, one);
                        Ok(bb.bin(BinOp::Lt, i, lim))
                    },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let ea = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        let eb = bb.coll_op(CollOp::ListGet, &[list, ni]);
                        let pair = bb.new_rec(&[("first", ea), ("second", eb)]);
                        bb.builtin(B::Append, &[acc, pair], STy::Unit);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                acc
            } else if mname == "containsKey" {
                let key = jssa_expr(b, &args[0], fns)?;
                let ks = b.builtin(B::Keys, &[r], STy::Unit);
                let idx = b.builtin(B::IndexOf, &[ks, key], STy::I64);
                let zero = b.const_i64(0);
                b.bin(BinOp::Ge, idx, zero)
            } else if mname == "getOrDefault" {
                let key = jssa_expr(b, &args[0], fns)?;
                let dflt = jssa_expr(b, &args[1], fns)?;
                b.coll_op(CollOp::DictGetOr, &[r, key, dflt])
            } else if mname == "getOrNull" {
                let key = jssa_expr(b, &args[0], fns)?;
                b.coll_op(CollOp::DictGet, &[r, key])
            } else if mname == "associateBy" {
                let fv = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let map = b.coll_op(CollOp::NewDict, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let key = bb.call_ind(fv, elem);
                        bb.coll_op(CollOp::DictSet, &[map, key, elem]);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                map
            } else if mname == "flatten" {
                // [[T]] -> [T]: concatenate each inner list.
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(CollOp::NewList, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let sub = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let slen = bb.coll_op(CollOp::Len, &[sub]);
                        let jc = bb.ref_new(zero);
                        bb.while_loop(
                            |c| { let j = c.ref_get(jc); Ok(c.bin(BinOp::Lt, j, slen)) },
                            |c| {
                                let j = c.ref_get(jc);
                                let e2 = c.coll_op(CollOp::ListGet, &[sub, j]);
                                c.builtin(B::Append, &[acc, e2], STy::Unit);
                                let one = c.const_i64(1);
                                let nj = c.bin(BinOp::Add, j, one);
                                c.ref_set(jc, nj);
                                Ok(())
                            })?;
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                acc
            } else if mname == "zipWith" {
                // zipWith(other, f): [f(a[i], b[i]) for i < min(len)]
                let other = jssa_expr(b, &args[0], fns)?;
                let fv = jssa_expr(b, &args[1], fns)?;
                let len_a = b.coll_op(CollOp::Len, &[r]);
                let len_b = b.coll_op(CollOp::Len, &[other]);
                let lt = b.bin(BinOp::Lt, len_a, len_b);
                let nc = b.ref_new(len_b);
                b.if_else(lt, |c| { c.ref_set(nc, len_a); Ok(()) }, |c| { c.ref_set(nc, len_b); Ok(()) }).map_err(|e| format!("{}", e))?;
                let n = b.ref_get(nc);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(CollOp::NewList, &[]);
                let list_a = r; let list_b = other;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, n)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let ea = bb.coll_op(CollOp::ListGet, &[list_a, i]);
                        let eb = bb.coll_op(CollOp::ListGet, &[list_b, i]);
                        let res = bb.call_ind2(fv, ea, eb);
                        bb.builtin(B::Append, &[acc, res], STy::Unit);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                acc
            } else if mname == "sortedBy" || mname == "sortedByDescending" || mname == "sorted_by_descending" {
                // Copy into a fresh list, then stable-ish insertion sort by key(x). The key lambda is
                // the inline-lambda reg fv, so CallInd stays statically resolvable on AOT/wasm.
                let fv = jssa_expr(b, &args[0], fns)?;
                let desc = mname != "sortedBy";
                let n = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let arr = b.coll_op(CollOp::NewList, &[]);
                let list = r;
                let ic = b.ref_new(zero);
                b.while_loop(
                    |bb| { let i = bb.ref_get(ic); Ok(bb.bin(BinOp::Lt, i, n)) },
                    |bb| {
                        let i = bb.ref_get(ic);
                        let e = bb.coll_op(CollOp::ListGet, &[list, i]);
                        bb.builtin(B::Append, &[arr, e], STy::Unit);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(ic, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                // insertion sort: for i in 1..n { j=i; while j>0 && cmp(arr[j-1],arr[j]) { swap } }
                let one = b.const_i64(1);
                let icell = b.ref_new(one);
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, n)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let jc = bb.ref_new(i);
                        bb.while_loop(
                            |c| {
                                let j = c.ref_get(jc);
                                let z = c.const_i64(0);
                                let gt0 = c.bin(BinOp::Gt, j, z);
                                // Guard the comparison behind j>0 so we never index arr[-1] or call the
                                // key on a Unit (the interpreter's `&&` is NOT short-circuiting).
                                let false0 = c.const_bool(false);
                                let cmp_out = c.ref_new(false0);
                                c.if_else(gt0,
                                    |d| {
                                        let j2 = d.ref_get(jc);
                                        let one = d.const_i64(1);
                                        let jm1 = d.bin(BinOp::Sub, j2, one);
                                        let a = d.coll_op(CollOp::ListGet, &[arr, jm1]);
                                        let bv = d.coll_op(CollOp::ListGet, &[arr, j2]);
                                        let ka = d.call_ind(fv, a);
                                        let kb = d.call_ind(fv, bv);
                                        let cmp = if desc { d.bin(BinOp::Lt, ka, kb) } else { d.bin(BinOp::Gt, ka, kb) };
                                        d.ref_set(cmp_out, cmp);
                                        Ok(())
                                    },
                                    |d| { let f = d.const_bool(false); d.ref_set(cmp_out, f); Ok(()) })?;
                                Ok(c.ref_get(cmp_out))
                            },
                            |c| {
                                let j = c.ref_get(jc);
                                let one = c.const_i64(1);
                                let jm1 = c.bin(BinOp::Sub, j, one);
                                let a = c.coll_op(CollOp::ListGet, &[arr, jm1]);
                                let bbv = c.coll_op(CollOp::ListGet, &[arr, j]);
                                c.coll_op(CollOp::DictSet, &[arr, jm1, bbv]);
                                c.coll_op(CollOp::DictSet, &[arr, j, a]);
                                c.ref_set(jc, jm1);
                                Ok(())
                            })?;
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                arr
            } else if mname == "associateWith" {
                // Map<T,V>: key = element, value = lambda(element).
                let fv = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let map = b.coll_op(CollOp::NewDict, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let val = bb.call_ind(fv, elem);
                        bb.coll_op(CollOp::DictSet, &[map, elem, val]);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                map
            } else if mname == "associate" {
                // Map<K,V> from a lambda(elem) -> pair(first=K, second=V).
                let fv = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let map = b.coll_op(CollOp::NewDict, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let pair = bb.call_ind(fv, elem); // a pair record
                        let k = bb.field_get(pair, "first");
                        let vv = bb.field_get(pair, "second");
                        bb.coll_op(CollOp::DictSet, &[map, k, vv]);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                map
            } else if mname == "chunked" {
                // [[T]]: consecutive groups of `n` elements; a final short chunk is kept.
                let n = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let out = b.coll_op(CollOp::NewList, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let grp = bb.coll_op(CollOp::NewList, &[]);
                        let jcell = bb.ref_new(zero);
                        // j in 0..n while i+j < len
                        bb.while_loop(
                            |c| {
                                let j = c.ref_get(jcell);
                                let inrange = c.bin(BinOp::Lt, j, n);
                                let idx = c.bin(BinOp::Add, i, j);
                                let inb = c.bin(BinOp::Lt, idx, len);
                                Ok(c.bin(BinOp::And, inrange, inb))
                            },
                            |c| {
                                let j = c.ref_get(jcell);
                                let idx = c.bin(BinOp::Add, i, j);
                                let elem = c.coll_op(CollOp::ListGet, &[list, idx]);
                                c.builtin(B::Append, &[grp, elem], STy::Unit);
                                let one = c.const_i64(1);
                                let nj = c.bin(BinOp::Add, j, one);
                                c.ref_set(jcell, nj);
                                Ok(())
                            })?;
                        bb.builtin(B::Append, &[out, grp], STy::Unit);
                        let ni = bb.bin(BinOp::Add, i, n);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                out
            } else if mname == "windowed" {
                // [[T]]: sliding windows of size `n` (step 1); window i starts at i, i in 0..len-n+1.
                let n = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let out = b.coll_op(CollOp::NewList, &[]);
                let list = r;
                let one0 = b.const_i64(1);
                let last = b.bin(BinOp::Sub, len, n);
                let count = b.bin(BinOp::Add, last, one0); // number of windows = len-n+1
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, count)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let grp = bb.coll_op(CollOp::NewList, &[]);
                        let jcell = bb.ref_new(zero);
                        bb.while_loop(
                            |c| { let j = c.ref_get(jcell); Ok(c.bin(BinOp::Lt, j, n)) },
                            |c| {
                                let j = c.ref_get(jcell);
                                let idx = c.bin(BinOp::Add, i, j);
                                let elem = c.coll_op(CollOp::ListGet, &[list, idx]);
                                c.builtin(B::Append, &[grp, elem], STy::Unit);
                                let one = c.const_i64(1);
                                let nj = c.bin(BinOp::Add, j, one);
                                c.ref_set(jcell, nj);
                                Ok(())
                            })?;
                        bb.builtin(B::Append, &[out, grp], STy::Unit);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                out
            } else if mname == "groupBy" {
                let fv = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let map = b.coll_op(CollOp::NewDict, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let key = bb.call_ind(fv, elem);
                        // existing group list or a fresh list
                        let existing = bb.coll_op(CollOp::DictGet, &[map, key]);
                        // if existing is not a list, create new; we detect via len>=0 sentinel:
                        // simpler: DictGetOr a fresh list, append, set back.
                        let z = bb.const_i64(0);
                        let fresh = bb.coll_op(CollOp::NewList, &[]);
                        let grp = bb.coll_op(CollOp::DictGetOr, &[map, key, fresh]);
                        bb.builtin(B::Append, &[grp, elem], STy::Unit);
                        bb.coll_op(CollOp::DictSet, &[map, key, grp]);
                        let _ = existing; let _ = z;
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                map
            } else if mname == "fold" {
                let init = jssa_expr(b, &args[0], fns)?;
                let fv = jssa_expr(b, &args[1], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.ref_new(init);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let cur = bb.ref_get(acc);
                        let nv = bb.call_ind2(fv, cur, elem);
                        bb.ref_set(acc, nv);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                b.ref_get(acc)
            } else if matches!(mname.as_str(), "any" | "all") {
                // any/all: short-circuit loop with CallInd predicate.
                let fv = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let is_any = mname == "any";
                // result cell: for any -> false, all -> true
                let init = b.const_bool(!is_any);
                let out = b.ref_new(init);
                let r2 = b.coll_op(CollOp::Len, &[r]); let _ = r2;
                let list = r;
                b.while_loop(
                    |bb| {
                        let i = bb.ref_get(icell);
                        let cond = bb.bin(BinOp::Lt, i, len);
                        // stop early if result already decided
                        let cur = bb.ref_get(out);
                        let bool_init = bb.const_bool(!is_any);
                        let still = bb.bin(BinOp::Eq, cur, bool_init);
                        Ok(bb.bin(BinOp::And, cond, still))
                    },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let res = bb.call_ind(fv, elem);
                        // any: out = out || res ; all: out = out && res
                        let cur = bb.ref_get(out);
                        let nv = if is_any { bb.bin(BinOp::Or, cur, res) } else { bb.bin(BinOp::And, cur, res) };
                        bb.ref_set(out, nv);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                b.ref_get(out)
            } else if mname == "flatMap" {
                let fv = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(CollOp::NewList, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let sub = bb.call_ind(fv, elem); // a list cell
                        // append each element of sub to acc
                        let slen = bb.coll_op(CollOp::Len, &[sub]);
                        let z1 = bb.const_i64(0);
                        let jc = bb.ref_new(z1);
                        bb.while_loop(
                            |c| { let j = c.ref_get(jc); Ok(c.bin(BinOp::Lt, j, slen)) },
                            |c| {
                                let j = c.ref_get(jc);
                                let e2 = c.coll_op(CollOp::ListGet, &[sub, j]);
                                c.builtin(B::Append, &[acc, e2], STy::Unit);
                                let one = c.const_i64(1);
                                let nj = c.bin(BinOp::Add, j, one);
                                c.ref_set(jc, nj);
                                Ok(())
                            })?;
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                acc
            } else if mname == "distinct" {
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(CollOp::NewList, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        let idx = bb.builtin(B::IndexOf, &[acc, elem], STy::I64);
                        let zero = bb.const_i64(0);
                        let present = bb.bin(BinOp::Ge, idx, zero);
                        bb.if_else(present, |_| Ok(()), |c| { c.builtin(B::Append, &[acc, elem], STy::Unit); Ok(()) })?;
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                acc
            } else if mname == "indexOf" {
                let a = jssa_expr(b, &args[0], fns)?;
                b.builtin(B::IndexOf, &[r, a], STy::I64)
            } else if mname == "take" || mname == "drop" {
                let n = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                // take: indices 0..min(n,len); drop: n..len
                let is_take = mname == "take";
                let zero = b.const_i64(0);
                let start = if is_take { zero } else { n };
                let mut end = if is_take { n } else { len };
                if is_take {
                    // end = min(n, len)
                    let lt = b.bin(BinOp::Lt, n, len);
                    let endc = b.ref_new(len);
                    b.if_else(lt, |c| { c.ref_set(endc, n); Ok(()) }, |c| { c.ref_set(endc, len); Ok(()) }).map_err(|e| format!("{}", e))?;
                    end = b.ref_get(endc);
                }
                let icell = b.ref_new(start);
                let acc = b.coll_op(CollOp::NewList, &[]);
                let list = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, end)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                        bb.builtin(B::Append, &[acc, elem], STy::Unit);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                acc
            } else if matches!(mname.as_str(), "map" | "filter" | "forEach") {
                let fv = jssa_expr(b, &args[0], fns)?;
                let len = b.coll_op(CollOp::Len, &[r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(CollOp::NewList, &[]); // result list (cell)
                let is_map = mname == "map";
                let is_filter = mname == "filter";
                let r2 = r;
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[r2, i]);
                        let res = bb.call_ind(fv, elem);
                        if is_map {
                            bb.builtin(B::Append, &[acc, res], STy::Unit);
                        } else if is_filter {
                            // if res { acc.append(elem) }
                            bb.if_else(res,
                                |c| { c.builtin(B::Append, &[acc, elem], STy::Unit); Ok(()) },
                                |_| Ok(()))?;
                        }
                        // forEach: the call's side effect stands; nothing to accumulate
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        Ok(())
                    }).map_err(|e| format!("{}", e))?;
                if mname == "forEach" { b.const_i64(0) } else { acc }
            } else {
            match mname.as_str() {
                "len" => b.coll_op(CollOp::Len, &[r]),
                "to_int" => b.builtin(B::StrToInt, &[r], STy::I64),
        "to_string" | "toString" => b.builtin(B::Str, &[r], STy::Str),
        "upper" | "uppercase" => b.builtin(B::Upper, &[r], STy::Str),
                "lower" | "lowercase" => b.builtin(B::Lower, &[r], STy::Str),
                "trim" => b.builtin(B::Strip, &[r], STy::Str),
                "find" => { let a = jssa_expr(b, &args[0], fns)?; b.builtin(B::Find, &[r, a], STy::I64) }
                "replace" => { let a = jssa_expr(b, &args[0], fns)?; let c = jssa_expr(b, &args[1], fns)?; b.builtin(B::Replace, &[r, a, c], STy::Str) }
                "split" => { let a = jssa_expr(b, &args[0], fns)?; b.builtin(B::Split, &[r, a], STy::Unit) }
                "starts_with" => { let a = jssa_expr(b, &args[0], fns)?; b.builtin(B::StartsWith, &[r, a], STy::Bool) }
                "ends_with" => { let a = jssa_expr(b, &args[0], fns)?; b.builtin(B::EndsWith, &[r, a], STy::Bool) }
                "contains" => {
                    // string contains: find(s, sub) >= 0
                    let a = jssa_expr(b, &args[0], fns)?;
                    let idx = b.builtin(B::Find, &[r, a], STy::I64);
                    let zero = b.const_i64(0);
                    b.bin(BinOp::Ge, idx, zero)
                }
                "substring" => { let a = jssa_expr(b, &args[0], fns)?; let c = jssa_expr(b, &args[1], fns)?; b.coll_op(CollOp::Slice, &[r, a, c]) }
                other => return Err(format!("jade ssa: unknown method {}", other)),
            }
            }
        }
        Expr::Interp(parts) => {
            let mut acc: Option<Reg> = None;
            for part in parts {
                let piece = match part {
                    StrPart::Lit(s) => b.const_str(s),
                    StrPart::Name(n) => { let r = b.load(n).map_err(|e| format!("{}", e))?; b.builtin(B::Str, &[r], STy::Str) }
                    StrPart::Expr(e) => { let r = jssa_expr(b, e, fns)?; b.builtin(B::Str, &[r], STy::Str) }
                };
                acc = Some(match acc { None => piece, Some(prev) => b.bin(BinOp::Add, prev, piece) });
            }
            acc.unwrap_or_else(|| b.const_str(""))
        }
        Expr::ListLit(items) => {
            let mut regs = Vec::new();
            for it in items { regs.push(jssa_expr(b, it, fns)?); }
            b.coll_op(CollOp::NewList, &regs)
        }
        Expr::Index(coll, idx) => {
            let c = jssa_expr(b, coll, fns)?;
            let i = jssa_expr(b, idx, fns)?;
            b.coll_op(CollOp::DictGet, &[c, i])
        }
        Expr::Call(name, args) if name == "__pair" => {
            let a = jssa_expr(b, &args[0], fns)?;
            let c = jssa_expr(b, &args[1], fns)?;
            b.new_rec(&[("first", a), ("second", c)])
        }
        Expr::Call(name, args) if name == "send" => {
            let to = jssa_expr(b, &args[0], fns)?;
            let v = jssa_expr(b, &args[1], fns)?;
            b.send_msg_to(to, v);
            v
        }
        Expr::Call(name, args) if name == "recv" => {
            b.recv_msg()
        }
        Expr::Call(name, args) if name == "len" => {
            let a = jssa_expr(b, &args[0], fns)?;
            b.coll_op(CollOp::Len, &[a])
        }
        Expr::Call(name, args) if name == "print" || name == "println" => {
            let a = jssa_expr(b, &args[0], fns)?;
            b.print(a);
            b.const_i64(0)
        }
        Expr::Call(name, args) if name == "mapOf" => {
            let mut regs = Vec::new();
            for a in args { regs.push(jssa_expr(b, a, fns)?); }
            b.coll_op(CollOp::NewDict, &regs)
        }
        Expr::Call(name, args) => {
            let mut regs = Vec::new();
            for a in args { regs.push(jssa_expr(b, a, fns)?); }
            if let Some(fi) = fns.get(name) {
                if b.gens.contains(fi) {
                    // Generator call: collect all yielded values into a list.
                    let gen = b.gen_new(*fi, &regs);
                    let acc = b.coll_op(CollOp::NewList, &[]);
                    b.while_loop(
                        |br| { let t = br.const_bool(true); Ok(t) },
                        |br| {
                            let (val, found) = br.gen_step(gen);
                            // if found == 0 -> break
                            let zero = br.const_i64(0);
                            let none = br.bin(BinOp::Eq, found, zero);
                            br.if_else(none,
                                |c| { c.break_loop(); Ok(()) },
                                |c| { c.builtin(B::Append, &[acc, val], STy::Unit); Ok(()) })?;
                            Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    acc
                } else {
                    b.call(*fi, &regs, STy::I64)
                }
            } else if let Ok(fv) = b.load(name) {
                // function-valued variable: apply the closure to all args (any arity)
                b.apply(fv, &regs)
            } else {
                b.call_extern(name, &regs, STy::I64)
            }
        }
    })
}

fn jssa_stmts(b: &mut Sb, stmts: &[Stmt], fns: &alloc::collections::BTreeMap<String, u16>) -> Result<(), crate::ssa::SsaError> {
    for s in stmts {
        match s {
            Stmt::Val { name, init, .. } => {
                let r = jssa_expr(b, init, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.define(name, r);
            }
            Stmt::Assign(n, e) => {
                let r = jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.define(n, r);
            }
            Stmt::IndexSet(n, idx, val) => {
                let coll = b.load(n).map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?;
                let i = jssa_expr(b, idx, fns).map_err(crate::ssa::SsaError::Msg)?;
                let v = jssa_expr(b, val, fns).map_err(crate::ssa::SsaError::Msg)?;
                // DictSet dispatches by runtime kind: for a list it sets list[idx]=v in place.
                b.coll_op(CollOp::DictSet, &[coll, i, v]);
            }
            Stmt::FieldSet(n, field, val) => {
                let recv = b.load(n).map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?;
                let v = jssa_expr(b, val, fns).map_err(crate::ssa::SsaError::Msg)?;
                let updated = b.field_set(recv, field, v);
                b.define(n, updated); // value semantics: rebind the struct to its updated copy
            }
            Stmt::Block(inner) => { jssa_stmts(b, inner, fns)?; }
            Stmt::Yield(e) => { let r = jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?; b.yield_val(r); }
            Stmt::Break => { b.break_loop()?; }
            Stmt::Continue => { b.continue_loop()?; }
            Stmt::Print(e) => {
                let r = jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.print(r);
            }
            Stmt::ExprStmt(e) => { let _ = jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?; }
            Stmt::Return(e) => {
                let r = jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.ret(r);
            }
            Stmt::If { cond, then, els } => {
                let c = jssa_expr(b, cond, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.if_else(c,
                    |bb| jssa_stmts(bb, then, fns),
                    |bb| jssa_stmts(bb, els, fns))?;
            }
            Stmt::While { cond, body } => {
                let cond = cond.clone();
                let body = body.to_vec();
                b.while_loop(
                    |bb| jssa_expr(bb, &cond, fns).map_err(crate::ssa::SsaError::Msg),
                    |bb| jssa_stmts(bb, &body, fns))?;
            }
            Stmt::Repeat { count, body } => {
                let n = jssa_expr(b, count, fns).map_err(crate::ssa::SsaError::Msg)?;
                let zero = b.const_i64(0);
                let body = body.clone();
                b.for_range("it", zero,
                    |bb| { let i = bb.load("it").map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?; Ok(bb.bin(BinOp::Lt, i, n)) },
                    |bb| jssa_stmts(bb, &body, fns)).map_err(|e| format!("{}", e))?;
            }
            Stmt::ForIn { var, list, body } => {
                // Lazy path: `for v in gen()` where gen is a generator -> drive GenStep directly so the
                // sequence is consumed on demand (interpreter suspends/resumes for real: infinite
                // generators + `break`/`take` terminate). A generator call in any other position still
                // materialises (collected) so `.len()`/indexing keep working.
                let gen_fi = if let Expr::Call(gname, _) = list {
                    fns.get(gname).copied().filter(|fi| b.gens.contains(fi))
                } else { None };
                if let Some(fi) = gen_fi {
                    if let Expr::Call(_, gargs) = list {
                        let mut aregs = alloc::vec::Vec::new();
                        for a in gargs { aregs.push(jssa_expr(b, a, fns).map_err(crate::ssa::SsaError::Msg)?); }
                        let gen = b.gen_new(fi, &aregs);
                        let body = body.clone();
                        let var = var.clone();
                        b.while_loop(
                            |br| { let t = br.const_bool(true); Ok(t) },
                            |br| {
                                let (val, found) = br.gen_step(gen);
                                let zero = br.const_i64(0);
                                let none = br.bin(BinOp::Eq, found, zero);
                                // if !found -> break out of the loop entirely; else run body.
                                let f0 = br.const_bool(false);
                                let go = br.ref_new(f0);
                                br.if_else(none,
                                    |c| { c.break_loop(); Ok(()) },
                                    |c| { let t = c.const_bool(true); c.ref_set(go, t); Ok(()) })?;
                                // Only bind+run body when found (guarded by `go`), so `continue` in body
                                // still re-enters the loop head (which calls gen_step again).
                                br.define(&var, val);
                                let _ = go;
                                jssa_stmts(br, &body, fns)
                            })?;
                    }
                } else {
                let list_reg = jssa_expr(b, list, fns).map_err(crate::ssa::SsaError::Msg)?;
                let len = b.coll_op(CollOp::Len, &[list_reg]);
                let zero = b.const_i64(0);
                // index cell so the loop state lives outside the env-threaded body
                let icell = b.ref_new(zero);
                let body = body.clone();
                let var = var.clone();
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                    |bb| {
                        // Read the element and advance the index BEFORE the body, so `continue`
                        // (which jumps to the loop head) cannot skip the increment.
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(CollOp::ListGet, &[list_reg, i]);
                        bb.define(&var, elem);
                        let one = bb.const_i64(1);
                        let ni = bb.bin(BinOp::Add, i, one);
                        bb.ref_set(icell, ni);
                        jssa_stmts(bb, &body, fns)
                    })?;
                }
            }
            Stmt::ForRange { var, lo, hi, inclusive, descending, step, body } => {
                let lo_r = jssa_expr(b, lo, fns).map_err(crate::ssa::SsaError::Msg)?;
                let hi_r = jssa_expr(b, hi, fns).map_err(crate::ssa::SsaError::Msg)?;
                let step_r = match step { Some(e) => jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?, None => b.const_i64(1) };
                let icell = b.ref_new(lo_r);
                let body = body.clone(); let var = var.clone();
                let inclusive = *inclusive; let descending = *descending;
                b.while_loop(
                    |bb| {
                        let i = bb.ref_get(icell);
                        // ascending: i <= hi (inclusive) / i < hi ; descending: i >= hi / i > hi
                        let cmp = match (inclusive, descending) {
                            (true, false) => BinOp::Le, (false, false) => BinOp::Lt,
                            (true, true) => BinOp::Ge, (false, true) => BinOp::Gt,
                        };
                        Ok(bb.bin(cmp, i, hi_r))
                    },
                    |bb| {
                        let i = bb.ref_get(icell);
                        bb.define(&var, i);
                        let ni = if descending { bb.bin(BinOp::Sub, i, step_r) } else { bb.bin(BinOp::Add, i, step_r) };
                        bb.ref_set(icell, ni);
                        jssa_stmts(bb, &body, fns)
                    })?;
            }
        }
    }
    Ok(())
}

/// Lower a Jade program to the canonical SSA IR.
/// Build a language-independent ABI surface from a Jade module. A top-level function whose name
/// starts with `export_` is part of the ABI (the prefix is stripped, so `fun export_add(..)` becomes
/// ABI `add`). Jade `Ty`s map to the shared `types::Type`, so the SAME descriptor generator
/// (version / @size / by-value / ownership) applies — proof the ABI is not Flint-specific and a GC
/// language can export it (complex objects cross as Handle ids / Results).
pub fn abi_surface(src: &str) -> Result<crate::library::AbiSurface, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0, type_params: Vec::new(), type_bounds: BTreeMap::new(), no_is: false, imports: Vec::new(), async_next: false };
    let (_enums, _ifaces, structs, _objs, funcs) = p.parse_program()?;
    let mut env = crate::types::TypeEnv::new();
    for sd in &structs {
        let fields: alloc::vec::Vec<(String, crate::types::Type)> =
            sd.fields.iter().map(|(n, t)| (n.clone(), jade_ty_to_shared(t))).collect();
        if !fields.is_empty() { let _ = env.define(&sd.name, crate::types::TypeDef::Struct { params: Vec::new(), fields }); }
    }
    let mut exports = alloc::vec::Vec::new();
    for f in &funcs {
        let Some(abi_name) = f.name.strip_prefix("export_") else { continue };
        let params: alloc::vec::Vec<(String, crate::types::Type)> =
            f.params.iter().map(|(n, t)| (n.clone(), jade_ty_to_shared(t))).collect();
        let param_refs = alloc::vec![false; params.len()];
        let ret = jade_ty_to_shared(&f.ret);
        exports.push(crate::library::AbiExport { name: abi_name.to_string(), params, ret, param_refs, ret_ref: false });
    }
    Ok(crate::library::AbiSurface { exports, types: env })
}

/// Map a Jade `Ty` to the shared canonical `types::Type` (the ABI's single type source).
fn jade_ty_to_shared(t: &Ty) -> crate::types::Type {
    use crate::types::Type as T;
    match t {
        Ty::Int => T::I64,
        Ty::Bool => T::Bool,
        Ty::Str => T::Str,
        Ty::List(e) => T::List(alloc::boxed::Box::new(jade_ty_to_shared(e))),
        Ty::Map(k, _v) => T::List(alloc::boxed::Box::new(jade_ty_to_shared(k))),
        Ty::Struct(n) => T::Named(n.clone()),
        Ty::Nullable(i) => T::Optional(alloc::boxed::Box::new(jade_ty_to_shared(i))),
        Ty::Result(o, e) => T::Result(alloc::boxed::Box::new(jade_ty_to_shared(o)), alloc::boxed::Box::new(jade_ty_to_shared(e))),
        Ty::Pair(a, _b) => T::List(alloc::boxed::Box::new(jade_ty_to_shared(a))),
        Ty::Fn(..) | Ty::Fn2(..) | Ty::FnN(..) => T::Handle,
        Ty::Param(_) => T::I64,
        Ty::Void => T::I64,
    }
}

pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0, type_params: Vec::new(), type_bounds: BTreeMap::new(), no_is: false, imports: Vec::new(), async_next: false };
    let (mut enums, mut interfaces, mut structs, mut object_defs, mut funcs) = p.parse_program()?;
    validate_imports(&p.imports)?;
    // Inject the imported modules' source (std always included), skipping names the user defines.
    {
        let modsrc = modules_source(&p.imports);
        let mut pp = P { t: lex(&modsrc)?, i: 0, type_params: Vec::new(), type_bounds: BTreeMap::new(), no_is: false, imports: Vec::new(), async_next: false };
        let (mut me, mut mi, mut ms, mut mo, mut pfuncs) = pp.parse_program()?;
        let user_names: Vec<String> = funcs.iter().map(|f| f.name.clone()).collect();
        pfuncs.retain(|f| !user_names.contains(&f.name));
        pfuncs.append(&mut funcs);
        funcs = pfuncs;
        let have: Vec<String> = structs.iter().map(|s| s.name.clone()).collect();
        for sd in ms.drain(..) { if !have.contains(&sd.name) { structs.push(sd); } }
        let he: Vec<String> = enums.iter().map(|e| e.name.clone()).collect();
        for ed in me.drain(..) { if !he.contains(&ed.name) { enums.push(ed); } }
        let hi: Vec<String> = interfaces.iter().map(|i| i.name.clone()).collect();
        for id in mi.drain(..) { if !hi.contains(&id.name) { interfaces.push(id); } }
        object_defs.append(&mut mo);
    }
    // Own the funcs so we can rewrite lambda nodes in place.
    let mut funcs: Vec<Func> = funcs.into_iter().collect();
    // Scalar reference capture: box `var` scalars that are assigned inside a lambda into 1-element
    // lists (lists are cell-backed and captured by reference), so such writes propagate outward.
    {
        for f in funcs.iter_mut() {
            let mut decls = alloc::vec::Vec::new();
            collect_var_scalar_decls(&f.body, &mut decls);
            let mut assigned = alloc::vec::Vec::new();
            collect_assigned_in_lambdas(&f.body, &mut assigned);
            collect_read_in_lambdas(&f.body, &mut assigned); // box captured (read) vars too
            let mut boxed: alloc::vec::Vec<String> = decls.into_iter().filter(|n| assigned.iter().any(|a| a == n)).collect();
            boxed.sort(); boxed.dedup();
            if !boxed.is_empty() { box_scalars_stmts(&mut f.body, &boxed); }
        }
    }
    // Object singleton rewrite: `Config.x`/`Config.m()` -> inlined val / `Call(__obj_Config_m,..)`.
    {
        let objs = build_object_map(&object_defs);
        if !objs.is_empty() { for f in funcs.iter_mut() { rewrite_object_stmts(&mut f.body, &objs); } }
    }
    // Data-class construction rewrite: `Point(1,2)` -> `Point { x: 1, y: 2 }`.
    let data_classes: alloc::collections::BTreeMap<String, alloc::vec::Vec<(String, Ty)>> = structs.iter().filter(|s| s.is_data).map(|s| (s.name.clone(), s.fields.clone())).collect();
    if !data_classes.is_empty() {
        for f in funcs.iter_mut() { rewrite_data_calls_stmts(&mut f.body, &data_classes); }
    }
    // Enum rewrite: `Color.RED` (Field(Var, variant)) -> EnumLit(enum, variant, ordinal).
    let enum_map: EnumMap = enums.iter().map(|e| (e.name.clone(), (e.params.iter().map(|(n,_)| n.clone()).collect(), e.variants.clone()))).collect();
    if !enum_map.is_empty() {
        for f in funcs.iter_mut() { rewrite_enum_stmts(&mut f.body, &enum_map); }
    }
    // Struct-method rewrite with inheritance: `recv.m(args)` -> `Call(Struct_m, [recv, args...])`,
    // resolving inherited methods through each struct's parent chain.
    let iface_names: alloc::collections::BTreeMap<String, ()> = interfaces.iter().map(|i| (i.name.clone(), ())).collect();
    let parents = classify_parents(&structs, &iface_names)?;
    let method_map = resolve_method_map(&structs, &parents, &funcs);
    let _ = &method_map;
    let gens2: BTreeMap<String, Ty> = funcs.iter().map(|f| (f.name.clone(), if f.is_gen { Ty::List(Box::new(Ty::Int)) } else { f.ret.clone() })).collect();
    {
        // Always run: also resolves destructuring `__compN` markers by type (works even when the
        // program defines no struct methods).
        let own = own_methods_map(&funcs);
        let efields = effective_fields(&structs, &parents)?;
        for f in funcs.iter_mut() {
            let mut env: BTreeMap<String, Ty> = f.params.iter().map(|(n, t)| (n.clone(), t.clone())).collect();
            rewrite_struct_methods_typed_stmts(&mut f.body, &mut env, &own, &parents, &efields, &gens2);
        }
    }
    // Type-aware extension rewrite: route remaining `recv.m(args)` to a prelude/std extension ONLY
    // when the receiver's inferred type matches the extension's receiver type (so a struct's own
    // methods, already lowered above, are never hijacked by e.g. a prelude `[i64].sum`).
    {
        let exts = build_ext_map(&funcs);
        if !exts.is_empty() {
            let efields = effective_fields(&structs, &parents)?;
            for f in funcs.iter_mut() {
                let mut env: BTreeMap<String, Ty> = f.params.iter().map(|(n, t)| (n.clone(), t.clone())).collect();
                rewrite_ext_typed_stmts(&mut f.body, &mut env, &exts, &efields, &gens2);
            }
        }
    }
    // Normalize default/named arguments into full positional calls (shared with check()).
    // Runs AFTER extension/struct rewrites so `recv.ext()` and method calls are already Calls.
    {
        let defs = build_defaults(&funcs);
        for f in funcs.iter_mut() { normalize_calls_stmts(&mut f.body, &defs)?; }
    }
    // Pre-lift: every Expr::Lambda becomes a synthesized 1-arg function + Expr::ClosureFn(idx).
    // A lifted lambda's final SSA index = (number of named funcs) + (its position in `lifted`).
    let base = funcs.len() as u16;
    let mut lifted: Vec<Func> = Vec::new();
    for f in funcs.iter_mut() {
        let mut env: Vec<String> = f.params.iter().map(|(n, _)| n.clone()).collect();
        lift_stmts(&mut f.body, base, &mut env, &mut lifted);
    }
    // Order: main first, then the other named funcs, then lifted lambdas.
    let mut order: Vec<Func> = Vec::new();
    if let Some(pos) = funcs.iter().position(|f| f.name == "main") { order.push(funcs.remove(pos)); }
    order.extend(funcs.into_iter());
    order.extend(lifted.into_iter());
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { if !f.name.starts_with("__lambda") { idx.insert(f.name.clone(), i as u16); } }
    // Set of generator function indices (a call to one collects its yields into a list).
    let gens: alloc::collections::BTreeSet<u16> = order.iter().enumerate().filter(|(_, f)| f.is_gen).map(|(i, _)| i as u16).collect();
    let mut pb = SPB::new();
    for f in &order {
        let params: Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        b.gens = gens.clone();
        jssa_stmts(&mut b, &f.body, &idx).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}

/// Lower a `when` arm-chain: compare the subject to each arm value; on match, evaluate the
/// arm into `out`; recurse for the next arm. The final `else` arm (None) always runs.
fn jssa_when(
    b: &mut Sb,
    subj: Reg,
    arms: &[(Option<Expr>, Expr)],
    idx: usize,
    out: Reg,
    fns: &alloc::collections::BTreeMap<String, u16>,
) -> Result<(), String> {
    if idx >= arms.len() {
        // Exhaustive sealed `when` with no `else` and no runtime match: leave the result cell
        // at its default (the compiler proved all cases covered, so this is unreachable).
        return Ok(());
    }
    let (cond, body) = &arms[idx];
    let body2 = body.clone();
    match cond {
        None => {
            // else arm: evaluate and store (no branch needed)
            let r = jssa_expr(b, &body2, fns)?;
            b.ref_set(out, r);
            Ok(())
        }
        Some(c) => {
            // `when (x) { is T -> ... }` — a type-test arm: compare subj.__type to "T".
            let eq = if let Expr::IsType(_, Ty::Struct(tn)) = c {
                let tag = b.const_str(tn);
                let ty = b.field_get(subj, "__type");
                b.bin(BinOp::Eq, ty, tag)
            } else {
                let cv = jssa_expr(b, c, fns)?;
                // equality: subj == cv  (BinOp::Eq handles int/str/bool)
                b.bin(BinOp::Eq, subj, cv)
            };
            let rest: alloc::vec::Vec<(Option<Expr>, Expr)> = arms.to_vec();
            let next = idx + 1;
            b.if_else(
                eq,
                |br| { let r = jssa_expr(br, &body2, fns).map_err(crate::ssa::SsaError::Msg)?; br.ref_set(out, r); Ok(()) },
                |br| jssa_when(br, subj, &rest, next, out, fns).map_err(crate::ssa::SsaError::Msg),
            ).map_err(|e| format!("{}", e))
        }
    }
}

/// Lower a subject-less `when { cond -> expr ... else -> expr }`: first true condition wins.
fn jssa_whencond(
    b: &mut Sb,
    arms: &[(Expr, Expr)],
    els: &Expr,
    idx: usize,
    out: Reg,
    fns: &alloc::collections::BTreeMap<String, u16>,
) -> Result<(), String> {
    if idx >= arms.len() {
        let r = jssa_expr(b, els, fns)?;
        b.ref_set(out, r);
        return Ok(());
    }
    let (cond, body) = &arms[idx];
    let cv = jssa_expr(b, cond, fns)?;
    let body2 = body.clone();
    let rest: alloc::vec::Vec<(Expr, Expr)> = arms.to_vec();
    let els2 = els.clone();
    let next = idx + 1;
    b.if_else(
        cv,
        |br| { let r = jssa_expr(br, &body2, fns).map_err(crate::ssa::SsaError::Msg)?; br.ref_set(out, r); Ok(()) },
        |br| jssa_whencond(br, &rest, &els2, next, out, fns).map_err(crate::ssa::SsaError::Msg),
    ).map_err(|e| format!("{}", e))
}

/// Apply a string method to an already-evaluated receiver register (used by safe-call).
fn jssa_method(b: &mut Sb, r: Reg, mname: &str, args: &[Expr], fns: &alloc::collections::BTreeMap<String, u16>) -> Result<Reg, String> {
    Ok(match mname {
        "len" => b.coll_op(CollOp::Len, &[r]),
        "upper" | "uppercase" => b.builtin(B::Upper, &[r], STy::Str),
        "lower" | "lowercase" => b.builtin(B::Lower, &[r], STy::Str),
        "trim" => b.builtin(B::Strip, &[r], STy::Str),
        "find" => { let a = jssa_expr(b, &args[0], fns)?; b.builtin(B::Find, &[r, a], STy::I64) }
        "replace" => { let a = jssa_expr(b, &args[0], fns)?; let c = jssa_expr(b, &args[1], fns)?; b.builtin(B::Replace, &[r, a, c], STy::Str) }
        "split" => { let a = jssa_expr(b, &args[0], fns)?; b.builtin(B::Split, &[r, a], STy::Unit) }
        "starts_with" => { let a = jssa_expr(b, &args[0], fns)?; b.builtin(B::StartsWith, &[r, a], STy::Bool) }
        "ends_with" => { let a = jssa_expr(b, &args[0], fns)?; b.builtin(B::EndsWith, &[r, a], STy::Bool) }
        "contains" => { let a = jssa_expr(b, &args[0], fns)?; let idx = b.builtin(B::Find, &[r, a], STy::I64); let zero = b.const_i64(0); b.bin(BinOp::Ge, idx, zero) }
        "substring" => { let a = jssa_expr(b, &args[0], fns)?; let c = jssa_expr(b, &args[1], fns)?; b.coll_op(CollOp::Slice, &[r, a, c]) }
        other => return Err(format!("jade ssa: unknown method {}", other)),
    })
}

/// Recursively replace `Expr::Lambda` with `Expr::ClosureFn(id, captures)`, pushing the
/// synthesized function (params = captures ++ [param]) onto `lifted`. `env` is the set of
/// variable names visible at this point (for free-variable capture).
fn lift_stmts(stmts: &mut Vec<Stmt>, base: u16, env: &mut Vec<String>, lifted: &mut Vec<Func>) {
    for st in stmts.iter_mut() { lift_stmt(st, base, env, lifted); }
}
fn lift_stmt(st: &mut Stmt, base: u16, env: &mut Vec<String>, lifted: &mut Vec<Func>) {
    match st {
        Stmt::Val { name, init, .. } => { lift_expr(init, base, env, lifted); if !env.contains(name) { env.push(name.clone()); } }
        Stmt::Assign(_, e) => lift_expr(e, base, env, lifted),
        Stmt::IndexSet(_, a, b) => { lift_expr(a, base, env, lifted); lift_expr(b, base, env, lifted); }
        Stmt::FieldSet(_, _, e) => lift_expr(e, base, env, lifted),
        Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) => lift_expr(e, base, env, lifted),
        Stmt::If { cond, then, els } => { lift_expr(cond, base, env, lifted);
            let mut e2 = env.clone(); lift_stmts(then, base, &mut e2, lifted);
            let mut e3 = env.clone(); lift_stmts(els, base, &mut e3, lifted); }
        Stmt::While { cond, body } => { lift_expr(cond, base, env, lifted); let mut e2 = env.clone(); lift_stmts(body, base, &mut e2, lifted); }
        Stmt::ForIn { var, list, body } => { lift_expr(list, base, env, lifted); let mut e2 = env.clone(); e2.push(var.clone()); lift_stmts(body, base, &mut e2, lifted); }
        Stmt::ForRange { var, lo, hi, step, body, .. } => { lift_expr(lo, base, env, lifted); lift_expr(hi, base, env, lifted); if let Some(s) = step { lift_expr(s, base, env, lifted); } let mut e2 = env.clone(); e2.push(var.clone()); lift_stmts(body, base, &mut e2, lifted); }
        Stmt::Repeat { count, body } => { lift_expr(count, base, env, lifted); let mut e2 = env.clone(); e2.push("it".to_string()); lift_stmts(body, base, &mut e2, lifted); }
        Stmt::Block(b) => lift_stmts(b, base, env, lifted),
        Stmt::Yield(e) => lift_expr(e, base, env, lifted),
        Stmt::Break | Stmt::Continue => {}
    }
}
fn lift_expr(e: &mut Expr, base: u16, env: &mut Vec<String>, lifted: &mut Vec<Func>) {
    match e {
        Expr::NamedArg(_, inner) => lift_expr(inner, base, env, lifted),
        Expr::Lambda(lam_params, body) => {
            let id = base + lifted.len() as u16;
            let lam_params = lam_params.clone();
            // inner env = outer env + the lambda params + any lets inside its body
            let mut inner_env = env.clone();
            for p in &lam_params { inner_env.push(p.clone()); }
            let mut body_expr = (**body).clone();
            lift_expr(&mut body_expr, base, &mut inner_env, lifted);
            // free variables: used in body but not a lambda param and bound in the outer scope
            let mut used: Vec<String> = Vec::new();
            collect_vars_expr(&body_expr, &mut used);
            let mut caps: Vec<String> = Vec::new();
            for u in used {
                if !lam_params.contains(&u) && env.contains(&u) && !caps.contains(&u) { caps.push(u); }
            }
            // synthesized params: captures first, then the lambda args (CallInd/2 appends them).
            let mut params: Vec<(String, Ty)> = caps.iter().map(|c| (c.clone(), Ty::Int)).collect();
            for p in &lam_params { params.push((p.clone(), Ty::Int)); }
            lifted.push(Func { name: alloc::format!("__lambda{}", id), params, ret: Ty::Int, body: alloc::vec![Stmt::Return(body_expr)], bounds: BTreeMap::new(), is_gen: false, is_async: false, defaults: Vec::new(), ext_recv: None });
            *e = Expr::ClosureFn(id, caps);
        }
        Expr::Bin(_, a, b) => { lift_expr(a, base, env, lifted); lift_expr(b, base, env, lifted); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) => lift_expr(a, base, env, lifted),
        Expr::Elvis(a, b) => { lift_expr(a, base, env, lifted); lift_expr(b, base, env, lifted); }
        Expr::StmtBlock(st, t) => { lift_stmts(st, base, env, lifted); lift_expr(t, base, env, lifted); }
        Expr::Call(_, args) => { for a in args { lift_expr(a, base, env, lifted); } }
        Expr::Await(a) => lift_expr(a, base, env, lifted),
        Expr::ResultOp(_, r, l) => { lift_expr(r, base, env, lifted); lift_expr(l, base, env, lifted); }
        Expr::TryCatch(t, v, h) => { lift_expr(t, base, env, lifted); let mut e2 = env.clone(); e2.push(v.clone()); lift_expr(h, base, &mut e2, lifted); }
        Expr::ListLit(items) => { for a in items { lift_expr(a, base, env, lifted); } }
        Expr::Index(a, b) => { lift_expr(a, base, env, lifted); lift_expr(b, base, env, lifted); }
        Expr::If(c, a, b) => { lift_expr(c, base, env, lifted); lift_expr(a, base, env, lifted); lift_expr(b, base, env, lifted); }
        Expr::When(subj, arms) => { lift_expr(subj, base, env, lifted); for (c, b) in arms { if let Some(c) = c { lift_expr(c, base, env, lifted); } lift_expr(b, base, env, lifted); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { lift_expr(c, base, env, lifted); lift_expr(b, base, env, lifted); } lift_expr(els, base, env, lifted); }
        Expr::StructLit(_, fields) => { for (_, v) in fields { lift_expr(v, base, env, lifted); } }
        Expr::Field(a, _) => lift_expr(a, base, env, lifted),
        Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { lift_expr(a, base, env, lifted); for x in args { lift_expr(x, base, env, lifted); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { lift_expr(x, base, env, lifted); } } }
        Expr::Int(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Var(_) | Expr::ClosureFn(..) | Expr::DispatchMethod(..) | Expr::EnumLit(..) => {}
    }
}

/// Collect variable names referenced in an expression (for free-variable analysis).
fn collect_vars_expr(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Var(n) => out.push(n.clone()),
        Expr::Bin(_, a, b) => { collect_vars_expr(a, out); collect_vars_expr(b, out); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) => collect_vars_expr(a, out),
        Expr::Elvis(a, b) => { collect_vars_expr(a, out); collect_vars_expr(b, out); }
        Expr::Call(n, args) => { out.push(n.clone()); for a in args { collect_vars_expr(a, out); } }
        Expr::Await(a) => collect_vars_expr(a, out),
        Expr::ResultOp(_, r, l) => { collect_vars_expr(r, out); collect_vars_expr(l, out); }
        Expr::TryCatch(t, _, h) => { collect_vars_expr(t, out); collect_vars_expr(h, out); }
        Expr::StmtBlock(st, t) => { for s in st { collect_vars_stmt(s, out); } collect_vars_expr(t, out); }
        Expr::ListLit(items) => { for a in items { collect_vars_expr(a, out); } }
        Expr::Index(a, b) => { collect_vars_expr(a, out); collect_vars_expr(b, out); }
        Expr::If(c, a, b) => { collect_vars_expr(c, out); collect_vars_expr(a, out); collect_vars_expr(b, out); }
        Expr::When(subj, arms) => { collect_vars_expr(subj, out); for (c, b) in arms { if let Some(c) = c { collect_vars_expr(c, out); } collect_vars_expr(b, out); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { collect_vars_expr(c, out); collect_vars_expr(b, out); } collect_vars_expr(els, out); }
        Expr::StructLit(_, fields) => { for (_, v) in fields { collect_vars_expr(v, out); } }
        Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { collect_vars_expr(a, out); for x in args { collect_vars_expr(x, out); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { collect_vars_expr(x, out); } if let StrPart::Name(n) = p { out.push(n.clone()); } } }
        _ => {}
    }
}

fn collect_vars_stmt(st: &Stmt, out: &mut Vec<String>) {
    match st {
        Stmt::Val { init, .. } => collect_vars_expr(init, out),
        Stmt::Assign(_, e) | Stmt::FieldSet(_, _, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) | Stmt::Yield(e) => collect_vars_expr(e, out),
        Stmt::IndexSet(n, a, b) => { out.push(n.clone()); collect_vars_expr(a, out); collect_vars_expr(b, out); }
        Stmt::If { cond, then, els } => { collect_vars_expr(cond, out); for x in then { collect_vars_stmt(x, out); } for x in els { collect_vars_stmt(x, out); } }
        Stmt::While { cond, body } | Stmt::Repeat { count: cond, body } => { collect_vars_expr(cond, out); for x in body { collect_vars_stmt(x, out); } }
        Stmt::ForIn { list, body, .. } => { collect_vars_expr(list, out); for x in body { collect_vars_stmt(x, out); } }
        Stmt::ForRange { lo, hi, step, body, .. } => { collect_vars_expr(lo, out); collect_vars_expr(hi, out); if let Some(s) = step { collect_vars_expr(s, out); } for x in body { collect_vars_stmt(x, out); } }
        Stmt::Block(b) => for x in b { collect_vars_stmt(x, out); },
        Stmt::Break | Stmt::Continue => {}
    }
}

/// Rewrite `recv.m(args)` into `Call(Struct_m, [recv, args...])` for known struct methods.
fn rewrite_struct_methods_stmts(stmts: &mut Vec<Stmt>, map: &alloc::collections::BTreeMap<String, alloc::vec::Vec<(String, String)>>) {
    for st in stmts.iter_mut() { rewrite_struct_methods_stmt(st, map); }
}
fn rewrite_struct_methods_stmt(st: &mut Stmt, map: &alloc::collections::BTreeMap<String, alloc::vec::Vec<(String, String)>>) {
    match st {
        Stmt::Val { init, .. } => rewrite_struct_methods_expr(init, map),
        Stmt::Assign(_, e) | Stmt::FieldSet(_, _, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) => rewrite_struct_methods_expr(e, map),
        Stmt::IndexSet(_, a, b) => { rewrite_struct_methods_expr(a, map); rewrite_struct_methods_expr(b, map); }
        Stmt::If { cond, then, els } => { rewrite_struct_methods_expr(cond, map); rewrite_struct_methods_stmts(then, map); rewrite_struct_methods_stmts(els, map); }
        Stmt::While { cond, body } => { rewrite_struct_methods_expr(cond, map); rewrite_struct_methods_stmts(body, map); }
        Stmt::ForIn { list, body, .. } => { rewrite_struct_methods_expr(list, map); rewrite_struct_methods_stmts(body, map); }
        Stmt::ForRange { lo, hi, step, body, .. } => { rewrite_struct_methods_expr(lo, map); rewrite_struct_methods_expr(hi, map); if let Some(s) = step { rewrite_struct_methods_expr(s, map); } rewrite_struct_methods_stmts(body, map); }
        Stmt::Repeat { count, body } => { rewrite_struct_methods_expr(count, map); rewrite_struct_methods_stmts(body, map); }
        Stmt::Block(b) => rewrite_struct_methods_stmts(b, map),
        Stmt::Yield(e) => rewrite_struct_methods_expr(e, map),
        Stmt::Break | Stmt::Continue => {}
    }
}
fn rewrite_struct_methods_expr(e: &mut Expr, map: &alloc::collections::BTreeMap<String, alloc::vec::Vec<(String, String)>>) {
    match e {
        Expr::Method(recv, m, args) => {
            rewrite_struct_methods_expr(recv, map);
            for a in args.iter_mut() { rewrite_struct_methods_expr(a, map); }
            if let Some(cands) = map.get(m).cloned() {
                let recv_e = (**recv).clone();
                if cands.len() == 1 {
                    let mut callargs = alloc::vec![recv_e];
                    callargs.extend(args.iter().cloned());
                    *e = Expr::Call(cands[0].1.clone(), callargs);
                } else {
                    // interface-style dynamic dispatch on recv.__type
                    *e = Expr::DispatchMethod(Box::new(recv_e), m.clone(), args.iter().cloned().collect(), cands);
                }
            }
        }
        Expr::Bin(_, a, b) => { rewrite_struct_methods_expr(a, map); rewrite_struct_methods_expr(b, map); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) => rewrite_struct_methods_expr(a, map),
        Expr::Elvis(a, b) => { rewrite_struct_methods_expr(a, map); rewrite_struct_methods_expr(b, map); }
        Expr::StmtBlock(st, t) => { rewrite_struct_methods_stmts(st, map); rewrite_struct_methods_expr(t, map); }
        Expr::Call(_, args) => { for a in args { rewrite_struct_methods_expr(a, map); } }
        Expr::Await(a) => rewrite_struct_methods_expr(a, map),
        Expr::ResultOp(_, r, l) => { rewrite_struct_methods_expr(r, map); rewrite_struct_methods_expr(l, map); }
        Expr::TryCatch(t, _, h) => { rewrite_struct_methods_expr(t, map); rewrite_struct_methods_expr(h, map); }
        Expr::ListLit(items) => { for a in items { rewrite_struct_methods_expr(a, map); } }
        Expr::Index(a, b) => { rewrite_struct_methods_expr(a, map); rewrite_struct_methods_expr(b, map); }
        Expr::If(c, a, b) => { rewrite_struct_methods_expr(c, map); rewrite_struct_methods_expr(a, map); rewrite_struct_methods_expr(b, map); }
        Expr::When(subj, arms) => { rewrite_struct_methods_expr(subj, map); for (c, b) in arms { if let Some(c) = c { rewrite_struct_methods_expr(c, map); } rewrite_struct_methods_expr(b, map); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { rewrite_struct_methods_expr(c, map); rewrite_struct_methods_expr(b, map); } rewrite_struct_methods_expr(els, map); }
        Expr::StructLit(_, fields) => { for (_, v) in fields { rewrite_struct_methods_expr(v, map); } }
        Expr::SafeMethod(a, _, args) => { rewrite_struct_methods_expr(a, map); for x in args { rewrite_struct_methods_expr(x, map); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { rewrite_struct_methods_expr(x, map); } } }
        _ => {}
    }
}

/// Lower an interface-style dispatch: if recv.__type == "S" call S_m(recv, args), else try next.
fn jssa_dispatch(
    b: &mut Sb,
    ty: Reg,
    recv: Reg,
    argregs: &[Reg],
    cands: &[(String, String)],
    idx: usize,
    out: Reg,
    fns: &alloc::collections::BTreeMap<String, u16>,
) -> Result<(), String> {
    if idx >= cands.len() {
        // no struct matched: raise a RUNTIME error (division by zero), matching dispatch failure
        let one = b.const_i64(1);
        let zero = b.const_i64(0);
        let _ = b.bin(BinOp::Div, one, zero);
        return Ok(());
    }
    let (sname, mangled) = &cands[idx];
    let tag = b.const_str(sname);
    let eq = b.bin(BinOp::Eq, ty, tag);
    let rest = cands.to_vec();
    let argregs2: alloc::vec::Vec<Reg> = argregs.to_vec();
    let fi = fns.get(mangled).copied().ok_or_else(|| format!("dispatch: unknown fn {}", mangled))?;
    b.if_else(
        eq,
        |br| {
            let mut callargs = alloc::vec![recv];
            callargs.extend(argregs2.iter().copied());
            let r = br.call(fi, &callargs, STy::I64);
            br.ref_set(out, r); Ok(())
        },
        |br| jssa_dispatch(br, ty, recv, &argregs2, &rest, idx + 1, out, fns).map_err(crate::ssa::SsaError::Msg),
    ).map_err(|e| format!("{}", e))
}

/// Rewrite `Enum.Variant` (an `Expr::Field(Var(Enum), Variant)`) into `Expr::EnumLit`.
type EnumMap = alloc::collections::BTreeMap<String, (alloc::vec::Vec<String>, alloc::vec::Vec<(String, alloc::vec::Vec<Expr>)>)>;
fn rewrite_enum_stmts(stmts: &mut Vec<Stmt>, enums: &EnumMap) {
    for st in stmts.iter_mut() { rewrite_enum_stmt(st, enums); }
}
fn rewrite_enum_stmt(st: &mut Stmt, enums: &EnumMap) {
    match st {
        Stmt::Val { init, .. } => rewrite_enum_expr(init, enums),
        Stmt::Assign(_, e) | Stmt::FieldSet(_, _, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) => rewrite_enum_expr(e, enums),
        Stmt::IndexSet(_, a, b) => { rewrite_enum_expr(a, enums); rewrite_enum_expr(b, enums); }
        Stmt::If { cond, then, els } => { rewrite_enum_expr(cond, enums); rewrite_enum_stmts(then, enums); rewrite_enum_stmts(els, enums); }
        Stmt::While { cond, body } => { rewrite_enum_expr(cond, enums); rewrite_enum_stmts(body, enums); }
        Stmt::Repeat { count, body } => { rewrite_enum_expr(count, enums); rewrite_enum_stmts(body, enums); }
        Stmt::ForIn { list, body, .. } => { rewrite_enum_expr(list, enums); rewrite_enum_stmts(body, enums); }
        Stmt::ForRange { lo, hi, step, body, .. } => { rewrite_enum_expr(lo, enums); rewrite_enum_expr(hi, enums); if let Some(s) = step { rewrite_enum_expr(s, enums); } rewrite_enum_stmts(body, enums); }
        Stmt::Block(b) => rewrite_enum_stmts(b, enums),
        Stmt::Yield(e) => rewrite_enum_expr(e, enums),
        Stmt::Break | Stmt::Continue => {}
    }
}
fn rewrite_enum_expr(e: &mut Expr, enums: &EnumMap) {
    match e {
        Expr::Field(recv, fname) => {
            rewrite_enum_expr(recv, enums);
            if let Expr::Var(n) = &**recv {
                if let Some((params, vs)) = enums.get(n) {
                    if let Some(idx) = vs.iter().position(|(v, _)| v == fname) {
                        let vargs = vs[idx].1.clone();
                        *e = Expr::EnumLit(n.clone(), fname.clone(), idx as i64, params.clone(), vargs);
                        return;
                    }
                }
            }
        }
        Expr::Method(recv, m, args) if (m == "values" || m == "entries") && args.is_empty() => {
            if let Expr::Var(n) = &**recv {
                if let Some((params, vs)) = enums.get(n) {
                    let items: alloc::vec::Vec<Expr> = vs.iter().enumerate().map(|(idx, (v, vargs))| Expr::EnumLit(n.clone(), v.clone(), idx as i64, params.clone(), vargs.clone())).collect();
                    *e = Expr::ListLit(items);
                    return;
                }
            }
            rewrite_enum_expr(recv, enums);
        }
        Expr::Bin(_, a, b) => { rewrite_enum_expr(a, enums); rewrite_enum_expr(b, enums); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) => rewrite_enum_expr(a, enums),
        Expr::Elvis(a, b) => { rewrite_enum_expr(a, enums); rewrite_enum_expr(b, enums); }
        Expr::StmtBlock(st, t) => { rewrite_enum_stmts(st, enums); rewrite_enum_expr(t, enums); }
        Expr::Call(_, args) => { for a in args { rewrite_enum_expr(a, enums); } }
        Expr::Await(a) => rewrite_enum_expr(a, enums),
        Expr::ResultOp(_, r, l) => { rewrite_enum_expr(r, enums); rewrite_enum_expr(l, enums); }
        Expr::TryCatch(t, _, h) => { rewrite_enum_expr(t, enums); rewrite_enum_expr(h, enums); }
        Expr::ListLit(items) => { for a in items { rewrite_enum_expr(a, enums); } }
        Expr::Index(a, b) => { rewrite_enum_expr(a, enums); rewrite_enum_expr(b, enums); }
        Expr::If(c, a, b) => { rewrite_enum_expr(c, enums); rewrite_enum_expr(a, enums); rewrite_enum_expr(b, enums); }
        Expr::When(subj, arms) => { rewrite_enum_expr(subj, enums); for (c, b) in arms { if let Some(c) = c { rewrite_enum_expr(c, enums); } rewrite_enum_expr(b, enums); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { rewrite_enum_expr(c, enums); rewrite_enum_expr(b, enums); } rewrite_enum_expr(els, enums); }
        Expr::StructLit(_, fields) => { for (_, v) in fields { rewrite_enum_expr(v, enums); } }
        Expr::Method(a, _, args) | Expr::SafeMethod(a, _, args) => { rewrite_enum_expr(a, enums); for x in args { rewrite_enum_expr(x, enums); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { rewrite_enum_expr(x, enums); } } }
        Expr::Lambda(_, body) => rewrite_enum_expr(body, enums),
        _ => {}
    }
}

/// Rewrite positional data-class construction `Call(DataClass, [a,b,...])` into a StructLit.
fn rewrite_data_calls_stmts(stmts: &mut Vec<Stmt>, dc: &alloc::collections::BTreeMap<String, alloc::vec::Vec<(String, Ty)>>) {
    for st in stmts.iter_mut() { rewrite_data_calls_stmt(st, dc); }
}
fn rewrite_data_calls_stmt(st: &mut Stmt, dc: &alloc::collections::BTreeMap<String, alloc::vec::Vec<(String, Ty)>>) {
    match st {
        Stmt::Val { init, .. } => rewrite_data_calls_expr(init, dc),
        Stmt::Assign(_, e) | Stmt::FieldSet(_, _, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::ExprStmt(e) => rewrite_data_calls_expr(e, dc),
        Stmt::IndexSet(_, a, b) => { rewrite_data_calls_expr(a, dc); rewrite_data_calls_expr(b, dc); }
        Stmt::If { cond, then, els } => { rewrite_data_calls_expr(cond, dc); rewrite_data_calls_stmts(then, dc); rewrite_data_calls_stmts(els, dc); }
        Stmt::While { cond, body } => { rewrite_data_calls_expr(cond, dc); rewrite_data_calls_stmts(body, dc); }
        Stmt::Repeat { count, body } => { rewrite_data_calls_expr(count, dc); rewrite_data_calls_stmts(body, dc); }
        Stmt::ForIn { list, body, .. } => { rewrite_data_calls_expr(list, dc); rewrite_data_calls_stmts(body, dc); }
        Stmt::ForRange { lo, hi, step, body, .. } => { rewrite_data_calls_expr(lo, dc); rewrite_data_calls_expr(hi, dc); if let Some(s) = step { rewrite_data_calls_expr(s, dc); } rewrite_data_calls_stmts(body, dc); }
        Stmt::Block(b) => rewrite_data_calls_stmts(b, dc),
        Stmt::Yield(e) => rewrite_data_calls_expr(e, dc),
        Stmt::Break | Stmt::Continue => {}
    }
}
fn rewrite_data_calls_expr(e: &mut Expr, dc: &alloc::collections::BTreeMap<String, alloc::vec::Vec<(String, Ty)>>) {
    // Recurse first.
    match e {
        Expr::Bin(_, a, b) => { rewrite_data_calls_expr(a, dc); rewrite_data_calls_expr(b, dc); }
        Expr::Neg(a) | Expr::Not(a) | Expr::Ok(a) | Expr::Err(a) | Expr::Try(a) | Expr::IsType(a, _) | Expr::Field(a, _) => rewrite_data_calls_expr(a, dc),
        Expr::Elvis(a, b) => { rewrite_data_calls_expr(a, dc); rewrite_data_calls_expr(b, dc); }
        Expr::StmtBlock(st, t) => { rewrite_data_calls_stmts(st, dc); rewrite_data_calls_expr(t, dc); }
        Expr::Call(n, args) => {
            for a in args.iter_mut() { rewrite_data_calls_expr(a, dc); }
            if let Some(fields) = dc.get(n) {
                if fields.len() == args.len() {
                    let lit: alloc::vec::Vec<(String, Expr)> = fields.iter().map(|(f, _)| f.clone()).zip(args.iter().cloned()).collect();
                    let cname = n.clone();
                    *e = Expr::StructLit(cname, lit);
                    return;
                }
            }
        }
        Expr::ListLit(items) => { for a in items { rewrite_data_calls_expr(a, dc); } }
        Expr::Index(a, b) => { rewrite_data_calls_expr(a, dc); rewrite_data_calls_expr(b, dc); }
        Expr::If(c, a, b) => { rewrite_data_calls_expr(c, dc); rewrite_data_calls_expr(a, dc); rewrite_data_calls_expr(b, dc); }
        Expr::When(subj, arms) => { rewrite_data_calls_expr(subj, dc); for (c, b) in arms { if let Some(c) = c { rewrite_data_calls_expr(c, dc); } rewrite_data_calls_expr(b, dc); } }
        Expr::WhenCond(arms, els) => { for (c, b) in arms { rewrite_data_calls_expr(c, dc); rewrite_data_calls_expr(b, dc); } rewrite_data_calls_expr(els, dc); }
        Expr::StructLit(_, fields) => { for (_, v) in fields { rewrite_data_calls_expr(v, dc); } }
        Expr::Method(a, mname, args) => {
            rewrite_data_calls_expr(a, dc);
            for x in args.iter_mut() { rewrite_data_calls_expr(x, dc); }
            if mname == "copy" {
                // Determine the receiver's data-class from the fields, if statically known.
                // Build Name { f: given_or_self.field, ... }. Named args override by name;
                // positional args fill fields in order.
                if let Expr::Var(rv) = &**a {
                    let _ = rv;
                }
                // Try to find a data class whose field count matches a positional copy; else
                // use named args only. We need the type — search dc for a match by name when
                // the receiver is a known typed variable is unavailable here, so use named
                // argument structure: `copy(x=.., y=..)`.
                let mut named: alloc::vec::Vec<(String, Expr)> = alloc::vec::Vec::new();
                let mut any_named = false;
                for arg in args.iter() {
                    if let Expr::NamedArg(n, v) = arg { any_named = true; named.push((n.clone(), (**v).clone())); }
                }
                if any_named {
                    // find the data class by trying each; pick one whose fields include all named keys
                    let keys: alloc::vec::Vec<&String> = named.iter().map(|(n, _)| n).collect();
                    let mut chosen: Option<alloc::vec::Vec<(String, Ty)>> = None;
                    for (_, fields) in dc.iter() {
                        if keys.iter().all(|k| fields.iter().any(|(f, _)| f == *k)) { chosen = Some(fields.clone()); break; }
                    }
                    if let Some(fields) = chosen {
                        let recv_e = (**a).clone();
                        let cls = dc.iter().find(|(_, f)| f.len() == fields.len()).map(|(n, _)| n.clone());
                        let mut lit: alloc::vec::Vec<(String, Expr)> = alloc::vec::Vec::new();
                        for (f, _) in &fields {
                            let val = named.iter().find(|(n, _)| n == f).map(|(_, v)| v.clone())
                                .unwrap_or_else(|| Expr::Field(Box::new(recv_e.clone()), f.clone()));
                            lit.push((f.clone(), val));
                        }
                        let cname = cls.unwrap_or_else(|| "copy".to_string());
                        *e = Expr::StructLit(cname, lit);
                        return;
                    }
                }
                // copy() with no args: identity
                if args.is_empty() {
                    let recv = (**a).clone();
                    *e = recv;
                }
            }
        }
        Expr::SafeMethod(a, _, args) => { rewrite_data_calls_expr(a, dc); for x in args { rewrite_data_calls_expr(x, dc); } }
        Expr::Interp(parts) => { for p in parts { if let StrPart::Expr(x) = p { rewrite_data_calls_expr(x, dc); } } }
        Expr::Lambda(_, body) => rewrite_data_calls_expr(body, dc),
        _ => {}
    }
}
