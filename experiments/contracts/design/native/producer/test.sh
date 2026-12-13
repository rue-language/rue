#!/bin/sh
# Validate the untrusted producer independently of both the Lean model
# and the Rust compiler. No candidate machine code runs in this test.
set -eu
if [ "$#" -ne 1 ]; then
    echo "usage: sh producer/test.sh /path/to/choosec" >&2
    exit 2
fi
compiler=$1
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT

source_file() {
    printf 'module Kernel;

fn choose(a: u64, b: u64, c: u64, d: u64) -> u64 no_panic {
    %s
}

pub fn main(borrow input: [u64]) -> u64 {
    return choose(input[0], input[1], input[2], input[3]);
}
' "$1"
}

compile() {
    source_file "$1" > "$t/in"
    PATH='' "$compiler" < "$t/in" > "$t/out"
    test -s "$t/out"
}

invalid=0
reject_file() {
    status=0
    "$compiler" < "$t/in" > "$t/out" 2> "$t/err" || status=$?
    if [ "$status" != 2 ] || [ -s "$t/out" ]; then
        echo "expected rejection with no candidate bytes, got exit $status" >&2
        head -c 300 "$t/in" >&2
        exit 1
    fi
    invalid=$((invalid + 1))
}

reject() {
    source_file "$1" > "$t/in"
    reject_file
}

# Assemble a second implementation from register names and condition
# mnemonics. Local numerical labels allow the cases to share one file.
echo '.text' > "$t/expected.s"
compare() {
    compile "$1"
    cat "$t/out" >> "$t/all.bin"
    printf '%s\n' "$2" >> "$t/expected.s"
}

reg() {
    case "$1" in
        a) echo %rdi ;;
        b) echo %rsi ;;
        c) echo %rdx ;;
        d) echo %rcx ;;
    esac
}

count=0
for op in '<' '<=' '>' '>=' '==' '!='; do
    case "$op" in
        '<')  branch=jae ;;
        '<=') branch=ja ;;
        '>')  branch=jbe ;;
        '>=') branch=jb ;;
        '==') branch=jne ;;
        '!=') branch=je ;;
    esac
    for lhs in a b c d; do
        for rhs in a b c d; do
            x=$(reg "$lhs")
            y=$(reg "$rhs")
            compare "if $lhs $op $rhs { return $lhs; } else { return $rhs; }" \
                "cmp $y, $x; $branch 1f; mov $x, %rax; ret; 1: mov $y, %rax; ret"
            count=$((count + 1))
        done
    done
done
i=0
while [ "$i" -lt 256 ]; do
    compare "return $i;" "mov \$$i, %eax; ret"
    i=$((i + 1))
done
compare 'if a < b { return b - a; } else { return a - b; }' '
    cmp %rsi, %rdi; jae 1f
    mov %rsi, %rax; sub %rdi, %rax; ret
1:  mov %rdi, %rax; sub %rsi, %rax; ret'
compare 'if c >= d { if a != b { return c - d; } else { return b - a; } } else { return d - c; }' '
    cmp %rcx, %rdx; jb 2f
    cmp %rsi, %rdi; je 1f
    mov %rdx, %rax; sub %rcx, %rax; ret
1:  mov %rsi, %rax; sub %rdi, %rax; ret
2:  mov %rcx, %rax; sub %rdx, %rax; ret'
as --64 "$t/expected.s" -o "$t/expected.o"
objcopy -O binary -j .text "$t/expected.o" "$t/expected.bin"
cmp "$t/expected.bin" "$t/all.bin"
echo "PASS $count register comparisons, $i constants and two guarded trees agree byte-for-byte with GNU as"

# Preserve ancestor facts but never pass a true-arm fact into the false arm.
compile 'if b == c { return b - c; } else { return d - d; }'
compile 'if a <= c { return c - a; } else { return a - c; }'
compile 'if a > b { return a - b; } else { return b - a; }'
compile 'if a == a { if a == b { return b - a; } else { return a - a; } } else { return 1; }'
reject 'return a - b;'
reject 'if a < b { return b - a; } else { return b - a; }'
reject 'if a != b { return a - b; } else { return 0; }'
reject 'if a == b { return b - a; } else { return b - a; }'
reject 'if a <= b { if b < c { return b; } else { return 0; } } else { return c - b; }'

# Every nested false branch adds nine bytes to a four-byte leaf. A
# constant leaf adds two more, a subtraction adds three. 121+6 and 121+7
# straddle the exact limit of the positive signed branch displacement.
arm() {
    body='return d;'
    j=0
    while [ "$j" -lt 13 ]; do
        case "$j" in
            0 | 1) leaf='return 0;' ;;
            2) leaf="$1" ;;
            *) leaf='return c;' ;;
        esac
        body="if b < c { $leaf } else { $body }"
        j=$((j + 1))
    done
    echo "$body"
}
compile "if a > b { $(arm 'return 1;') } else { return 2; }"
test "$(od -An -tu1 -j4 -N1 "$t/out" | tr -d ' ')" = 127
reject "if a > b { $(arm 'return a - b;') } else { return 2; }"

tree='return d;'
i=0
while [ "$i" -lt 64 ]; do
    tree="if c >= a { return c - a; } else { $tree }"
    i=$((i + 1))
done
compile "$tree"
reject "if a != b { return c; } else { $tree }"
echo 'PASS path-local subtraction facts, 127/128 branch displacement and 64/65 decision depth'

reject 'return 256;'
reject 'return 18446744073709551615;'
reject 'return 18446744073709551616;'
reject 'return a + a;'
reject 'returning a;'
reject 'return ax;'
reject 'return a'
reject 'if a == b { return c; }'
reject 'if a = b { return c; } else { return d; }'
reject 'return a; return b;'
reject 'return d; } pub fn injected() -> u64 { return 0;'
reject ''
for edit in 's/Kernel/Kernels/' 's/choose(/chooseX(/' 's/input\[3\]/input[0]/' 's/ no_panic//' 's/borrow //'; do
    source_file 'return c;' | sed "$edit" > "$t/in"
    reject_file
done
source_file 'return c;' > "$t/in"
printf '\000' >> "$t/in"
reject_file
source_file 'return c;' > "$t/in"
bytes=$(wc -c < "$t/in")
head -c "$((1048576 - bytes))" /dev/zero | tr '\000' ' ' >> "$t/in"
"$compiler" < "$t/in" > "$t/out"
test "$(wc -c < "$t/out")" -eq 4
printf ' ' >> "$t/in"
reject_file
source_file 'return d;' > "$t/in"
status=0
"$compiler" < "$t/in" > /dev/full || status=$?
test "$status" = 1
echo "PASS $invalid negative cases with no output, 1 MiB boundary and failing output stream"

# A single comparison and a subtraction use at most four variables.
# Replacing distinct values with their ranks preserves every ordering
# and equality. Enumerate ranks 0..3 to predict whether *any* execution
# can underflow, without copying the producer's order-fact rules.
awk '
function holds(x, op, y) {
    if (op == "<")  return x < y
    if (op == "<=") return x <= y
    if (op == ">")  return x > y
    if (op == ">=") return x >= y
    if (op == "==") return x == y
    return x != y
}
function unsafe(x, op, y, side, p, q) {
    for (v["a"]=0; v["a"]<4; v["a"]++)
    for (v["b"]=0; v["b"]<4; v["b"]++)
    for (v["c"]=0; v["c"]<4; v["c"]++)
    for (v["d"]=0; v["d"]<4; v["d"]++)
        if (holds(v[x],op,v[y]) == side && v[p] < v[q]) return 1
    return 0
}
BEGIN {
    split("a b c d", args)
    split("< <= > >= == !=", ops)
    for (i in args) for (j in args) if (i != j)
    for (k in ops) for (r in args) for (s in args)
    for (side=0; side<2; side++) {
        x=args[i]; y=args[j]; op=ops[k]
        p=args[r]; q=args[s]; diff=p " - " q
        result = unsafe(x,op,y,side,p,q) ? 2 : 0
        printf "%d if %s %s %s { return %s; } else { return %s; }\n", \
            result, x, op, y, (side ? diff : "0"), (side ? "0" : diff)
    }
}' > "$t/candidates"
checked=0
accepted=0
while read -r expected body; do
    source_file "$body" > "$t/in"
    status=0
    "$compiler" < "$t/in" > "$t/out" 2> "$t/err" || status=$?
    if [ "$status" != "$expected" ]; then
        echo "expected status $expected, saw $status for $body" >&2
        exit 1
    fi
    if [ "$expected" = 0 ]; then
        test -s "$t/out"
        accepted=$((accepted + 1))
    else
        test ! -s "$t/out"
    fi
    checked=$((checked + 1))
done < "$t/candidates"
test "$checked" = 2304
test "$accepted" = 720
echo "PASS $checked guarded subtractions matched order enumeration, $accepted accepted"
