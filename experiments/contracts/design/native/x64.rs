//! Linux x86-64 backend for the checked ownership plan.
//!
//! Each binding lives in a frame slot. Scalars and buffer descriptor pointers
//! occupy one word. Records are inline, laid out in declaration order.
//! Enums are inline too, with a tag followed by the active payload. Rue
//! functions take (RDI = result slot, RSI = array of argument slot pointers).
//! Each parameter is copied into its own frame on entry. A transfer needs no
//! flag or allocation at runtime: subsequent uses and cleanup belong to the
//! destination in the checked plan. Runtime calls use the SysV ABI.

#[path = "x64/code.rs"]
mod code;
#[path = "x64/layout.rs"]
mod layout;

use crate::ir::{Function, Local, Op, Program};
use code::{Code, Label, Reg::*};
use layout::{Layout, FRAME_LIMIT};
use std::collections::BTreeMap;

/// Return the complete text segment, starting with Linux process entry code.
/// Input is the compiler's checked program. The native path has no IR reader.
pub fn emit(p: &Program, kernel: Option<&crate::kernel::Kernel>) -> Result<Vec<u8>, String> {
    let main = p
        .functions
        .iter()
        .find(|f| f.name == "main")
        .ok_or("missing main")?;
    if main.result != "u64" || main.params.len() > 1 {
        return Err("invalid main signature".into());
    }
    let mut code = Code::default();
    // A bound SysV leaf starts at the beginning of .text, immediately
    // before process entry. All calls to its Rue declaration target it.
    let leaf = code.label();
    code.bind(leaf);
    if let Some(k) = kernel {
        code.raw(&k.bytes);
    }
    let main_label = code.label();
    entry(&mut code, main_label, !main.params.is_empty());
    let layout = Layout::build(p, &mut code)?;
    let mut functions = BTreeMap::new();
    for f in &p.functions {
        if kernel.is_some_and(|k| k.name == f.name) {
            functions.insert(
                f.name.clone(),
                Target {
                    label: leaf,
                    stack: 8,
                    arity: 4,
                    sysv: true,
                },
            );
            continue;
        }
        let label = if f.name == "main" {
            main_label
        } else {
            code.label()
        };
        code.bind(label);
        let stack = compile(&mut code, &layout, &functions, f)
            .map_err(|e| format!("in {}: {e}", f.name))?;
        functions.insert(
            f.name.clone(),
            Target {
                label,
                stack,
                arity: f.params.len(),
                sysv: false,
            },
        );
    }
    code.finish()
}

fn entry(code: &mut Code, main: Label, input: bool) {
    // The Linux process stack starts aligned to 16 bytes. Reserve space for
    // the result, an optional input descriptor pointer and its address.
    code.raw(&[0x48, 0x89, 0xe5]); // mov rbp, rsp
    code.raw(&[0x48, 0x83, 0xec, 32]); // sub rsp, 32
    if input {
        code.helper("input");
        code.store(-16, Rax);
        code.addr(Rax, -16);
        code.store(-24, Rax);
        code.addr(Rsi, -24);
    }
    code.addr(Rdi, -8);
    code.call(main);
    code.load(Rdi, -8);
    code.helper("finish");
    code.raw(&[0x0f, 0x0b]); // ud2 if finish returns
}

struct Target {
    label: Label,
    stack: i32,
    arity: usize,
    sysv: bool,
}

#[derive(Clone, Copy)]
struct Slot {
    offset: i32,
    width: i32,
}

struct Frame<'a> {
    f: &'a Function,
    layout: &'a Layout,
    functions: &'a BTreeMap<String, Target>,
    slots: Vec<Slot>,
    used: i32,
    outgoing: i32,
    callee_stack: i32,
}

fn compile(
    code: &mut Code,
    layout: &Layout,
    functions: &BTreeMap<String, Target>,
    f: &Function,
) -> Result<i32, String> {
    let mut frame = Frame {
        f,
        layout,
        functions,
        slots: Vec::new(),
        used: 8, // [rbp - 8] saves the caller's result pointer
        outgoing: 0,
        callee_stack: 0,
    };
    for ty in &f.locals {
        let width = layout.shape(ty)?.width;
        let offset = frame.reserve(width)?;
        frame.slots.push(Slot { offset, width });
    }

    code.raw(&[0x55, 0x48, 0x89, 0xe5]); // push rbp; mov rbp, rsp
    code.raw(&[0x48, 0x81, 0xec]); // sub rsp, frame size (patched below)
    let prologue = code.hole();
    code.store(-8, Rdi);
    if !f.params.is_empty() {
        code.raw(&[0x49, 0x89, 0xf0]); // mov r8, rsi
        for (i, &(_, id, _)) in f.params.iter().enumerate() {
            let dst = frame.slot(id)?;
            code.raw(&[0x49, 0x8b, 0xb0]); // mov rsi, [r8 + 8*i]
            code.disp(arg_offset(i)?);
            code.addr(Rdi, dst.offset);
            code.copy_words(dst.width);
        }
    }
    frame.block(code, &f.body)?;
    code.raw(&[0x0f, 0x0b]); // a checked function must return on every path

    let size = (frame.used + frame.outgoing + 15) & !15;
    // The checked call graph is acyclic. Count the return address and
    // saved RBP at each step as well as the largest nested Rue call.
    let stack = size + 16 + frame.callee_stack;
    if stack > FRAME_LIMIT {
        return Err("Rue call chain exceeds 4 MiB".into());
    }
    code.patch(prologue, size);
    Ok(stack)
}

fn arg_offset(i: usize) -> Result<i32, String> {
    if i > (FRAME_LIMIT / 8) as usize {
        return Err("too many arguments".into());
    }
    Ok(8 * i as i32)
}

impl Frame<'_> {
    fn reserve(&mut self, width: i32) -> Result<i32, String> {
        self.used += width;
        if self.used > FRAME_LIMIT {
            return Err("local storage exceeds 4 MiB".into());
        }
        Ok(-self.used)
    }

    fn slot(&self, id: Local) -> Result<Slot, String> {
        self.slots
            .get(id)
            .copied()
            .ok_or_else(|| format!("unknown local {id}"))
    }

    fn offset(&self, id: Local) -> Result<i32, String> {
        Ok(self.slot(id)?.offset)
    }

    fn call(
        &mut self,
        code: &mut Code,
        dst: Local,
        name: &str,
        args: &[Local],
    ) -> Result<(), String> {
        let target = self
            .functions
            .get(name)
            .ok_or_else(|| format!("undeclared or recursive call to {name}"))?;
        if args.len() != target.arity {
            return Err(format!("argument count mismatch for {name}"));
        }
        if target.sysv {
            self.callee_stack = self.callee_stack.max(target.stack);
            for (id, reg) in args.iter().zip([Rdi, Rsi, Rdx, Rcx]) {
                code.load(reg, self.offset(*id)?);
            }
            code.call(target.label);
            code.store(self.offset(dst)?, Rax);
            return Ok(());
        }
        // Reuse one array at the bottom of the frame for every call.
        self.outgoing = self.outgoing.max(arg_offset(args.len())?);
        self.callee_stack = self.callee_stack.max(target.stack);
        for (i, &id) in args.iter().enumerate() {
            code.addr(Rax, self.offset(id)?);
            code.raw(&[0x48, 0x89, 0x84, 0x24]); // mov [rsp + 8*i], rax
            code.disp(arg_offset(i)?);
        }
        code.raw(&[0x48, 0x89, 0xe6]); // mov rsi, rsp
        code.addr(Rdi, self.offset(dst)?);
        code.call(target.label);
        Ok(())
    }

    fn block(&mut self, code: &mut Code, body: &[Op]) -> Result<(), String> {
        for op in body {
            match *op {
                Op::Lit(d, n) => {
                    code.number(n);
                    code.store(self.offset(d)?, Rax);
                }
                Op::New(d) => {
                    let dst = self.offset(d)?;
                    let elem = self.layout.element(&self.f.locals[d])?;
                    code.raw(&[0xbf]); // mov edi, width in bytes
                    code.disp(elem.width);
                    if let Some(cb) = elem.drop {
                        code.rel(&[0x48, 0x8d, 0x35], cb); // lea rsi, [rip + cb]
                    } else {
                        code.raw(&[0x31, 0xf6]); // xor esi, esi
                    }
                    code.helper("create");
                    code.store(dst, Rax);
                }
                Op::Copy(d, x) | Op::Move(d, x) | Op::Set(d, x) => {
                    let dst = self.slot(d)?;
                    code.copy(dst.offset, self.offset(x)?, dst.width);
                }
                Op::Pack(d, ref args) => {
                    let dst = self.offset(d)?;
                    let fields = self.layout.offsets(&self.f.locals[d])?;
                    if fields.len() != args.len() {
                        return Err("record field count mismatch".into());
                    }
                    for (&off, &arg) in fields.iter().zip(args) {
                        let src = self.slot(arg)?;
                        code.copy(dst + off, src.offset, src.width);
                    }
                }
                Op::Variant(d, tag, payload) => {
                    let dst = self.slot(d)?;
                    code.number(tag as u64);
                    code.store(dst.offset, Rax);
                    let mut used = 8;
                    if let Some(arg) = payload {
                        let src = self.slot(arg)?;
                        code.copy(dst.offset + used, src.offset, src.width);
                        used += src.width;
                    }
                    // Whole-value copies can escape the frame. Never include
                    // leftover data from another call or a previous iteration.
                    if dst.width > used {
                        code.addr(Rdi, dst.offset + used);
                        code.raw(&[0x31, 0xc0, 0xb9]); // xor eax,eax; mov ecx,words
                        code.disp((dst.width - used) / 8);
                        code.raw(&[0xf3, 0x48, 0xab]); // rep stosq
                    }
                }
                Op::Case(x, ref arms) => {
                    let done = code.label();
                    let src = self.offset(x)?;
                    code.addr(Rdi, src);
                    for arm in arms {
                        let next = code.label();
                        code.skip_unless_tag(arm.tag, next);
                        if let Some(id) = arm.binder {
                            let dst = self.slot(id)?;
                            code.copy(dst.offset, src + 8, dst.width);
                        }
                        self.block(code, &arm.body)?;
                        code.rel(&[0xe9], done);
                        code.bind(next);
                    }
                    code.raw(&[0x0f, 0x0b]); // exhaustive, no valid tag can fall through
                    code.bind(done);
                }
                Op::Get(d, x, ref field) => {
                    let dst = self.slot(d)?;
                    let src = self.offset(x)? + self.layout.field(&self.f.locals[x], field)?;
                    code.copy(dst.offset, src, dst.width);
                }
                Op::Len(d, x) => {
                    code.load(Rax, self.offset(x)?);
                    code.raw(&[0x48, 0x8b, 0]); // mov rax, [rax] (descriptor.len)
                    code.store(self.offset(d)?, Rax);
                }
                Op::At(d, x, i) | Op::Remove(d, x, i) => {
                    let dst = self.slot(d)?;
                    code.load(Rdi, self.offset(x)?);
                    code.load(Rsi, self.offset(i)?);
                    if matches!(op, Op::Remove(..)) {
                        code.addr(Rdx, dst.offset);
                        code.helper("take");
                    } else {
                        code.helper("at");
                        code.raw(&[0x48, 0x89, 0xc6]); // mov rsi, rax
                        code.addr(Rdi, dst.offset);
                        code.copy_words(dst.width);
                    }
                }
                Op::Bin(d, ref operator, x, y) => {
                    code.load(Rax, self.offset(x)?);
                    code.load(Rcx, self.offset(y)?);
                    code.binary(operator)?;
                    code.store(self.offset(d)?, Rax);
                }
                Op::Call(d, ref name, ref args, _) => self.call(code, d, name, args)?,
                Op::Push(x, y) => {
                    code.load(Rdi, self.offset(x)?);
                    code.addr(Rsi, self.offset(y)?);
                    code.helper("push");
                }
                Op::Put(x, i, y) => {
                    code.load(Rdi, self.offset(x)?);
                    code.load(Rsi, self.offset(i)?);
                    code.addr(Rdx, self.offset(y)?);
                    code.helper("put");
                }
                Op::Out(x, _) => {
                    code.load(Rdi, self.offset(x)?);
                    code.helper("out");
                }
                Op::Drop(x) => {
                    code.addr(Rdi, self.offset(x)?);
                    let ty = &self.f.locals[x];
                    let callback = self
                        .layout
                        .shape(ty)?
                        .drop
                        .ok_or_else(|| format!("cannot drop {ty}"))?;
                    code.call(callback);
                }
                Op::Scope(ref block) => self.block(code, block)?,
                Op::If(c, ref yes, ref no) => {
                    let otherwise = code.label();
                    code.load(Rax, self.offset(c)?);
                    code.raw(&[0x48, 0x85, 0xc0]); // test rax, rax
                    code.rel(&[0x0f, 0x84], otherwise); // jz
                    self.block(code, yes)?;
                    if no.is_empty() {
                        code.bind(otherwise);
                    } else {
                        let done = code.label();
                        code.rel(&[0xe9], done); // jmp
                        code.bind(otherwise);
                        self.block(code, no)?;
                        code.bind(done);
                    }
                }
                Op::For(index, lo, hi, ref body) => {
                    let start = code.label();
                    let done = code.label();
                    let counter = self.offset(index)?;
                    // The high bound may be reassigned inside the body. Only
                    // the original value determines the number of iterations.
                    let stop = self.reserve(8)?;
                    code.copy(stop, self.offset(hi)?, 8);
                    code.copy(counter, self.offset(lo)?, 8);
                    code.bind(start);
                    code.load(Rax, counter);
                    code.load(Rcx, stop);
                    code.raw(&[0x48, 0x39, 0xc8]); // cmp rax, rcx
                    code.rel(&[0x0f, 0x83], done); // jae
                    self.block(code, body)?;
                    // The loop index is read-only and strictly less than
                    // the exclusive u64 bound, so this cannot wrap.
                    code.raw(&[0x48, 0xff, 0x85]); // inc qword [rbp + counter]
                    code.disp(counter);
                    code.rel(&[0xe9], start); // jmp
                    code.bind(done);
                }
                Op::Ret(x) => {
                    let src = self.slot(x)?;
                    code.load(Rdi, -8);
                    code.addr(Rsi, src.offset);
                    code.copy_words(src.width);
                    code.raw(&[0xc9, 0xc3]); // leave; ret
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Data, Enum, Record};

    fn pair(name: &str, left: &str, right: &str) -> Data {
        Data::Record(Record {
            name: name.into(),
            fields: vec![("x".into(), left.into()), ("y".into(), right.into())],
            invariants: vec![],
        })
    }

    #[test]
    fn nested_values_are_inline_and_buffers_use_one_pointer() {
        let mut p = Program::default();
        p.types.push(pair("Event", "u64", "bool"));
        p.types.push(pair("Track", "Event", "Buffer<Event>"));
        p.types.push(pair("Mix", "Track", "Track"));
        let layout = Layout::build(&p, &mut Code::default()).unwrap();
        assert_eq!(layout.offsets("Track").unwrap(), &[0, 16]);
        assert_eq!(layout.field("Mix", "y").unwrap(), 24);
        assert_eq!(layout.element("Buffer<Mix>").unwrap().width, 48);
        assert!(layout.shape("Event").unwrap().drop.is_none());
        assert!(layout.shape("Mix").unwrap().drop.is_some());
        assert!(layout.shape("[Mix]").unwrap().drop.is_none());
    }

    #[test]
    fn enum_slots_reserve_one_tag_and_only_the_largest_payload() {
        let mut p = Program::default();
        let choice = |name: &str, variants: &[(&str, Option<&str>)]| {
            Data::Enum(Enum {
                name: name.into(),
                variants: variants
                    .iter()
                    .map(|&(tag, t)| (tag.into(), t.map(String::from)))
                    .collect(),
            })
        };
        p.types
            .push(choice("Side", &[("Left", None), ("Right", None)]));
        p.types.push(pair("Track", "Side", "Buffer<u64>"));
        p.types.push(choice(
            "Result",
            &[
                ("Ok", Some("Track")),
                ("Error", Some("u64")),
                ("Empty", None),
            ],
        ));
        p.types.push(choice(
            "Option",
            &[("Some", Some("Result")), ("None", None)],
        ));
        p.types.push(pair("Packet", "Option", "Side"));
        let layout = Layout::build(&p, &mut Code::default()).unwrap();
        assert_eq!(layout.shape("Side").unwrap().width, 8);
        assert!(layout.shape("Side").unwrap().drop.is_none());
        assert_eq!(layout.shape("Result").unwrap().width, 24);
        assert!(layout.shape("Result").unwrap().drop.is_some());
        assert_eq!(layout.field("Packet", "y").unwrap(), 32);
        assert!(layout.element("Buffer<Packet>").unwrap().drop.is_some());
    }

    #[test]
    fn frame_budget_covers_nested_calls() {
        let mut p = Program::default();
        let mut ty = "u64".to_string();
        // Double the record size 18 times, from 8 bytes to 2 MiB.
        for i in 1..=18 {
            let name = format!("T{i}");
            p.types.push(pair(&name, &ty, &ty));
            ty = name;
        }
        let f = Function {
            name: "inner".into(),
            module: "Test".into(),
            public: false,
            no_panic: false,
            grants: vec![],
            params: vec![("value".into(), 0, ty.clone())],
            locals: vec![ty, "u64".into()],
            result: "u64".into(),
            body: vec![Op::Lit(1, 5), Op::Ret(1)],
        };
        let mut code = Code::default();
        let layout = Layout::build(&p, &mut code).unwrap();
        let mut targets = BTreeMap::new();
        let label = code.label();
        code.bind(label);
        let stack = compile(&mut code, &layout, &targets, &f).unwrap();
        targets.insert(
            f.name.clone(),
            Target {
                label,
                stack,
                arity: 1,
                sysv: false,
            },
        );
        let g = Function {
            name: "outer".into(),
            body: vec![Op::Call(1, "inner".into(), vec![0], None), Op::Ret(1)],
            ..f
        };
        let err = compile(&mut code, &layout, &targets, &g).unwrap_err();
        assert!(err.contains("call chain"));
    }
}
