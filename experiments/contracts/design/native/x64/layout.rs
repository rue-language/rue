//! Layout and destructor selection for the internal calling convention.
//! The owner, a read-only alias and a moved value share their storage
//! representation. The plan selects which bindings have cleanup actions.

use super::code::{Code, Label};
use crate::ir::{Data, Enum, Program, Record};
use std::collections::BTreeMap;

pub(super) const FRAME_LIMIT: i32 = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Shape {
    pub width: i32,
    pub drop: Option<Label>,
}

impl Shape {
    const WORD: Self = Self {
        width: 8,
        drop: None,
    };
}

#[derive(Default)]
struct Fields {
    offsets: BTreeMap<String, i32>,
    order: Vec<i32>,
}

pub(super) struct Layout {
    buffer: Shape,
    named: BTreeMap<String, Shape>,
    fields: BTreeMap<String, Fields>,
}

impl Layout {
    pub fn shape(&self, ty: &str) -> Result<Shape, String> {
        if ty.starts_with("Buffer<") {
            Ok(self.buffer)
        } else if ty.starts_with('[') {
            Ok(Shape::WORD)
        } else {
            self.named
                .get(ty)
                .copied()
                .ok_or_else(|| format!("unknown type {ty}"))
        }
    }

    pub fn element(&self, ty: &str) -> Result<Shape, String> {
        let elem = ty
            .strip_prefix("Buffer<")
            .and_then(|rest| rest.strip_suffix('>'))
            .ok_or_else(|| format!("expected a buffer, found {ty}"))?;
        self.shape(elem)
    }

    pub fn field(&self, ty: &str, name: &str) -> Result<i32, String> {
        self.fields
            .get(ty)
            .and_then(|f| f.offsets.get(name))
            .copied()
            .ok_or_else(|| format!("unknown field {ty}.{name}"))
    }

    pub fn offsets(&self, ty: &str) -> Result<&[i32], String> {
        self.fields
            .get(ty)
            .map(|f| f.order.as_slice())
            .ok_or_else(|| format!("expected a record, found {ty}"))
    }

    pub fn build(p: &Program, code: &mut Code) -> Result<Self, String> {
        let mut layout = Self {
            buffer: Shape {
                width: 8,
                drop: Some(code.symbol("drop_buffer")),
            },
            named: BTreeMap::new(),
            fields: BTreeMap::new(),
        };
        for ty in ["bool", "u64"] {
            layout.named.insert(ty.to_string(), Shape::WORD);
        }
        for (ty, ..) in &p.ranges {
            layout.named.insert(ty.clone(), Shape::WORD);
        }
        // Declarations are in dependency order. Emit one callback per owning
        // type, even if later aggregates contain it several times.
        for ty in &p.types {
            match ty {
                Data::Record(rec) => layout.record(rec, code)?,
                Data::Enum(e) => layout.enumeration(e, code)?,
            }
        }
        Ok(layout)
    }

    fn record(&mut self, rec: &Record, code: &mut Code) -> Result<(), String> {
        let mut fields = Fields::default();
        let mut cleanup = Vec::new();
        let mut width = 0;
        for (name, ty) in &rec.fields {
            let field = self.shape(ty)?;
            fields.offsets.insert(name.clone(), width);
            fields.order.push(width);
            if let Some(callback) = field.drop {
                cleanup.push((width, callback));
            }
            width += field.width;
            if width > FRAME_LIMIT {
                return Err(format!("record {} exceeds 4 MiB", rec.name));
            }
        }
        let drop = if cleanup.is_empty() {
            None
        } else {
            Some(record_drop(code, &cleanup))
        };
        self.named.insert(
            rec.name.clone(),
            Shape {
                width: width.max(8),
                drop,
            },
        );
        self.fields.insert(rec.name.clone(), fields);
        Ok(())
    }

    // One word for a zero-based tag followed by storage large enough for
    // the largest payload. Unit variants need no payload bytes.
    fn enumeration(&mut self, e: &Enum, code: &mut Code) -> Result<(), String> {
        let mut width = 8;
        let mut cleanup = Vec::new();
        for (tag, (_, payload)) in e.variants.iter().enumerate() {
            if let Some(ty) = payload {
                let field = self.shape(ty)?;
                width = width.max(8 + field.width);
                if let Some(callback) = field.drop {
                    cleanup.push((tag, callback));
                }
            }
        }
        if width > FRAME_LIMIT {
            return Err(format!("enum {} exceeds 4 MiB", e.name));
        }
        let drop = (!cleanup.is_empty()).then(|| enum_drop(code, &cleanup));
        self.named.insert(e.name.clone(), Shape { width, drop });
        Ok(())
    }
}

// SysV callback void drop_record(const void *slot). RBX is callee-saved,
// so the address survives nested calls. Its push also aligns the stack.
fn record_drop(code: &mut Code, cleanup: &[(i32, Label)]) -> Label {
    let entry = code.label();
    code.bind(entry);
    code.raw(&[0x53, 0x48, 0x89, 0xfb]); // push rbx; mov rbx, rdi
    for &(offset, callback) in cleanup.iter().rev() {
        code.raw(&[0x48, 0x8d, 0xbb]); // lea rdi, [rbx + offset]
        code.disp(offset);
        code.call(callback);
    }
    code.raw(&[0x5b, 0xc3]); // pop rbx; ret
    entry
}

// Only the active payload owns anything. Tail calls preserve the original
// return address and SysV stack alignment, including for nested enums.
fn enum_drop(code: &mut Code, cleanup: &[(usize, Label)]) -> Label {
    let entry = code.label();
    code.bind(entry);
    for &(tag, callback) in cleanup {
        let next = code.label();
        code.skip_unless_tag(tag, next);
        code.raw(&[0x48, 0x83, 0xc7, 8]); // add rdi, 8
        code.rel(&[0xe9], callback); // jmp
        code.bind(next);
    }
    code.raw(&[0xc3]); // ret for a variant with no owners
    entry
}
