# Linux x86-64, SysV register convention. This .text is copied verbatim at
# an arbitrary offset in the executable. Internal calls use local labels
# so the assembler can resolve every relative reference. The ELF writer
# reserves a separate zero-filled page for the three process-wide counters.
.intel_syntax noprefix
.text
.equ CREATED,    0x20000000
.equ INPUT_PTR,  0x20000008
.equ MAP_COUNT,  0x20000010

# A buffer value occupies one word, the address of this stable descriptor.
# Only its data mapping moves when growing. Slots may contain other owners.
.equ LEN,    0
.equ CAP,    8
.equ WIDTH, 16
.equ DROP,  24
.equ DATA,  32
.equ ID,    40
.equ SIZE,  48

# mmap(NULL, bytes, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)
# bytes in RSI. A zero-filled region is important for empty buffers.
.Lmap:
    mov eax, 9
    xor edi, edi
    mov edx, 3
    mov r10d, 0x22
    mov r8, -1
    xor r9d, r9d
    syscall
    test rax, rax
    jle .Lexhausted
    inc qword ptr [MAP_COUNT]
    ret

.Lunmap:
    mov eax, 11
    syscall
    test rax, rax
    jnz .Lexhausted
    sub qword ptr [MAP_COUNT], 1
    jc .Lexhausted
    ret

# create(width_in_bytes, drop_element_or_null) -> descriptor
.global create
create:
    mov rdx, [CREATED]
    add qword ptr [CREATED], 1
    jc .Lexhausted
.Lnew:
    test rdi, rdi
    jz .Lexhausted
    push rdi
    push rsi
    push rdx
    mov esi, SIZE
    call .Lmap
    pop qword ptr [rax+ID]
    pop qword ptr [rax+DROP]
    pop qword ptr [rax+WIDTH]
    ret

# push(descriptor, &value). The checker reserves the entire destination
# during operand evaluation, so value cannot alias its backing storage.
.global push
push:
.Lpush:
    push rbx
    push r12
    push r13
    mov rbx, rdi
    mov r12, rsi
    mov r13, [rbx+CAP]
    cmp [rbx+LEN], r13
    jb .Lappend
    add r13, r13
    jc .Lexhausted
    jnz .Lgrow
    mov r13d, 8
.Lgrow:
    mov rax, [rbx+WIDTH]
    mul r13
    jc .Lexhausted
    mov rsi, rax
    call .Lmap
    mov rdi, rax
    mov rsi, [rbx+DATA]
    mov [rbx+DATA], rax
    mov rdx, [rbx+CAP]
    mov [rbx+CAP], r13
    test rdx, rdx
    jz .Lappend
    # Growth always occurs at len == cap. The previous capacity in bytes
    # fits because the preceding allocation succeeded.
    imul rdx, [rbx+WIDTH]
    mov rcx, rdx
    mov r13, rsi
    rep movsb
    mov rdi, r13
    mov rsi, rdx
    call .Lunmap
.Lappend:
    mov rcx, [rbx+WIDTH]
    mov rdi, [rbx+LEN]
    imul rdi, rcx
    add rdi, [rbx+DATA]
    mov rsi, r12
    rep movsb
    inc qword ptr [rbx+LEN]
    pop r13
    pop r12
    pop rbx
    ret

# at(descriptor, index) -> &slot. Preserve all three incoming arguments
# for use by take. Bound failure precedes any mutation or destruction.
.global at
at:
.Lat:
    cmp rsi, [rdi+LEN]
    jae .Ltrap
    mov rax, [rdi+WIDTH]
    imul rax, rsi
    add rax, [rdi+DATA]
    ret

# put(descriptor, index, &value). Drop the displaced tree before writing.
.global put
put:
    push rbx
    push r12
    push r13
    mov rbx, rdi
    mov r12, rdx
    call .Lat
    mov r13, rax
    cmp qword ptr [rbx+DROP], 0
    je .Linstall
    mov rdi, r13
    call [rbx+DROP]
.Linstall:
    mov rdi, r13
    mov rsi, r12
    mov rcx, [rbx+WIDTH]
    rep movsb
    pop r13
    pop r12
    pop rbx
    ret

# take(descriptor, index, &result). Copy the selected owner out first.
# Shift later slots forward in increasing address order, leaving the
# previous last slot outside len. No drop occurs during this transfer.
.global take
take:
    sub rsp, 8
    call .Lat
    add rsp, 8
    mov r8, rdi
    mov r9, rsi
    mov rdi, rdx
    mov rsi, rax
    mov rcx, [r8+WIDTH]
    rep movsb
    dec qword ptr [r8+LEN]
    mov rcx, [r8+LEN]
    sub rcx, r9
    imul rcx, [r8+WIDTH]
    mov rdi, rax
    # RSI already points one whole slot beyond RAX.
    rep movsb
    ret

# drop_buffer(&value). All destructors, including generated record
# destructors, use the address of their argument. Release in reverse order.
.global drop_buffer
drop_buffer:
.Ldrop_buffer:
    push rbx
    push r12
    sub rsp, 8
    mov rbx, [rdi]
    cmp qword ptr [rbx+DROP], 0
    je .Lstorage
.Lchildren:
    cmp qword ptr [rbx+LEN], 0
    je .Lstorage
    dec qword ptr [rbx+LEN]
    mov rdi, [rbx+LEN]
    imul rdi, [rbx+WIDTH]
    add rdi, [rbx+DATA]
    call [rbx+DROP]
    jmp .Lchildren
.Lstorage:
    mov r12, [rbx+ID]
    mov rsi, [rbx+CAP]
    test rsi, rsi
    jz .Ldescriptor
    imul rsi, [rbx+WIDTH]
    mov rdi, [rbx+DATA]
    call .Lunmap
.Ldescriptor:
    mov rdi, rbx
    mov esi, SIZE
    call .Lunmap
    cmp r12, -1
    je .Lfreed
    mov edi, 2
    mov rsi, r12
    lea rdx, [rip+.Ldrop_text]
    mov ecx, 5
    call .Lnumber
.Lfreed:
    add rsp, 8
    pop r12
    pop rbx
    ret

# input() -> descriptor. Read in chunks and zero-extend each raw byte.
# The host owns this slice, whose sentinel ID is outside the user domain.
.global input
input:
    cmp qword ptr [INPUT_PTR], 0
    jne .Lexhausted
    push rbx
    push r12
    push r13
    sub rsp, 4112
    mov edi, 8
    xor esi, esi
    mov rdx, -1
    call .Lnew
    mov rbx, rax
    mov [INPUT_PTR], rax
.Lread:
    xor eax, eax
    xor edi, edi
    lea rsi, [rsp+16]
    mov edx, 4096
    syscall
    cmp rax, -4               # EINTR
    je .Lread
    test rax, rax
    js .Lexhausted
    jz .Leof
    mov r12, rax
    xor r13d, r13d
.Lbyte:
    movzx eax, byte ptr [rsp+r13+16]
    mov [rsp], rax
    mov rdi, rbx
    mov rsi, rsp
    call .Lpush
    inc r13
    cmp r13, r12
    jb .Lbyte
    jmp .Lread
.Leof:
    mov rax, rbx
    add rsp, 4112
    pop r13
    pop r12
    pop rbx
    ret

# Write a whole line, retrying interrupted and short writes.
.Lwrite:
    mov eax, 1
    syscall
    cmp rax, -4
    je .Lwrite
    test rax, rax
    jle .Lio_error
    add rsi, rax
    sub rdx, rax
    jnz .Lwrite
    ret

# out(value). Stdout is the program's output. Stderr records ID and result
# events separately so a prior output remains observable on a later trap.
.global out
out:
    mov rsi, rdi
    mov edi, 1
    xor edx, edx
    xor ecx, ecx
    jmp .Lnumber

.Lcreated:
    mov edi, 2
    mov rsi, [CREATED]
    lea rdx, [rip+.Lcreated_text]
    mov ecx, 8

# (fd, value, prefix, prefix_length). At most 8 + 20 + 1 bytes.
.Lnumber:
    sub rsp, 40
    mov r8d, edi
    mov rax, rsi
    mov r9, rdx
    mov r10, rcx
    lea rdi, [rsp+39]
    mov byte ptr [rdi], 10
    mov ecx, 10
.Ldigit:
    xor edx, edx
    div rcx
    add dl, '0'
    dec rdi
    mov [rdi], dl
    test rax, rax
    jnz .Ldigit
    sub rdi, r10
    mov rdx, rdi
    mov rsi, r9
    mov rcx, r10
    rep movsb
    mov rsi, rdx
    lea rdx, [rsp+40]
    sub rdx, rsi
    mov edi, r8d
    call .Lwrite
    add rsp, 40
    ret

# finish(result). Mapping balance is checked independently of ID logging.
.global finish
finish:
    push rdi
    cmp qword ptr [INPUT_PTR], 0
    je .Lbalance
    mov edi, INPUT_PTR
    call .Ldrop_buffer
.Lbalance:
    cmp qword ptr [MAP_COUNT], 0
    jne .Lexhausted
    call .Lcreated
    mov edi, 2
    mov rsi, [rsp]
    lea rdx, [rip+.Lresult_text]
    mov ecx, 7
    call .Lnumber
    xor edi, edi
    jmp .Lexit

# Both failure paths accept jumps as well as calls. Never unwind.
.global trap
trap:
.Ltrap:
    and rsp, -16
    call .Lcreated
    mov edi, 2
    lea rsi, [rip+.Ltrap_text]
    mov edx, 5
    call .Lwrite
    mov edi, 101
    jmp .Lexit

.global exhausted
exhausted:
.Lexhausted:
    and rsp, -16
    mov edi, 2
    lea rsi, [rip+.Lresource_text]
    mov edx, 15
    call .Lwrite
.Lio_error:
    mov edi, 102
.Lexit:
    mov eax, 60
    syscall
    ud2

.Ldrop_text:     .ascii "drop "
.Lcreated_text:  .ascii "created "
.Lresult_text:   .ascii "result "
.Ltrap_text:     .ascii "trap\n"
.Lresource_text: .ascii "resource limit\n"

.section .note.GNU-stack,"",@progbits
