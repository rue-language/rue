//! Runtime error handlers.
//!
//! These functions are called by generated code when runtime errors occur:
//! - Division by zero
//! - Integer overflow
//! - Integer cast overflow
//! - Array bounds check failure
//! - A read through a pointer to an uninhabited type
//!
//! All errors exit with code 101 after writing an error message to stderr.

use crate::platform;

/// Abort a safe, infallible allocation operation after it fails.
///
/// This deliberately routes through the same `@panic` implementation used by
/// source-level owners such as `ArrayBuf`, so every safe allocation failure has
/// one stable, allocation-free diagnostic and exit status.
#[inline]
pub(crate) fn allocation_failure() -> ! {
    let mut msg = [0u8; 13];
    msg[0] = b'o';
    msg[1] = b'u';
    msg[2] = b't';
    msg[3] = b' ';
    msg[4] = b'o';
    msg[5] = b'f';
    msg[6] = b' ';
    msg[7] = b'm';
    msg[8] = b'e';
    msg[9] = b'm';
    msg[10] = b'o';
    msg[11] = b'r';
    msg[12] = b'y';
    // SAFETY: `msg` is live for the non-returning call and describes exactly
    // 13 initialized bytes.
    unsafe { __rue_panic(core::ptr::null(), 0, 0, msg.as_ptr(), msg.len() as u64) }
}

crate::define_runtime_implementation! {
    /// Runtime error: division by zero.
    ///
    /// Called when a division or modulo operation has a zero divisor. This is
    /// typically triggered by a conditional jump inserted by the compiler before
    /// division operations.
    ///
    /// # Behavior
    ///
    /// 1. Writes `"error: division by zero\n"` to stderr (best-effort)
    /// 2. Exits with code 101
    ///
    /// # ABI
    ///
    /// ```text
    /// extern "C" fn __rue_div_by_zero() -> !
    /// ```
    ///
    /// No arguments. Never returns.
    pub extern "C" fn __rue_div_by_zero() -> ! {
        // Build error message byte-by-byte to avoid macOS linker bug with byte strings
        let mut msg = [0u8; 24];
        msg[0] = b'e';
        msg[1] = b'r';
        msg[2] = b'r';
        msg[3] = b'o';
        msg[4] = b'r';
        msg[5] = b':';
        msg[6] = b' ';
        msg[7] = b'd';
        msg[8] = b'i';
        msg[9] = b'v';
        msg[10] = b'i';
        msg[11] = b's';
        msg[12] = b'i';
        msg[13] = b'o';
        msg[14] = b'n';
        msg[15] = b' ';
        msg[16] = b'b';
        msg[17] = b'y';
        msg[18] = b' ';
        msg[19] = b'z';
        msg[20] = b'e';
        msg[21] = b'r';
        msg[22] = b'o';
        msg[23] = b'\n';
        crate::test_channel::terminal_stderr(&msg)
    }
}

crate::define_runtime_implementation! {
    /// Runtime error: integer overflow.
    ///
    /// Called when an arithmetic operation overflows. This is typically triggered
    /// by a conditional jump inserted by the compiler after arithmetic operations
    /// that check the overflow flag.
    ///
    /// # Behavior
    ///
    /// 1. Writes `"error: integer overflow\n"` to stderr (best-effort)
    /// 2. Exits with code 101
    ///
    /// # ABI
    ///
    /// ```text
    /// extern "C" fn __rue_overflow() -> !
    /// ```
    ///
    /// No arguments. Never returns.
    pub extern "C" fn __rue_overflow() -> ! {
        // Build error message byte-by-byte to avoid macOS linker bug with byte strings
        let mut msg = [0u8; 24];
        msg[0] = b'e';
        msg[1] = b'r';
        msg[2] = b'r';
        msg[3] = b'o';
        msg[4] = b'r';
        msg[5] = b':';
        msg[6] = b' ';
        msg[7] = b'i';
        msg[8] = b'n';
        msg[9] = b't';
        msg[10] = b'e';
        msg[11] = b'g';
        msg[12] = b'e';
        msg[13] = b'r';
        msg[14] = b' ';
        msg[15] = b'o';
        msg[16] = b'v';
        msg[17] = b'e';
        msg[18] = b'r';
        msg[19] = b'f';
        msg[20] = b'l';
        msg[21] = b'o';
        msg[22] = b'w';
        msg[23] = b'\n';
        crate::test_channel::terminal_stderr(&msg)
    }
}

crate::define_runtime_implementation! {
    /// Runtime error: integer cast overflow.
    ///
    /// Called when `@intCast` would produce a value that cannot be represented
    /// in the target type. For example, casting `-1i32` to `u8` or `256u32` to `u8`.
    ///
    /// # Behavior
    ///
    /// 1. Writes `"error: integer cast overflow\n"` to stderr (best-effort)
    /// 2. Exits with code 101
    ///
    /// # ABI
    ///
    /// ```text
    /// extern "C" fn __rue_intcast_overflow() -> !
    /// ```
    ///
    /// No arguments. Never returns.
    pub extern "C" fn __rue_intcast_overflow() -> ! {
        // Build error message byte-by-byte to avoid macOS linker bug with byte strings
        let mut msg = [0u8; 29];
        msg[0] = b'e';
        msg[1] = b'r';
        msg[2] = b'r';
        msg[3] = b'o';
        msg[4] = b'r';
        msg[5] = b':';
        msg[6] = b' ';
        msg[7] = b'i';
        msg[8] = b'n';
        msg[9] = b't';
        msg[10] = b'e';
        msg[11] = b'g';
        msg[12] = b'e';
        msg[13] = b'r';
        msg[14] = b' ';
        msg[15] = b'c';
        msg[16] = b'a';
        msg[17] = b's';
        msg[18] = b't';
        msg[19] = b' ';
        msg[20] = b'o';
        msg[21] = b'v';
        msg[22] = b'e';
        msg[23] = b'r';
        msg[24] = b'f';
        msg[25] = b'l';
        msg[26] = b'o';
        msg[27] = b'w';
        msg[28] = b'\n';
        crate::test_channel::terminal_stderr(&msg)
    }
}

crate::define_runtime_implementation! {
    /// Runtime error: index out of bounds.
    ///
    /// Called when an array index operation accesses an element outside the
    /// valid range [0, length). The compiler inserts a bounds check before
    /// each array access that compares the index against the array length.
    ///
    /// # Behavior
    ///
    /// 1. Writes a `trap:bounds_check` failure record to the channel
    ///    (best-effort)
    /// 2. Writes `"error: index out of bounds\n"` to stderr (best-effort)
    /// 3. Exits with code 101
    ///
    /// The record carries an absent site (RUE-2019). No
    /// route here supplies one: the fixed-array check the compiler emits below
    /// AIR, the slice check semantic analysis emits as a `BoundsCheck`
    /// intrinsic, and the `s[i]` check inside
    /// [`crate::string::__rue_str_byte_at`] all reach this helper with nothing
    /// staged, so the record names no file and the runner answers from the test
    /// declaration's header. What the record adds over the stderr line is the
    /// class, stated by the runtime rather than matched out of prose.
    ///
    /// # ABI
    ///
    /// ```text
    /// extern "C" fn __rue_bounds_check() -> !
    /// ```
    ///
    /// No arguments. Never returns.
    ///
    /// # Design Notes
    ///
    /// Unlike some languages that include the index and length in the error
    /// message, we keep this simple for minimal runtime size. The compiler
    /// already performs compile-time checks for constant indices, so this
    /// handler is only reached for dynamic indices that fail at runtime.
    pub extern "C" fn __rue_bounds_check() -> ! {
        crate::test_channel::report_bounds_check();
        // Build error message byte-by-byte to avoid macOS linker bug with byte strings
        let mut msg = [0u8; 27];
        msg[0] = b'e';
        msg[1] = b'r';
        msg[2] = b'r';
        msg[3] = b'o';
        msg[4] = b'r';
        msg[5] = b':';
        msg[6] = b' ';
        msg[7] = b'i';
        msg[8] = b'n';
        msg[9] = b'd';
        msg[10] = b'e';
        msg[11] = b'x';
        msg[12] = b' ';
        msg[13] = b'o';
        msg[14] = b'u';
        msg[15] = b't';
        msg[16] = b' ';
        msg[17] = b'o';
        msg[18] = b'f';
        msg[19] = b' ';
        msg[20] = b'b';
        msg[21] = b'o';
        msg[22] = b'u';
        msg[23] = b'n';
        msg[24] = b'd';
        msg[25] = b's';
        msg[26] = b'\n';
        crate::test_channel::terminal_stderr_after_gate(&msg)
    }
}

crate::define_runtime_implementation! {
    /// Runtime error: invalid UTF-8 during decoding.
    ///
    /// Called when `s.chars()` iteration (RUE-220, ADR-0035) decodes a byte
    /// sequence that is not well-formed UTF-8. Rue's `String` is a byte string
    /// that may hold arbitrary bytes; the "trap, don't corrupt" discipline
    /// applies at the decode boundary, so interpreting invalid bytes as
    /// Unicode scalars traps loudly; the lossy `.chars_lossy()` variant
    /// substitutes `U+FFFD` instead of trapping.
    ///
    /// # Behavior
    ///
    /// 1. Writes `"error: invalid UTF-8\n"` to stderr (best-effort)
    /// 2. Exits with code 101
    ///
    /// # ABI
    ///
    /// ```text
    /// extern "C" fn __rue_invalid_utf8() -> !
    /// ```
    ///
    /// No arguments. Never returns.
    pub extern "C" fn __rue_invalid_utf8() -> ! {
        // Build error message byte-by-byte to avoid macOS linker bug with byte strings
        let mut msg = [0u8; 21];
        msg[0] = b'e';
        msg[1] = b'r';
        msg[2] = b'r';
        msg[3] = b'o';
        msg[4] = b'r';
        msg[5] = b':';
        msg[6] = b' ';
        msg[7] = b'i';
        msg[8] = b'n';
        msg[9] = b'v';
        msg[10] = b'a';
        msg[11] = b'l';
        msg[12] = b'i';
        msg[13] = b'd';
        msg[14] = b' ';
        msg[15] = b'U';
        msg[16] = b'T';
        msg[17] = b'F';
        msg[18] = b'-';
        msg[19] = b'8';
        msg[20] = b'\n';
        crate::test_channel::terminal_stderr(&msg)
    }
}

crate::define_runtime_implementation! {
    /// Runtime error: a read through a pointer to an uninhabited type.
    ///
    /// Called by code generated for `@ptr_read(p)` or `@ptr_read_unaligned(p)`
    /// whose pointee type has no values (`!`, `[!; 2]`, a struct with an
    /// uninhabited field, an enum none of whose variants can be built). Such a
    /// read has no value to produce, so the compiler emits this call in place
    /// of the memory access once the read's operand has been evaluated, for
    /// any pointer value (spec 9.2:6f).
    ///
    /// # Behavior
    ///
    /// 1. Writes `"error: read of uninhabited type\n"` to stderr (best-effort)
    /// 2. Exits with code 101
    ///
    /// # ABI
    ///
    /// ```text
    /// extern "C" fn __rue_uninhabited_read() -> !
    /// ```
    ///
    /// No arguments. Never returns.
    pub extern "C" fn __rue_uninhabited_read() -> ! {
        // Build error message byte-by-byte to avoid macOS linker bug with byte strings
        let mut msg = [0u8; 32];
        msg[0] = b'e';
        msg[1] = b'r';
        msg[2] = b'r';
        msg[3] = b'o';
        msg[4] = b'r';
        msg[5] = b':';
        msg[6] = b' ';
        msg[7] = b'r';
        msg[8] = b'e';
        msg[9] = b'a';
        msg[10] = b'd';
        msg[11] = b' ';
        msg[12] = b'o';
        msg[13] = b'f';
        msg[14] = b' ';
        msg[15] = b'u';
        msg[16] = b'n';
        msg[17] = b'i';
        msg[18] = b'n';
        msg[19] = b'h';
        msg[20] = b'a';
        msg[21] = b'b';
        msg[22] = b'i';
        msg[23] = b't';
        msg[24] = b'e';
        msg[25] = b'd';
        msg[26] = b' ';
        msg[27] = b't';
        msg[28] = b'y';
        msg[29] = b'p';
        msg[30] = b'e';
        msg[31] = b'\n';
        crate::test_channel::terminal_stderr(&msg)
    }
}

/// Write the pinned `panic: {message}` line to stderr and exit 101.
///
/// This is [`__rue_panic`]'s stderr half without the ADR-0083 §5.1 channel
/// report the exported helper writes first. The assertion family reaches it
/// directly: each of those helpers has already written its own, more specific
/// `failure` frame, and a second `trap:panic` frame from the same aborting
/// process would be noise on a channel whose first frame is the verdict.
pub(crate) fn panic_stderr(message: &[u8]) -> ! {
    // "panic: " built byte-by-byte to avoid the macOS byte-string linker bug.
    let mut prefix = [0u8; 7];
    prefix[0] = b'p';
    prefix[1] = b'a';
    prefix[2] = b'n';
    prefix[3] = b'i';
    prefix[4] = b'c';
    prefix[5] = b':';
    prefix[6] = b' ';
    platform::write_stderr(&prefix);
    if !message.is_empty() {
        platform::write_stderr(message);
    }
    let newline = [b'\n'];
    platform::write_stderr(&newline);
    platform::exit(101)
}

crate::define_runtime_implementation! {
    /// Runtime error: explicit `@panic(msg)` with a message.
    ///
    /// Called by code generated for the `@panic("...")` intrinsic. Writes a
    /// `trap:panic` failure record on the ADR-0083 §5.1 channel carrying
    /// the caller-supplied source location,
    /// then `"panic: "`, the user-supplied message bytes, and a trailing
    /// newline to stderr, then exits with code 101 (the same abort path as the
    /// other runtime traps: division by zero, overflow, bounds, cast overflow).
    ///
    /// The record goes first so a failure is recorded even if the stderr write
    /// is lost, and it carries the pinned stderr line as its message, so a test
    /// runner reading the channel and one reading stderr publish the same kind
    /// and the same text — the record adds only the site (RUE-2019). In an
    /// ordinary executable the test channel is unarmed, so the record writer
    /// returns without writing and the pinned stderr line is unchanged; this
    /// is why `@panic` lowers the same way in every build.
    ///
    /// # Behavior
    ///
    /// 1. Writes a `trap:panic` failure record to the channel (best-effort)
    /// 2. Writes `"panic: {msg}\n"` to stderr (best-effort)
    /// 3. Exits with code 101
    ///
    /// # ABI
    ///
    /// ```text
    /// unsafe extern "C" fn __rue_panic(
    ///     file_ptr: *const u8, file_len: u64, position: u64,
    ///     ptr: *const u8, len: u64,
    /// ) -> !
    /// ```
    ///
    /// - `ptr` / `len` are the message string's fat-pointer fields (the `cap`
    ///   field is not needed and is not passed).
    /// - Never returns.
    ///
    /// # Safety
    ///
    /// Each pointer/length pair must describe initialized bytes valid for the
    /// call, or be null with a zero length. `position` packs the source line
    /// and column in the high and low 32-bit halves respectively.
    pub unsafe extern "C" fn __rue_panic(
        file_ptr: *const u8,
        file_len: u64,
        position: u64,
        ptr: *const u8,
        len: u64,
    ) -> ! {
        let message = if len > 0 {
            // SAFETY: the caller guarantees a non-null pointer valid for `len`
            // initialized bytes when the length is positive.
            unsafe { core::slice::from_raw_parts(ptr, len as usize) }
        } else {
            &[]
        };
        let site = rue_runtime_abi::FailureSite {
            file_ptr,
            file_len,
            position,
        };
        // SAFETY: the caller guarantees the file view and the local site are
        // readable for the duration of this non-returning call.
        unsafe { crate::test_channel::report_panic(&site, message) };
        panic_stderr(message)
    }
}

crate::define_runtime_implementation! {
    /// Runtime error: explicit `@panic()` with no message.
    ///
    /// Called by code generated for the message-less `@panic()` intrinsic. It
    /// reports the same `trap:panic` record [`__rue_panic`] does, under this
    /// form's own pinned stderr line (RUE-2019).
    ///
    /// # Behavior
    ///
    /// 1. Writes a `trap:panic` failure record to the channel (best-effort)
    /// 2. Writes `"panic\n"` to stderr (best-effort)
    /// 3. Exits with code 101
    ///
    /// # ABI
    ///
    /// ```text
    /// unsafe extern "C" fn __rue_panic_no_msg(
    ///     file_ptr: *const u8, file_len: u64, position: u64,
    /// ) -> !
    /// ```
    ///
    /// The file pointer may be null only when `file_len` is zero. `position`
    /// packs the source line and column in the high and low 32-bit halves.
    pub unsafe extern "C" fn __rue_panic_no_msg(
        file_ptr: *const u8,
        file_len: u64,
        position: u64,
    ) -> ! {
        let site = rue_runtime_abi::FailureSite {
            file_ptr,
            file_len,
            position,
        };
        // SAFETY: the caller guarantees the file view and the local site are
        // readable for the duration of this non-returning call.
        unsafe { crate::test_channel::report_panic_no_message(&site) };
        let mut msg = [0u8; 6];
        msg[0] = b'p';
        msg[1] = b'a';
        msg[2] = b'n';
        msg[3] = b'i';
        msg[4] = b'c';
        msg[5] = b'\n';
        platform::write_stderr(&msg);
        platform::exit(101)
    }
}

crate::define_runtime_implementation! {
    /// Runtime error: failed `@assert(cond)` (no message).
    ///
    /// Called by code generated for `@assert(cond)` when `cond` is false.
    /// The message-carrying form `@assert(cond, "msg")` routes to
    /// [`__rue_panic`] instead so the user's text is shown.
    ///
    /// # Behavior
    ///
    /// 1. Writes `"assertion failed\n"` to stderr (best-effort)
    /// 2. Exits with code 101
    ///
    /// # ABI
    ///
    /// ```text
    /// extern "C" fn __rue_assert_failed() -> !
    /// ```
    ///
    /// No arguments. Never returns.
    pub extern "C" fn __rue_assert_failed() -> ! {
        crate::test_channel::acquire_terminal_report_gate();
        assert_failed_stderr()
    }
}

/// Stderr and exit leaf for an assertion whose caller already owns the
/// terminal report gate.
pub(crate) fn assert_failed_stderr() -> ! {
    let mut msg = [0u8; 17];
    msg[0] = b'a';
    msg[1] = b's';
    msg[2] = b's';
    msg[3] = b'e';
    msg[4] = b'r';
    msg[5] = b't';
    msg[6] = b'i';
    msg[7] = b'o';
    msg[8] = b'n';
    msg[9] = b' ';
    msg[10] = b'f';
    msg[11] = b'a';
    msg[12] = b'i';
    msg[13] = b'l';
    msg[14] = b'e';
    msg[15] = b'd';
    msg[16] = b'\n';
    platform::write_stderr(&msg);
    platform::exit(101)
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_error_message_lengths() {
        // Verify message lengths match the array sizes used in the runtime functions
        assert_eq!(b"error: division by zero\n".len(), 24);
        assert_eq!(b"error: integer overflow\n".len(), 24);
        assert_eq!(b"error: integer cast overflow\n".len(), 29);
        assert_eq!(b"error: index out of bounds\n".len(), 27);
        assert_eq!(b"error: read of uninhabited type\n".len(), 32);
        assert_eq!(b"panic: ".len(), 7);
        assert_eq!(b"panic\n".len(), 6);
        assert_eq!(b"assertion failed\n".len(), 17);
        assert_eq!(b"out of memory".len(), 13);
    }

    #[test]
    fn test_error_messages_are_valid_utf8() {
        // Error messages should be valid UTF-8 for proper display
        let div_msg = b"error: division by zero\n";
        let overflow_msg = b"error: integer overflow\n";
        let intcast_msg = b"error: integer cast overflow\n";
        let bounds_msg = b"error: index out of bounds\n";

        assert!(core::str::from_utf8(div_msg).is_ok());
        assert!(core::str::from_utf8(overflow_msg).is_ok());
        assert!(core::str::from_utf8(intcast_msg).is_ok());
        assert!(core::str::from_utf8(bounds_msg).is_ok());
    }
}
