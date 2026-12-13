//! Typed plan shared by the native emitter and the independent Lean checker.
//! A Local is an index into Function.locals. Branches declare disjoint locals.
pub type Local = usize;
pub type Ty = String;
pub type Block = Vec<Op>;
#[derive(Clone, Debug)]
pub enum Op {
    Lit(Local, u64),
    New(Local),
    Copy(Local, Local),
    Move(Local, Local),
    Pack(Local, Vec<Local>),
    Variant(Local, usize, Option<Local>),
    Case(Local, Vec<Arm>),
    Get(Local, Local, String),
    Len(Local, Local),
    At(Local, Local, Local),
    Remove(Local, Local, Local),
    Bin(Local, String, Local, Local),
    // The last field identifies a query capability, absent on ordinary calls.
    Call(Local, String, Vec<Local>, Option<String>),
    Set(Local, Local),
    Push(Local, Local),
    Put(Local, Local, Local),
    Out(Local, String),
    Drop(Local),
    If(Local, Block, Block),
    For(Local, Local, Local, Block),
    Scope(Block),
    Ret(Local),
}
#[derive(Clone, Debug)]
pub struct Arm {
    // Declaration index, independent of the order of arms in the match.
    pub tag: usize,
    pub binder: Option<Local>,
    pub body: Block,
}
#[derive(Clone, Debug)]
pub struct Function {
    pub name: String,
    pub module: String,
    pub public: bool,
    pub no_panic: bool,
    pub grants: Vec<Ty>, // ordered "using" parameters, erased at runtime
    pub params: Vec<(String, Local, Ty)>, // "borrow" or "value", id, type
    pub result: Ty,
    pub locals: Vec<Ty>,
    pub body: Block,
}
#[derive(Clone, Debug)]
pub struct Record {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
    pub invariants: Vec<(String, String, String)>,
}
#[derive(Clone, Debug)]
pub struct Enum {
    pub name: String,
    pub variants: Vec<(String, Option<Ty>)>,
}
#[derive(Clone, Debug)]
pub enum Data {
    Record(Record),
    Enum(Enum),
}
#[derive(Clone, Debug)]
pub enum Capability {
    Output(String),
    // An unused query need not have a linked provider.
    Query(String, Option<String>),
}
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub types: Vec<Data>, // records and enums in dependency order
    pub ranges: Vec<(String, u64, u64)>,
    pub capabilities: Vec<Capability>,
    pub functions: Vec<Function>, // entry is "main"
}
