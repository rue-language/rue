spec main over [0, 12, 13, 241] through 4;

module Occupancy;

capability Invoice { fn print!(value: u64) }

// Count every requested cell. Pay only for the first request in each cell.
pub fn main!(borrow input: [u64], using out: Invoice) -> u64 {
    let mut cells: Buffer<u64> = [];
    for t in 0..240 {
        cells.push!(0);
    }

    let mut accepted: u64 = 0;
    let mut rejected: u64 = input.len() % 2;
    let mut busy: u64 = 0;
    let mut peak: u64 = 0;
    let mut requested: u64 = 0;
    let mut charge: u64 = 0;
    for pair in 0..input.len() / 2 {
        let start = input[pair * 2];
        let finish = input[pair * 2 + 1];
        if start >= finish {
            rejected = rejected + 1;
        } else {
            if finish > cells.len() {
                rejected = rejected + 1;
            } else {
                accepted = accepted + 1;
                for slot in start..finish {
                    let count = cells[slot] + 1;
                    cells.set!(slot, count);
                    requested = requested + 1;
                    if count > peak {
                        peak = count;
                    }
                    if count == 1 {
                        busy = busy + 1;
                        charge = charge + 2;
                        if busy <= 12 {
                            charge = charge + 1;
                        }
                    }
                }
            }
        }
    }
    out.print!(accepted);
    out.print!(rejected);
    out.print!(busy);
    out.print!(peak);
    out.print!(requested);
    out.print!(charge);
    return charge;
}
