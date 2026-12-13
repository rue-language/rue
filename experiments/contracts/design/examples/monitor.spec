spec main over [0, 1, 2, 17, 100, 101] through 4;

module Ratios;

// Keep the largest ratio to the previous sample. Starting at 100%
// ignores falling or flat readings. Subtract the baseline just once.
pub fn main(borrow input: [u64]) -> u64 no_panic {
    let mut previous = 0;
    let mut high = 100;
    for x in borrow input {
        let y = previous;
        if y != 0 && x <= 100 {
            let ratio = 100 * x / y;
            if ratio > high { high = ratio; }
        }
        previous = x;
    }
    let best = high;
    if best <= 100 { return 0; }
    return best - 100;
}
