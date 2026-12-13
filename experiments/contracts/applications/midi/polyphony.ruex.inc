// Alternate output pass for events.ruex. Compose with polyphony.py --emit.
struct KeyChange { slot: u16 < 2048, down: bool }
enum Gesture { Key(KeyChange), Other }
struct Reading { tick: u64, gesture: Gesture }
struct Effect { count: u32, started: bool, stopped: bool, repeat: bool, stray: bool }

fn note_slot(channel: u8, borrow note: Note) -> u16 no_panic
    requires channel < 16 ensures result < 2048
{
    u16(channel) * u16(128) + u16(note.key)
}

fn key_change(channel: u8, borrow command: Command) -> Gesture no_panic
    requires channel < 16
{
    match command {
        Command.Key(n) => {
            let index = note_slot(channel, borrow n);
            Gesture.Key(KeyChange { slot: index, down: n.down })
        },
        Command.Pressure(p) => { Gesture.Other },
        Command.Control(p) => { Gesture.Other },
        Command.Program(p) => { Gesture.Other },
        Command.Touch(t) => { Gesture.Other },
        Command.Bend(b) => { Gesture.Other }
    }
}

fn gesture(borrow event: Event) -> Gesture no_panic {
    match event {
        Event.Channel(v) => { key_change(v.channel, borrow v.command) },
        Event.Info(m) => { Gesture.Other },
        Event.System(s) => { Gesture.Other },
        Event.Invalid => { Gesture.Other }
    }
}

fn observe(borrow frame: Frame) -> Reading no_panic {
    Reading { tick: frame.position.tick, gesture: gesture(borrow frame.event) }
}

// The stream adapter caps input at 16 MiB, so there are fewer than 2^32
// events. Saturate even if a helper is invoked independently on larger data.
fn inc(n: u32) -> u32 no_panic {
    if n == u32(4294967295) { n } else { n + u32(1) }
}

fn dec(n: u32) -> u32 no_panic {
    if n == u32(0) { n } else { n - u32(1) }
}

fn unchanged() -> Effect no_panic {
    Effect { count: u32(0), started: false, stopped: false, repeat: false, stray: false }
}

// A repeated attack on a key still held requires a second release.
fn transition(borrow count: u32, borrow change: KeyChange) -> Effect no_panic {
    let held = count > u32(0);
    let down = change.down;
    Effect {
        count: if down { inc(count) } else { dec(count) },
        started: down, stopped: !down && held,
        repeat: down && held, stray: !down && !held
    }
}

fn extend(borrow tick: u64, previous: u64, busy: u64) -> u64 no_panic {
    if tick < previous { return busy; }
    let span = tick - previous;
    if busy > 18446744073709551615 - span { return 18446744073709551615; }
    busy + span
}

fn report!(borrow out: Console, division: u16, last: u64, busy: u64, starts: u32,
           repeats: u32, stray: u32, held: u32, peak: u32, first_peak: u64) -> u64
    no_panic ensures result == 0
{
    out.write!("metric,value\nppqn,"); out.print!(division);
    out.write!("duration_ticks,"); out.print!(last);
    out.write!("busy_ticks,"); out.print!(busy);
    out.write!("attacks,"); out.print!(starts);
    out.write!("repeated_attacks,"); out.print!(repeats);
    out.write!("unmatched_releases,"); out.print!(stray);
    out.write!("held_at_end,"); out.print!(held);
    out.write!("peak_notes,"); out.print!(peak);
    out.write!("first_peak_tick,"); out.print!(first_peak);
    0
}

fn timeline!(borrow out: Console, borrow frames: [Frame], division: u16) -> u64
    no_panic ensures result == 0
{
    let mut keys: Buffer<u32> = [];
    for j in 0..2048 { keys.push!(u32(0)); }
    let mut active: u32 = u32(0);
    let mut starts: u32 = u32(0);
    let mut repeats: u32 = u32(0);
    let mut stray: u32 = u32(0);
    let mut peak: u32 = u32(0);
    let mut first_peak: u64 = 0;
    let mut last: u64 = 0;
    let mut busy: u64 = 0;
    for i in 0..frames.len() {
        // Charge the time BEFORE this event to the preceding set of notes.
        busy = if active > u32(0) {
            extend(borrow frames[i].position.tick, last, busy)
        } else { busy };
        let reading = observe(borrow frames[i]);
        let effect = match reading.gesture {
            Gesture.Other => { unchanged() },
            Gesture.Key(change) => {
                let slot = u64(change.slot);
                if slot < keys.len() {
                    let next = transition(borrow keys[slot], borrow change);
                    // The shared loan of the counter ended at the call above.
                    keys.set!(slot, next.count);
                    next
                } else { unchanged() }
            }
        };
        last = reading.tick;
        starts = if effect.started { inc(starts) } else { starts };
        repeats = if effect.repeat { inc(repeats) } else { repeats };
        stray = if effect.stray { inc(stray) } else { stray };
        active = if effect.started { inc(active) } else {
            if effect.stopped { dec(active) } else { active }
        };
        first_peak = if active > peak { last } else { first_peak };
        peak = if active > peak { active } else { peak };
    }
    report!(borrow out, division, last, busy, starts, repeats, stray, active, peak, first_peak)
}
