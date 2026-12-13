//! Surface tree. Locations are diagnostic strings (file:line:column).
use crate::ir::{Enum, Record, Ty};
#[derive(Clone, Debug)]
pub struct Module {
    pub name: String,
    pub uses: Vec<String>,
    pub decls: Vec<Decl>,
}
#[derive(Clone, Debug)]
pub struct Decl {
    pub at: String,
    pub public: bool,
    pub kind: Kind,
}
#[derive(Clone, Debug)]
pub enum Kind {
    Range(String, u64, u64),
    Enum(Enum),
    Struct(Record, bool),             // opaque
    Capability(String, String, bool), // name, method, output
    Fn(FnDecl),
}
#[derive(Clone, Debug)]
pub struct FnDecl {
    pub name: String,
    pub bang: bool,
    pub params: Vec<(String, String, Ty)>,
    pub result: Ty,
    pub safe: bool,
    pub body: Vec<Stmt>,
}
#[derive(Clone, Debug)]
pub struct Pattern {
    pub at: String,
    pub ty: Ty,
    pub variant: String,
    pub binder: Option<String>,
    pub body: Vec<Stmt>,
}
#[derive(Clone, Debug)]
pub struct Stmt {
    pub at: String,
    pub kind: S,
}
#[derive(Clone, Debug)]
pub enum S {
    Let(String, bool, Option<Ty>, Expr),
    Assign(String, Expr),
    Effect(String, String, Vec<Expr>),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    Match(Expr, Vec<Pattern>),
    For(String, Expr, Expr, Vec<Stmt>),
    Each(String, String, Expr, Vec<Stmt>), // name, mode, source, body
    Return(Expr),
}
#[derive(Clone, Debug)]
pub struct Expr {
    pub at: String,
    pub kind: E,
}
#[derive(Clone, Debug)]
pub enum E {
    Lit(u64, Ty),
    Name(String),
    Empty,
    Move(String),
    Pack(String, Vec<(String, Expr)>),
    Variant(Ty, String, Option<Box<Expr>>),
    Call(String, bool, Vec<(String, Expr)>), // mode, expr / Name for using
    Service(Box<Expr>, String, Box<Expr>),
    Field(Box<Expr>, String),
    Len(Box<Expr>),
    At(Box<Expr>, Box<Expr>),
    Remove(Box<Expr>, Box<Expr>),
    Bin(String, Box<Expr>, Box<Expr>),
}
