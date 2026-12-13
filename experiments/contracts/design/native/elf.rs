//! A fixed Linux x86-64 image. The page of runtime counters is a separate,
//! zero-filled RW mapping. The header and code cannot be written.
const PAGE: u64 = 4096;
const BASE: u64 = 0x400000;
const GLOBALS: u64 = 0x20000000;

pub fn image(text: &[u8], entry: usize) -> Result<Vec<u8>, String> {
    if entry >= text.len() || text.len() as u64 > GLOBALS - BASE - PAGE {
        return Err("executable text is empty or too large".into());
    }
    let size = PAGE + text.len() as u64;
    let mut v = Vec::with_capacity(size as usize);
    v.extend_from_slice(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
    macro_rules! fields {($($x:expr),+) => {$(v.extend_from_slice(&($x).to_le_bytes());)+}}
    // ET_EXEC, EM_X86_64, ELF header, no section table.
    fields!(
        2u16,
        62u16,
        1u32,
        BASE + PAGE + entry as u64,
        64u64,
        0u64,
        0u32,
        64u16,
        56u16,
        3u16,
        0u16,
        0u16,
        0u16
    );
    fields!(1u32, 5u32, 0u64, BASE, BASE, size, size, PAGE);
    fields!(1u32, 6u32, 0u64, GLOBALS, GLOBALS, 0u64, PAGE, PAGE);
    // PT_GNU_STACK requests a non-executable stack.
    fields!(0x6474e551u32, 6u32, 0u64, 0u64, 0u64, 0u64, 0u64, 16u64);
    debug_assert_eq!(v.len(), 64 + 3 * 56);
    v.resize(PAGE as usize, 0);
    v.extend_from_slice(text);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_text() {
        assert!(image(&[], 0).is_err());
        let bytes = image(&[0x90, 0xc3], 0).unwrap();
        assert_eq!(&bytes[4096..], &[0x90, 0xc3]);
        assert_eq!(&bytes[24..32], &(BASE + PAGE).to_le_bytes());
        assert_eq!(&bytes[68..72], &5u32.to_le_bytes());
        assert_eq!(&bytes[124..128], &6u32.to_le_bytes());
    }
}
