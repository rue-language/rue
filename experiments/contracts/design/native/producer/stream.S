# One process compiles one decision tree. The Rue compiler's stream ABI
# passes (address of element zero, length) with descending word addresses.
# No C startup, library, or dynamic loader is linked.
.intel_syntax noprefix
.equ LIMIT, 1048576
.bss
.balign 16
.Lchunk: .skip 4096
.Lwords: .skip 8*LIMIT
.LwordEnd:
.Lmappings: .quad 0
.section .rodata
.global stdout, stderr
stdout: .quad 1
stderr: .quad 2
.Linvalid: .ascii "choosec: input outside supported grammar or bounds\n"
.equ INVALID_LEN, .-.Linvalid

.text
.global _start
_start:
    lea r12, [rip+.LwordEnd]
    xor r13d, r13d
.Lread:
    xor eax, eax
    xor edi, edi
    lea rsi, [rip+.Lchunk]
    mov edx, 4096
    syscall
    cmp rax, -4                        # interrupted
    je .Lread
    test rax, rax
    js .Lfailure
    jz .Lcompile
    add r13, rax
    cmp r13, LIMIT
    ja .Lreject
    mov rcx, rax
.Lexpand:
    movzx eax, byte ptr [rsi]
    inc rsi
    sub r12, 8
    mov [r12], rax
    dec rcx
    jnz .Lexpand
    jmp .Lread
.Lcompile:
    lea rdi, [rip+.LwordEnd-8]
    mov rsi, r13
    call rue_stream
    cmp qword ptr [rip+.Lmappings], 0
    jne .Lfailure
    cmp rax, 2
    je .Lreject
    mov rdi, rax
    jmp exit
.Lreject:
    mov edi, 2
    lea rsi, [rip+.Linvalid]
    mov edx, INVALID_LEN
    call .Lwrite
    mov edi, 2
    jmp exit

# The only reachable normal output call emits one byte to stdout.
.global fputc
fputc:
    push rdi
    mov rdi, rsi
    mov rsi, rsp
    mov edx, 1
    call .Lwrite
    pop rax
    ret
.global fflush
fflush:
    xor eax, eax                        # unbuffered
    ret

# Stage3's allocation failure path writes a NUL-terminated diagnostic.
.global fputs
fputs:
    xchg rdi, rsi
    xor edx, edx
.Lstrlen:
    cmp byte ptr [rsi+rdx], 0
    je .Lwrite
    inc rdx
    jmp .Lstrlen
.Lwrite:
    test rdx, rdx
    jz .Ldone
    mov eax, 1
    syscall
    cmp rax, -4
    je .Lwrite
    test rax, rax
    jle .Lfailure
    add rsi, rax
    sub rdx, rax
    jmp .Lwrite
.Ldone:
    xor eax, eax
    ret

# Each growable array has a private mapping with a 16-byte aligned header.
# Store its exact mapped byte request for munmap and count live mappings.
.global malloc
malloc:
    mov rsi, rdi
    add rsi, 16
    jc .Loom
    mov eax, 9
    xor edi, edi
    mov edx, 3                         # PROT_READ | PROT_WRITE
    mov r10d, 0x22                     # MAP_PRIVATE | MAP_ANONYMOUS
    mov r8, -1
    xor r9d, r9d
    syscall
    test rax, rax
    jle .Loom
    mov [rax], rsi
    add rax, 16
    inc qword ptr [rip+.Lmappings]
    ret
.Loom:
    xor eax, eax
    ret
.global free
free:
    test rdi, rdi
    jz .Ldone
    sub rdi, 16
    mov rsi, [rdi]
    mov eax, 11
    syscall
    test rax, rax
    jnz .Lfailure
    sub qword ptr [rip+.Lmappings], 1
    jc .Lfailure
    ret
.global memcpy
memcpy:
    mov rax, rdi
    mov rcx, rdx
    rep movsb
    ret

# Stage3 links its decimal and string printers into every stream object.
# This producer has no such calls. Fail closed if that ever changes.
.global unsupported_output
unsupported_output:
.Lfailure:
    mov edi, 1
.global exit
exit:
    mov eax, 231
    syscall
    ud2

.section .note.GNU-stack,"",@progbits
