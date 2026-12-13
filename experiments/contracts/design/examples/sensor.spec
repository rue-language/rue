spec main over [0, 1, 2, 127, 128, 255] through 4;

module Reference;
capability Report { fn emit!(value: u64) }

// Independent one-pass implementation. Count discards as they happen.
pub fn main!(borrow input: [u64], using out: Report) -> u64 {
    let mut last: u64 = 0;
    let mut discarded: u64 = 0;
    for i in 0..input.len() {
        let x = input[i];
        if x == 0 {
            discarded = discarded + 1;
        } else {
            if x > 127 {
                discarded = discarded + 1;
            } else {
                if x == last {
                    discarded = discarded + 1;
                } else {
                    out.emit!(x);
                    last = x;
                }
            }
        }
    }
    out.emit!(discarded);
    return input.len() - discarded;
}
