.text
.globl rue_checked
.type rue_checked, @function
rue_checked:
cmpq $3, %rsi
jne .Lreject
testq %rdx, %rdx
jz .Lreject
testq %rdi, %rdi
jz .Lreject
subq $24, %rsp
movq 0(%rdi), %rax
movq %rax, 0(%rsp)
movq 8(%rdi), %rax
movq %rax, 8(%rsp)
movq 16(%rdi), %rax
movq %rax, 16(%rsp)
movq %rdx, %r8
.Lbody:
.Lunit_0:
# plan 0: load 0
pushq 0(%rsp)
# plan 9: push 0
movabsq $0, %rax
pushq %rax
# plan 18: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_0_18
# plan 19: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_0_18
.Lno_0_18:
# plan 29: load 0
pushq 0(%rsp)
# plan 38: push 9999
movabsq $9999, %rax
pushq %rax
# plan 47: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jbe .Lno_0_47
# plan 48: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_0_47
.Lno_0_47:
# plan 58: load 1
pushq 8(%rsp)
# plan 67: push 0
movabsq $0, %rax
pushq %rax
# plan 76: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_0_76
# plan 77: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_0_76
.Lno_0_76:
# plan 87: load 1
pushq 8(%rsp)
# plan 96: push 12
movabsq $12, %rax
pushq %rax
# plan 105: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jbe .Lno_0_105
# plan 106: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_0_105
.Lno_0_105:
# plan 116: load 2
pushq 16(%rsp)
# plan 125: push 0
movabsq $0, %rax
pushq %rax
# plan 134: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_0_134
# plan 135: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_0_134
.Lno_0_134:
# plan 145: load 2
pushq 16(%rsp)
# plan 154: push 31
movabsq $31, %rax
pushq %rax
# plan 163: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jbe .Lno_0_163
# plan 164: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_0_163
.Lno_0_163:
# plan 174: load 2
pushq 16(%rsp)
# plan 183: load 0
pushq 8(%rsp)
# plan 192: load 1
pushq 24(%rsp)
# plan 201: call 4 (2)
call .Lunit_4
addq $16, %rsp
pushq %rax
# plan 218: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jbe .Lno_0_218
# plan 219: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_0_218
.Lno_0_218:
# plan 229: load 0
pushq 0(%rsp)
# plan 238: call 1 (1)
call .Lunit_1
addq $8, %rsp
pushq %rax
# plan 255: load 0
pushq 8(%rsp)
# plan 264: load 1
pushq 24(%rsp)
# plan 273: call 2 (2)
call .Lunit_2
addq $16, %rsp
pushq %rax
# plan 290: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
# plan 291: load 2
pushq 24(%rsp)
# plan 300: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
.Lend_0_218:
.Lend_0_163:
.Lend_0_134:
.Lend_0_105:
.Lend_0_76:
.Lend_0_47:
.Lend_0_18:
.Lreturn:
popq %rax
movq %rax, (%r8)
xorl %eax, %eax
addq $24, %rsp
ret
.Lreject:
movl $1, %eax
ret
.size rue_checked, .-rue_checked
.Lunit_5:
# plan 0: load 0
pushq 8(%rsp)
# plan 9: push 400
movabsq $400, %rax
pushq %rax
# plan 18: %
popq %rcx
popq %rax
xorl %edx, %edx
divq %rcx
pushq %rdx
# plan 19: push 0
movabsq $0, %rax
pushq %rax
# plan 28: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_5_28
# plan 29: push 1
movabsq $1, %rax
pushq %rax
jmp .Lend_5_28
.Lno_5_28:
# plan 39: load 0
pushq 8(%rsp)
# plan 48: push 100
movabsq $100, %rax
pushq %rax
# plan 57: %
popq %rcx
popq %rax
xorl %edx, %edx
divq %rcx
pushq %rdx
# plan 58: push 0
movabsq $0, %rax
pushq %rax
# plan 67: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_5_67
# plan 68: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_5_67
.Lno_5_67:
# plan 78: load 0
pushq 8(%rsp)
# plan 87: push 4
movabsq $4, %rax
pushq %rax
# plan 96: %
popq %rcx
popq %rax
xorl %edx, %edx
divq %rcx
pushq %rdx
# plan 97: push 0
movabsq $0, %rax
pushq %rax
# plan 106: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_5_106
# plan 107: push 1
movabsq $1, %rax
pushq %rax
jmp .Lend_5_106
.Lno_5_106:
# plan 117: push 0
movabsq $0, %rax
pushq %rax
.Lend_5_106:
.Lend_5_67:
.Lend_5_28:
popq %rax
ret
.Lunit_4:
# plan 0: load 1
pushq 8(%rsp)
# plan 9: push 2
movabsq $2, %rax
pushq %rax
# plan 18: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_4_18
# plan 19: push 28
movabsq $28, %rax
pushq %rax
# plan 28: load 0
pushq 24(%rsp)
# plan 37: call 5 (1)
call .Lunit_5
addq $8, %rsp
pushq %rax
# plan 54: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
jmp .Lend_4_18
.Lno_4_18:
# plan 56: load 1
pushq 8(%rsp)
# plan 65: push 4
movabsq $4, %rax
pushq %rax
# plan 74: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_4_74
# plan 75: push 30
movabsq $30, %rax
pushq %rax
jmp .Lend_4_74
.Lno_4_74:
# plan 85: load 1
pushq 8(%rsp)
# plan 94: push 6
movabsq $6, %rax
pushq %rax
# plan 103: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_4_103
# plan 104: push 30
movabsq $30, %rax
pushq %rax
jmp .Lend_4_103
.Lno_4_103:
# plan 114: load 1
pushq 8(%rsp)
# plan 123: push 9
movabsq $9, %rax
pushq %rax
# plan 132: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_4_132
# plan 133: push 30
movabsq $30, %rax
pushq %rax
jmp .Lend_4_132
.Lno_4_132:
# plan 143: load 1
pushq 8(%rsp)
# plan 152: push 11
movabsq $11, %rax
pushq %rax
# plan 161: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_4_161
# plan 162: push 30
movabsq $30, %rax
pushq %rax
jmp .Lend_4_161
.Lno_4_161:
# plan 172: push 31
movabsq $31, %rax
pushq %rax
.Lend_4_161:
.Lend_4_132:
.Lend_4_103:
.Lend_4_74:
.Lend_4_18:
popq %rax
ret
.Lunit_1:
# plan 0: load 0
pushq 8(%rsp)
# plan 9: push 1
movabsq $1, %rax
pushq %rax
# plan 18: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
jne .Lno_1_18
# plan 19: push 0
movabsq $0, %rax
pushq %rax
jmp .Lend_1_18
.Lno_1_18:
# plan 29: load 0
pushq 8(%rsp)
# plan 38: push 1
movabsq $1, %rax
pushq %rax
# plan 47: -
popq %rcx
popq %rax
subq %rcx, %rax
pushq %rax
# plan 48: enter
# plan 49: push 365
movabsq $365, %rax
pushq %rax
# plan 58: load 0
pushq 8(%rsp)
# plan 67: *
popq %rcx
popq %rax
mulq %rcx
pushq %rax
# plan 68: load 0
pushq 8(%rsp)
# plan 77: push 4
movabsq $4, %rax
pushq %rax
# plan 86: /
popq %rcx
popq %rax
xorl %edx, %edx
divq %rcx
pushq %rax
# plan 87: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
# plan 88: load 0
pushq 8(%rsp)
# plan 97: push 400
movabsq $400, %rax
pushq %rax
# plan 106: /
popq %rcx
popq %rax
xorl %edx, %edx
divq %rcx
pushq %rax
# plan 107: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
# plan 108: load 0
pushq 8(%rsp)
# plan 117: push 100
movabsq $100, %rax
pushq %rax
# plan 126: /
popq %rcx
popq %rax
xorl %edx, %edx
divq %rcx
pushq %rax
# plan 127: -
popq %rcx
popq %rax
subq %rcx, %rax
pushq %rax
# plan 128: leave
popq %rax
movq %rax, (%rsp)
.Lend_1_18:
popq %rax
ret
.Lunit_3:
# plan 0: push 153
movabsq $153, %rax
pushq %rax
# plan 9: load 0
pushq 16(%rsp)
# plan 18: *
popq %rcx
popq %rax
mulq %rcx
pushq %rax
# plan 19: push 2
movabsq $2, %rax
pushq %rax
# plan 28: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
# plan 29: push 5
movabsq $5, %rax
pushq %rax
# plan 38: /
popq %rcx
popq %rax
xorl %edx, %edx
divq %rcx
pushq %rax
popq %rax
ret
.Lunit_2:
# plan 0: load 1
pushq 8(%rsp)
# plan 9: push 2
movabsq $2, %rax
pushq %rax
# plan 18: branch
popq %rcx
popq %rax
cmpq %rcx, %rax
ja .Lno_2_18
# plan 19: load 1
pushq 8(%rsp)
# plan 28: push 1
movabsq $1, %rax
pushq %rax
# plan 37: -
popq %rcx
popq %rax
subq %rcx, %rax
pushq %rax
# plan 38: push 31
movabsq $31, %rax
pushq %rax
# plan 47: *
popq %rcx
popq %rax
mulq %rcx
pushq %rax
jmp .Lend_2_18
.Lno_2_18:
# plan 49: load 1
pushq 8(%rsp)
# plan 58: push 3
movabsq $3, %rax
pushq %rax
# plan 67: -
popq %rcx
popq %rax
subq %rcx, %rax
pushq %rax
# plan 68: call 3 (1)
call .Lunit_3
addq $8, %rsp
pushq %rax
# plan 85: push 59
movabsq $59, %rax
pushq %rax
# plan 94: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
# plan 95: load 0
pushq 24(%rsp)
# plan 104: call 5 (1)
call .Lunit_5
addq $8, %rsp
pushq %rax
# plan 121: +
popq %rcx
popq %rax
addq %rcx, %rax
pushq %rax
.Lend_2_18:
popq %rax
ret
.section .note.GNU-stack,"",@progbits
