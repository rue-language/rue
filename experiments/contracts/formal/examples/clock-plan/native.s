.text
.globl rue_checked
.type rue_checked, @function
rue_checked:
cmpq $1, %rsi
jne .Lreject
testq %rdx, %rdx
jz .Lreject
testq %rdi, %rdi
jz .Lreject
subq $8, %rsp
movq 0(%rdi), %rax
movabsq $86399, %rcx
cmpq %rcx, %rax
ja .Ldomain
movq %rax, 0(%rsp)
movq %rdx, %r8
.Lbody:
# plan 0: load 0
pushq 0(%rsp)
# plan 9: push 86340
movabsq $86340, %rax
pushq %rax
# plan 18: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jb .Lno_18
# plan 19: load 0
pushq 0(%rsp)
# plan 28: push 86340
movabsq $86340, %rax
pushq %rax
# plan 37: -
popq %rcx
popq %rax
subq %rcx, %rax
pushq %rax
jmp .Lend_18
.Lno_18:
# plan 39: load 0
pushq 0(%rsp)
# plan 48: push 60
movabsq $60, %rax
pushq %rax
# plan 57: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
.Lend_18:
.Lreturn:
popq %rax
movq %rax, (%r8)
xorl %eax, %eax
addq $8, %rsp
ret
.Ldomain:
addq $8, %rsp
.Lreject:
movl $1, %eax
ret
.size rue_checked, .-rue_checked
.section .note.GNU-stack,"",@progbits
