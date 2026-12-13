//! Small encoder for the instruction forms used by the ownership backend.
//! Code, callbacks and runtime share one text segment. Every reference uses
//! the displacement from the end of its own instruction.

use crate::runtime;
use std::collections::BTreeMap;

#[derive(Debug, Copy, Clone)]
pub(super) struct Label(usize);

#[derive(Debug, Copy, Clone)]
pub(super) enum Reg {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rsi = 6,
    Rdi = 7,
}

#[derive(Default)]
pub(super) struct Code {
    bytes: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, Label)>,
    symbols: BTreeMap<&'static str, Label>,
}

impl Code {
    pub fn raw(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    pub fn disp(&mut self, offset: i32) {
        self.raw(&offset.to_le_bytes());
    }

    pub fn hole(&mut self) -> usize {
        let i = self.bytes.len();
        self.disp(0);
        i
    }

    pub fn patch(&mut self, i: usize, offset: i32) {
        self.bytes[i..i + 4].copy_from_slice(&offset.to_le_bytes());
    }

    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() - 1)
    }

    pub fn bind(&mut self, l: Label) {
        debug_assert!(self.labels[l.0].is_none());
        self.labels[l.0] = Some(self.bytes.len());
    }

    pub fn symbol(&mut self, name: &'static str) -> Label {
        if let Some(&l) = self.symbols.get(name) {
            return l;
        }
        let l = self.label();
        self.symbols.insert(name, l);
        l
    }

    pub fn rel(&mut self, opcode: &[u8], target: Label) {
        self.raw(opcode);
        let i = self.hole();
        self.fixups.push((i, target));
    }

    pub fn call(&mut self, target: Label) {
        self.rel(&[0xe8], target);
    }

    pub fn helper(&mut self, name: &'static str) {
        let target = self.symbol(name);
        self.call(target);
    }

    // [rbp + disp32]. Restrict to low registers so the REX byte stays 0x48.
    fn frame(&mut self, opcode: u8, reg: Reg, offset: i32) {
        self.raw(&[0x48, opcode, 0x85 | ((reg as u8) << 3)]);
        self.disp(offset);
    }

    pub fn load(&mut self, reg: Reg, src: i32) {
        self.frame(0x8b, reg, src);
    }

    pub fn store(&mut self, dst: i32, reg: Reg) {
        self.frame(0x89, reg, dst);
    }

    pub fn addr(&mut self, reg: Reg, src: i32) {
        self.frame(0x8d, reg, src);
    }

    pub fn number(&mut self, n: u64) {
        self.raw(&[0x48, 0xb8]); // movabs rax, n
        self.raw(&n.to_le_bytes());
    }

    /// Compare a discriminant stored at the front of the value at RDI.
    /// On a mismatch preserve that pointer for the next test.
    pub fn skip_unless_tag(&mut self, tag: usize, next: Label) {
        self.number(tag as u64);
        self.raw(&[0x48, 0x39, 0x07]); // cmp [rdi], rax
        self.rel(&[0x0f, 0x85], next); // jne
    }

    // RDI is the destination, RSI the source. Runtime and generated functions
    // preserve the SysV direction flag convention (DF clear).
    pub fn copy_words(&mut self, size: i32) {
        debug_assert!(size > 0 && size % 8 == 0);
        if size == 8 {
            self.raw(&[0x48, 0xa5]); // movsq
        } else {
            self.raw(&[0xb9]); // mov ecx, size / 8
            self.disp(size / 8);
            self.raw(&[0xf3, 0x48, 0xa5]); // rep movsq
        }
    }

    pub fn copy(&mut self, dst: i32, src: i32, size: i32) {
        if size == 8 {
            self.load(Reg::Rax, src);
            self.store(dst, Reg::Rax);
        } else {
            self.addr(Reg::Rdi, dst);
            self.addr(Reg::Rsi, src);
            self.copy_words(size);
        }
    }

    /// Unsigned operands in RAX and RCX, result in RAX. Carry signals
    /// overflow on add and mul, or underflow on sub. Zero extension of
    /// the dividend prevents quotient overflow on unsigned division.
    pub fn binary(&mut self, op: &str) -> Result<(), String> {
        let trap = self.symbol("trap");
        match op {
            "+" | "-" | "*" => {
                self.raw(match op {
                    "+" => &[0x48, 0x01, 0xc8], // add rax, rcx
                    "-" => &[0x48, 0x29, 0xc8], // sub rax, rcx
                    _ => &[0x48, 0xf7, 0xe1],   // mul rcx
                });
                self.rel(&[0x0f, 0x82], trap); // jc
            }
            "/" | "%" => {
                self.raw(&[0x48, 0x85, 0xc9]); // test rcx, rcx
                self.rel(&[0x0f, 0x84], trap); // jz
                self.raw(&[0x31, 0xd2, 0x48, 0xf7, 0xf1]); // xor edx, edx; div rcx
                if op == "%" {
                    self.raw(&[0x48, 0x89, 0xd0]); // mov rax, rdx
                }
            }
            _ => {
                let condition = match op {
                    "<" => 0x92,  // setb
                    ">=" => 0x93, // setae
                    "==" => 0x94, // sete
                    "!=" => 0x95, // setne
                    "<=" => 0x96, // setbe
                    ">" => 0x97,  // seta
                    _ => return Err(format!("unknown binary operator {op}")),
                };
                self.raw(&[0x48, 0x39, 0xc8]); // cmp rax, rcx
                self.raw(&[0x0f, condition, 0xc0, 0x0f, 0xb6, 0xc0]); // setcc al; movzx eax, al
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        for (name, label) in self.symbols {
            let offset = runtime::symbol(name);
            if offset >= runtime::CODE.len() {
                return Err(format!("invalid address for runtime routine {name}"));
            }
            self.labels[label.0] = Some(self.bytes.len() + offset);
        }
        for (i, label) in self.fixups {
            let target = self.labels[label.0].ok_or("unresolved x86-64 label")?;
            let rel = i32::try_from(target as i64 - (i + 4) as i64)
                .map_err(|_| "x86-64 relative address out of range")?;
            self.bytes[i..i + 4].copy_from_slice(&rel.to_le_bytes());
        }
        self.bytes.extend_from_slice(runtime::CODE);
        Ok(self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_targets_count_from_next_instruction() {
        let mut code = Code::default();
        let head = code.label();
        let tail = code.label();
        code.bind(head);
        code.rel(&[0x0f, 0x83], tail);
        code.call(head);
        code.bind(tail);
        code.rel(&[0x48, 0x8d, 0x35], tail);
        let text = code.finish().unwrap();
        assert_eq!(&text[..6], &[0x0f, 0x83, 5, 0, 0, 0]);
        assert_eq!(&text[6..11], &[0xe8, 0xf5, 0xff, 0xff, 0xff]);
        assert_eq!(&text[11..18], &[0x48, 0x8d, 0x35, 0xf9, 0xff, 0xff, 0xff]);
        assert_eq!(&text[18..], runtime::CODE);
    }

    #[test]
    fn unresolved_targets_fail_emission() {
        let mut code = Code::default();
        let missing = code.label();
        code.call(missing);
        assert!(code.finish().is_err());
    }
}
