#!/bin/sh
# Exercise the embedded blob directly, independently of the Rust code generator.
# sh test_runtime.sh OUT_DIR writes a self-contained assembly probe in OUT_DIR.
set -eu
export LC_ALL=C
sh "$(dirname "$0")/runtime.sh" "$1"
cd "$1"
awk '{print ".set rt_" $1 ", blob + " $3}' runtime.sym > probe.s
cat >> probe.s <<'ASM'
.intel_syntax noprefix
.bss
.zero 4096
.text
.fill 37,1,0x90
blob:
.incbin "runtime.bin"
.global ordinary, empty_input, nested, panic, bad_at, bad_put, bad_take, overflow, leak

ordinary:
    mov rdi,-1
    call rt_finish
empty_input:
    call rt_input
    mov rdi,[rax]
    call rt_finish

# Check a read crossing two chunk boundaries. Keep a buffer of three-word
# records in RBX, moving them through growth, replacement and stable removal.
nested:
    sub rsp,32
    call rt_input
    mov rbx,rax
    mov rdi,[rbx]
    call rt_out
    .irp idx,4095,4096,8192
        mov rdi,rbx
        mov esi,\idx
        call rt_at
        mov rdi,[rax]
        call rt_out
    .endr
    mov edi,24
    lea rsi,[rip+drop_record]
    call rt_create
    mov rbx,rax
    mov [rsp+24],rax
    mov r12d,1
next:
    mov edi,8
    xor esi,esi
    call rt_create
    mov [rsp],r12
    mov [rsp+8],rax
    mov [rsp+16],r12
    mov rdi,rax
    mov rsi,rsp
    call rt_push
    mov rdi,rbx
    cmp r12d,11
    je replace
    mov rsi,rsp
    call rt_push
    inc r12d
    jmp next
replace:
    mov esi,9
    mov rdx,rsp
    call rt_put
    mov rdi,rbx
    mov esi,3
    mov rdx,rsp
    call rt_take
    mov rdi,[rsp]
    call rt_out
    mov rdi,[rsp+8]
    xor esi,esi
    call rt_at
    mov rdi,[rax]
    call rt_out
    mov rdi,rbx
    mov esi,8
    call rt_at
    mov rdi,[rax+16]
    call rt_out
    mov rdi,rbx
    mov rsi,rsp
    call rt_push
    lea rdi,[rsp+24]
    call rt_drop_buffer
    xor edi,edi
    call rt_finish
drop_record:
    add rdi,8
    jmp rt_drop_buffer

# Trap while owner 0 is still live. Preserve the earlier release of owner 1.
panic:
    sub rsp,16
    mov edi,8
    xor esi,esi
    call rt_create
    mov edi,8
    xor esi,esi
    call rt_create
    mov [rsp],rax
    mov rdi,rsp
    call rt_drop_buffer
    mov rdi,-1
    call rt_out
    jmp rt_trap

.macro bounds op
bad_\op:
    mov edi,8
    xor esi,esi
    call rt_create
    mov rdi,rax
    mov rsi,-1
    xor edx,edx
    call rt_\op
    ud2
.endm
bounds at
bounds put
bounds take

overflow:
    mov rdi,-1
    xor esi,esi
    call rt_create
    mov rdi,rax
    mov rsi,rsp
    call rt_push
    ud2
leak:
    mov edi,8
    xor esi,esi
    call rt_create
    xor edi,edi
    call rt_finish
ASM
as --64 --fatal-warnings -o probe.o probe.s
check() {
    ld -e "$1" --section-start .bss=0x20000000 -o probe probe.o
    status=0
    ./probe < bytes > stdout 2> stderr || status=$?
    if [ "$status" != "$2" ]; then
        echo "$1 returned $status instead of $2" >&2
        exit 1
    fi
    printf '%b' "$3" > want.stdout
    printf '%b' "$4" > want.stderr
    cmp want.stdout stdout
    cmp want.stderr stderr
    echo "PASS $1"
}
: > bytes
check ordinary 0 '' 'created 0\nresult 18446744073709551615\n'
check empty_input 0 '' 'created 0\nresult 0\n'
check panic 101 '18446744073709551615\n' 'drop 1\ncreated 2\ntrap\n'
for op in at put take; do
    check "bad_$op" 101 '' 'created 1\ntrap\n'
done
check overflow 102 '' 'resource limit\n'
check leak 102 '' 'resource limit\n'

{
    head -c 4095 /dev/zero
    printf '\200\377'
    head -c 4095 /dev/zero
    printf '\001'
} > bytes
check nested 0 '8193\n128\n255\n1\n4\n4\n11\n' \
    'drop 10\ndrop 4\ndrop 11\ndrop 9\ndrop 8\ndrop 7\ndrop 6\ndrop 5\ndrop 3\ndrop 2\ndrop 1\ndrop 0\ncreated 12\nresult 0\n'
