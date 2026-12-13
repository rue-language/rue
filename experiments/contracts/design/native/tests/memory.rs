//! Freestanding Linux x86-64 probe for a trusted MIDI executable. See memory.sh.
//! Keep every relative displacement between the original call sites, the
//! decision code, energy and the runtime. Only the test driver and the
//! observation epilogue after the decision store come from this harness.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::ptr::null_mut;

global_asm!(
    r#"
    .section .counters,"aw",@nobits
    .global counters
counters:
    .zero 24

    .text
    # Builtins used by the Rust test driver, which has no libc.
    .global memcpy, memset, bcmp
memcpy:
    mov rax, rdi
    mov rcx, rdx
    rep movsb
    ret
memset:
    mov r8, rdi
    mov eax, esi
    mov rcx, rdx
    rep stosb
    mov rax, r8
    ret
bcmp:
    xor eax, eax
    mov rcx, rdx
    repe cmpsb
    setne al
    ret

    .global _start
_start:
    mov rdi, [rsp+16]
    call probe
    ud2

    .global observe
observe:
    push rbp
    mov rbp, rsp
    sub rsp, 240
    mov [rbp-112], rdi
    mov [rbp-48], rsi
    mov [rbp-64], rdx
    mov [rbp-200], rcx
    mov qword ptr [rbp-8], 0x13572468
    mov qword ptr [rbp-232], -1
    jmp .Ldecision
.Lrank:
    .incbin "audition", 4096, 13167-4096
.Ldecision:
    .incbin "audition", 13167, 13310-13167
    cmp qword ptr [rbp-8], 0x13572468
    jne .Lerror
    cmp qword ptr [rbp-232], -1
    jne .Lerror
    mov rdi, [rbp-200]
    .irp offset,112,152,176,48,64,184
        mov rax, [rbp-\offset]
        stosq
    .endr
    leave
    ret
.Lerror:
    ud2

    .org .Lrank + 0x3c1d - 4096
    .incbin "audition", 0x3c1d
    .global create, push_item, lookup, take, drop_buffer, finish
    .global release_track
    .set release_track, .Lrank+0x1069-4096
    .set create, .Lrank+0x3c6d-4096
    .set push_item, .Lrank+0x3ca4-4096
    .set lookup, .Lrank+0x3d2b-4096
    .set take, .Lrank+0x3d73-4096
    .set drop_buffer, .Lrank+0x3da6-4096
    .set finish, .Lrank+0x3f4a-4096

    # at must preserve RDI, RSI and RDX for the following take.
    .global checked_lookup
checked_lookup:
    push rdi
    push rsi
    push rdx
    call lookup
    cmp rdi, [rsp+16]
    jne .Lerror
    cmp rsi, [rsp+8]
    jne .Lerror
    cmp rdx, [rsp]
    jne .Lerror
    add rsp, 24
    ret

    # Invalid indices must branch to the real trap without writing.
    # Read-only descriptors, backing bytes and destination expose early stores.
    .section .rodata
    .balign 8
    .global empty, one, output
empty: .quad 0, 0, 24, 0, 0, 11
one:   .quad 1, 2, 24, 0, .Lbacking, 12
.Lbacking: .zero 48
output: .zero 24
"#
);

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Descriptor {
    len: usize,
    cap: usize,
    width: usize,
    drop_fn: usize,
    data: *mut u8,
    id: u64,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Track {
    number: u64,
    channel: u64,
    attacks: *mut Descriptor,
}

unsafe extern "C" {
    fn release_track(p: *mut Track);
    fn create(width: usize, drop_fn: usize) -> *mut Descriptor;
    fn push_item(p: *mut Descriptor, value: *const u8);
    fn checked_lookup(p: *mut Descriptor, i: usize, cookie: usize) -> *mut u8;
    fn take(p: *mut Descriptor, i: usize, out: *mut u8);
    fn drop_buffer(slot: *mut *mut Descriptor);
    fn finish(result: usize) -> !;
    fn observe(p: *mut Descriptor, c: u64, d: u64, result: *mut u64);
    static mut empty: Descriptor;
    static mut one: Descriptor;
    static mut output: [u8; 24];
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("ud2", options(noreturn)) }
}

// The expected value at each address is defined independently of REP MOVSB.
fn pattern(i: usize) -> u8 {
    ((i * 197) ^ (i >> 8) ^ (i >> 1)) as u8
}

unsafe extern "C" fn unexpected_drop(_: *mut u8) {
    panic!("take ran an element destructor")
}

fn transfers() -> usize {
    let mut calls = 0;
    let mut bytes = [0u8; 18_000];
    for w in [1, 3, 8, 16, 24, 31, 32, 64, 128, 257] {
        for n in (1..=17).chain([31, 32, 64]) {
            for index in 0..n {
                for before in [false, true] {
                    // Alternate full and partially occupied buffers. The output
                    // range touches the allocation but never overlaps it.
                    let cap = n + 2 * (index % 2);
                    let guard = 32;
                    let size = guard * 2 + (cap + 1) * w;
                    let base = if before { guard + w } else { guard };
                    let dst = if before { guard } else { guard + cap * w };
                    for (k, b) in bytes[..size].iter_mut().enumerate() {
                        *b = pattern(k);
                    }
                    let ptr = bytes.as_mut_ptr();
                    let original = Descriptor {
                        len: n,
                        cap,
                        width: w,
                        drop_fn: unexpected_drop as *const () as usize,
                        data: ptr.wrapping_add(base),
                        id: u64::MAX - 1,
                    };
                    let mut desc = original;
                    let slot = base + w * index;
                    unsafe {
                        let p = checked_lookup(&mut desc, index, usize::MAX);
                        assert!(p == ptr.add(slot) && desc == original);
                        assert!(bytes[..size]
                            .iter()
                            .enumerate()
                            .all(|(k, b)| *b == pattern(k)));
                        take(&mut desc, index, ptr.add(dst));
                    }
                    assert!(
                        desc == Descriptor {
                            len: n - 1,
                            ..original
                        }
                    );
                    for (k, b) in bytes[..size].iter().enumerate() {
                        let from = if (dst..dst + w).contains(&k) {
                            slot + (k - dst)
                        } else if (slot..base + (n - 1) * w).contains(&k) {
                            k + w
                        } else {
                            // Includes the old final slot, unused capacity
                            // and both outer guards. None may change.
                            k
                        };
                        assert!(*b == pattern(from));
                    }
                    calls += 1;
                }
            }
        }
    }
    calls
}

fn attack(i: u64) -> [u64; 3] {
    [u64::MAX - i, 127 - i % 128, i * 97 % 128]
}

fn scores() {
    let mut notes: [[u64; 3]; 8192] = core::array::from_fn(|i| attack(i as u64));
    let mut desc = Descriptor {
        len: 0,
        cap: notes.len(),
        width: 24,
        drop_fn: 0,
        data: notes.as_mut_ptr().cast(),
        id: 73,
    };
    let mut sum = 0;
    for n in 0..=8192u64 {
        if n != 0 {
            sum += attack(n - 1)[2];
        }
        desc.len = n as usize;
        let original = desc;
        for (c, d) in [
            (n, sum),
            (n, sum.saturating_sub(1)),
            (n, sum + 1),
            (n.saturating_sub(1), u64::MAX),
            (n + 1, 0),
        ] {
            let mut out = [u64::MAX; 6];
            let addr = &raw mut desc;
            unsafe { observe(addr, c, d, out.as_mut_ptr()) };
            let wins = u64::from((n, sum) > (c, d));
            assert!(out == [addr as u64, n, sum, c, d, wins] && desc == original);
        }
    }
    for (i, a) in notes.iter().enumerate() {
        assert!(*a == attack(i as u64));
    }
}

// Write from the real mappings. The kernel sees the backing bytes directly,
// including unused capacity left zero-filled by anonymous mmap. Retry short
// writes and EINTR without formatting or reconstructing the observed data.
unsafe fn emit(mut p: *const u8, mut bytes: usize) {
    while bytes != 0 {
        let n: isize;
        asm!("syscall",
            inlateout("rax") 1isize => n,
            in("rdi") 1usize, in("rsi") p, in("rdx") bytes,
            lateout("rcx") _, lateout("r11") _, options(nostack));
        if n == -4 {
            continue;
        }
        assert!(n > 0 && n as usize <= bytes);
        p = p.add(n as usize);
        bytes -= n as usize;
    }
}

// 338 little-endian words. Addresses identify owners even after a shift.
// The child list is in creation order and includes the transferred child.
unsafe fn snapshot(source: *mut Descriptor, picked: *const Track, tracks: &[Track; 9]) {
    assert!((*source).cap == 16 && (*source).width == 24);
    emit((&raw const source).cast(), 8);
    emit((&raw const picked).cast(), 8);
    emit(source.cast(), 48);
    emit((*source).data, 16 * 24);
    emit(picked.cast(), 24);
    for track in tracks {
        let child = track.attacks;
        assert!((*child).len == 1 && (*child).cap == 8 && (*child).width == 24);
        emit((&raw const child).cast(), 8);
        emit(child.cast(), 48);
        emit((*child).data, 8 * 24);
    }
}

// Real mappings and child handles. The output trace checks that no
// moved-out child was dropped when the source's live prefix was released.
unsafe fn nested() {
    let fresh = || create(24, release_track as *const () as usize);
    let mut source = fresh();
    let mut ready = fresh();
    let mut tracks = [Track {
        number: 0,
        channel: 0,
        attacks: null_mut(),
    }; 9];
    for (i, t) in tracks.iter_mut().enumerate() {
        let child = create(24, 0);
        let note = attack(i as u64);
        push_item(child, note.as_ptr().cast());
        *t = Track {
            number: i as u64 + 1,
            channel: 1,
            attacks: child,
        };
        push_item(source, (&raw const *t).cast());
    }
    for (slot, original) in [(3, 3), (7, 8), (0, 0)] {
        let mut picked = Track {
            number: 0,
            channel: 0,
            attacks: null_mut(),
        };
        if slot == 3 {
            snapshot(source, &raw const picked, &tracks);
        }
        take(source, slot, (&raw mut picked).cast());
        if slot == 3 {
            snapshot(source, &raw const picked, &tracks);
        }
        assert!(picked == tracks[original]);
        push_item(ready, (&raw const picked).cast());
    }
    assert!((*source).len == 6 && (*ready).len == 3);
    drop_buffer(&raw mut source);
    for (pos, i) in [3, 8, 0].into_iter().enumerate() {
        let t = checked_lookup(ready, pos, 1).cast::<Track>().read();
        assert!(t == tracks[i]);
        let note = checked_lookup(t.attacks, 0, 1).cast::<[u64; 3]>().read();
        assert!(note == attack(i as u64));
    }
    drop_buffer(&raw mut ready);
}

#[no_mangle]
unsafe extern "C" fn probe(arg: *const u8) -> ! {
    if !arg.is_null() {
        let (desc, i) = match *arg.add(1) {
            b'0' => (&raw mut empty, 0),
            b'1' => (&raw mut one, 1),
            b'2' => (&raw mut one, 1usize << 63),
            b'3' => (&raw mut one, usize::MAX),
            _ => panic!("unknown case"),
        };
        match *arg {
            b'a' => {
                checked_lookup(desc, i, 0);
            }
            b't' => take(desc, i, (&raw mut output).cast()),
            _ => panic!("unknown helper"),
        }
        panic!("bounds check returned");
    }
    const {
        assert!(size_of::<Descriptor>() == 48 && size_of::<Track>() == 24);
    }
    let count = transfers();
    scores();
    nested();
    finish(count)
}
