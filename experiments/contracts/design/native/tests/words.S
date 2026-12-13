# Test-only driver for a previously checked leaf. Read successive batches
# of four little-endian u64s and write one little-endian result per call.
.section .text
.global _start
_start:
    sub $32, %rsp
.next:
    xor %ebx, %ebx
.read:
    xor %eax, %eax
    xor %edi, %edi
    lea (%rsp,%rbx), %rsi
    mov $32, %edx
    sub %ebx, %edx
    syscall
    test %rax, %rax
    js .error
    jz .eof
    add %rax, %rbx
    cmp $32, %ebx
    jb .read
    mov 0(%rsp), %rdi
    mov 8(%rsp), %rsi
    mov 16(%rsp), %rdx
    mov 24(%rsp), %rcx
    call choose
    mov %rax, (%rsp)
    mov $1, %eax
    mov $1, %edi
    mov %rsp, %rsi
    mov $8, %edx
    syscall
    cmp $8, %rax
    je .next
.error:
    mov $1, %edi
    jmp .exit
.eof:
    test %ebx, %ebx
    jnz .error
    xor %edi, %edi
.exit:
    mov $60,%eax
    syscall
    ud2
choose:
    .incbin "verified.bin"
.section .note.GNU-stack,"",@progbits
