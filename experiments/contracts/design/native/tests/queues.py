"""Generate small queue programs and the corresponding list-based oracle."""

from random import Random

from .cases import Source, Trial

PRELUDE = """module Delivery;
struct Line { pack:Buffer<u64>, marker:Buffer<bool> }
capability Report { fn emit!(n:u64) }
fn make(n:u64)->Line {
  let mut m:Buffer<bool> = [];
  m.push!(n%2==0);
  let mut p:Buffer<u64> = [];
  p.push!(n);
  return Line {pack:move p,marker:move m};
}
pub fn main!(borrow data:[u64],using out:Report)->u64 {
  let mut a:Buffer<Line> = [];
  let mut b:Buffer<Line> = [];
  let mut c:Buffer<Line> = [];
"""


def generated(i):
    rand = Random(7919 + i)
    src = PRELUDE
    groups = {k: [] for k in "abc"}
    # Each line allocates marker before pack, then declares pack first.
    # Reverse field destruction therefore releases marker before pack.
    drops = []
    expected = []
    created = 3
    for _ in range(rand.randrange(1, 50)):
        k, other = rand.sample("abc", 2)
        queue = groups[k]
        dest = groups[other]
        op = rand.choice("aacrdosp") if queue else "a"
        pos = rand.randrange(len(queue) or 1)
        if op in "as":
            tag = rand.randrange(2**64)
            line = (tag, created, created + 1)
            created += 2
            if op == "a":
                src += f"{k}.push!(make({tag}));\n"
                queue.append(line)
            else:
                src += f"{k}.set!({pos},make({tag}));\n"
                drops.extend(queue[pos][1:])
                queue[pos] = line
        elif op == "p" and dest:
            idx = rand.randrange(len(dest))
            src += f"{other}.set!({idx},{k}.remove!({pos}));\n"
            drops.extend(dest[idx][1:])
            dest[idx] = queue.pop(pos)
        elif op == "r":
            src += f"{other}.push!({k}.remove!({pos}));\n"
            dest.append(queue.pop(pos))
        elif op == "d":
            src += f"if true {{let w={k}.remove!({pos});out.emit!(w.pack[0]);}}\n"
            line = queue.pop(pos)
            expected.append(line[0])
            drops.extend(line[1:])
        elif op == "o":
            src += f"out.emit!({k}[{pos}].pack[0]);\n"
            expected.append(queue[pos][0])
        else:
            src += f"for w in borrow {k} {{if w.marker[0] {{out.emit!(w.pack[0]);}}}}\n"
            expected.extend(n for n, _, _ in queue if n % 2 == 0)
    k = rand.choice("abc")
    src += f"""let mut picked:Buffer<Line>=[];
    let mut j:u64=0;
    for w in move {k} {{
      if j==data[0] {{ return w.pack[0]; }}
      j=j+1;
      if w.marker[0] {{
        picked.push!(move w);
      }}
    }}
    for item in borrow picked {{out.emit!(item.pack[0]);}}
    return picked.len();
    }}
    """

    def result(b):
        releases = drops.copy()
        printed = expected.copy()
        picked = []
        queue = groups[k]
        for j, line in enumerate(queue):
            if j == b[0]:
                ret = line[0]
                releases.extend(line[1:])
                for w in queue[j + 1 :][::-1]:
                    releases.extend(w[1:])
                break
            if line[0] % 2 == 0:
                picked.append(line)
            else:
                releases.extend(line[1:])
        else:
            ret = len(picked)
            printed.extend(w[0] for w in picked)
        releases.append("abc".index(k))
        for w in reversed(picked):
            releases.extend(w[1:])
        releases.append(created)
        for name in "cba":
            if name == k:
                continue
            for w in reversed(groups[name]):
                releases.extend(w[1:])
            releases.append("abc".index(name))
        return {
            "output": printed,
            "created": created + 1,
            "result": ret,
            "trap": False,
            "drops": releases,
        }

    return src, result


def queues():
    for seed in range(128):
        source, predict = generated(seed)
        rows = [bytes([b]) for b in (0, 1, 2, 3, 10, 255)]
        yield Trial(Source(f"queues-{seed}", [source]), rows, predict)
