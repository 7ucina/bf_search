//! Parallel iterative deepening for the default scoring weights.
//!
//! Cost = 2^(-score) = (steps + 1) * 2^(minimum length - matched bytes).
//! Best-first reaches a solution after crossing the lowest possible peak
//! cost. Instead of ordering every node, explore all paths below a bound
//! and minimize the peak. On ties prefer shorter code, then fewer steps,
//! then byte order. The bound may shrink during a pass, never below the
//! cost of a real solution. Equal-cost paths must still be explored.
use super::{
    allowed_moves, execute, run_silent, start_pool, Settings, State, DEC, INC, LEFT, OPEN, OUTPUT,
    RIGHT,
};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

// Split at a modest score so even small jobs have enough parallel
// work. The caps bound recursive stack use and storage for the initial
// partition. Fall back to the iterative ordered engine beyond them.
const SPLIT_COST: f64 = 640.;
const MAX_SEEDS: usize = 32768;
const MAX_COST: f64 = (1u64 << 46) as f64;
const MAX_TARGET: usize = 128;

struct Answer {
    cost: f64,
    steps: u64,
    code: String,
}

impl Answer {
    fn key(&self) -> (u64, usize, u64, &str) {
        (self.cost.to_bits(), self.code.len(), self.steps, &self.code)
    }
}

struct Seed {
    state: State,
    worst: f64,
    scale: f64,
    replay: bool,
}

struct Pass<'a> {
    target: &'a [u8],
    cap: u64,
    limit: &'a AtomicU64,
    best: Option<Answer>,
    seeds: Vec<Seed>,
    scratch: Vec<State>,
}

// Vec::clone_from reuses the buffers at this branch depth.
fn copy(to: &mut State, from: &State) {
    to.code.clone_from(&from.code);
    to.tape.left.clone_from(&from.tape.left);
    to.tape.right.clone_from(&from.tape.right);
    to.tape.cell = from.tape.cell;
    to.len = from.len;
    to.correct = from.correct;
    to.pc = from.pc;
    to.steps = from.steps;
}

impl<'a> Pass<'a> {
    fn new(settings: Settings<'a>, limit: &'a AtomicU64) -> Self {
        Self {
            target: settings.target,
            cap: settings.cap,
            limit,
            best: None,
            seeds: Vec::new(),
            scratch: Vec::new(),
        }
    }
    // Nonnegative float bit patterns are ordered as unsigned integers.
    // The bound is just a pruning hint. Answers stay private until join,
    // so stale relaxed reads can only cause extra work.
    #[inline]
    fn bound(&self) -> f64 {
        f64::from_bits(self.limit.load(Ordering::Relaxed))
    }
    fn accept(&mut self, s: &State, cost: f64) {
        if cost > self.bound() {
            return;
        }
        let candidate = Answer {
            cost,
            steps: s.steps,
            code: s.concrete(),
        };
        if self
            .best
            .as_ref()
            .is_none_or(|old| candidate.key() < old.key())
        {
            self.best = Some(candidate);
            self.limit.fetch_min(cost.to_bits(), Ordering::Relaxed);
        }
    }
    // At a hole, reversible operations update the state in place and
    // undo the edit before returning. Only closing a loop may run an
    // arbitrary program, so it gets a reusable scratch state.
    fn visit<const SEED: bool>(
        &mut self,
        s: &mut State,
        mut worst: f64,
        mut scale: f64,
        mut replay: bool,
    ) {
        let mut bound = self.bound();
        if worst > bound || (SEED && self.seeds.len() >= MAX_SEEDS) {
            return;
        }
        loop {
            if SEED && worst >= SPLIT_COST {
                self.seeds.push(Seed {
                    state: s.clone(),
                    worst,
                    scale,
                    replay,
                });
                return;
            }
            if s.code[s.pc] == b'?' {
                break;
            }
            if s.steps >= self.cap {
                return;
            }
            if s.code[s.pc] == b'.' {
                if self.target[s.correct] != s.tape.cell {
                    return;
                }
                s.correct += 1;
                s.pc += 1;
                s.steps += 1;
                scale *= 0.5;
            } else if !run_silent(s, self.cap.min((bound / scale) as u64)) {
                return;
            }
            worst = worst.max(scale * (s.steps as f64 + 1.));
            if worst > bound {
                return;
            }
            if s.correct == self.target.len() {
                self.accept(s, worst);
                return;
            }
        }
        if self.cap - s.steps < (self.target.len() - s.correct) as u64 {
            return;
        }
        let pc = s.pc;
        let top = pc + 1 == s.code.len();
        if top {
            replay = false;
        }
        let prev = pc.checked_sub(1).map(|i| s.code[i]);
        let next = scale * (s.steps as f64 + 2.);
        if next > bound {
            return;
        }
        let target = self.target[s.correct];
        if target == s.tape.cell {
            execute(s, OUTPUT, self.target.len());
            if s.correct == self.target.len() {
                self.accept(s, worst.max(next));
            } else {
                self.visit::<SEED>(s, worst.max(next), scale, true);
            }
            s.code.remove(pc);
            s.pc = pc;
            s.len -= 1;
            s.steps -= 1;
            s.correct -= 1;
            bound = self.bound();
        }

        // With no earlier output or skipped body in the active loop,
        // closing can only reach an outer hole on a zero cell. To emit
        // a nonzero byte from here we need a change and a new dot. If
        // only one change fits, it must itself produce the target.
        let fresh = !replay && target != 0;
        if fresh && (next + scale) * 2. > bound {
            return;
        }
        if next * 2. <= bound {
            let must_match = fresh && (next + 2. * scale) * 4. > bound;
            let mut moves = allowed_moves(s, prev);
            if top && s.tape.left.is_empty() && s.tape.right.is_empty() {
                // Reflect the remaining suffix, or omit motion entirely
                // when the whole tape is blank.
                moves &= !LEFT;
                if s.tape.cell == 0 {
                    moves &= !RIGHT;
                }
            }
            if must_match {
                if target != s.tape.cell.wrapping_add(1) {
                    moves &= !INC;
                }
                if target != s.tape.cell.wrapping_sub(1) {
                    moves &= !DEC;
                }
                if target != s.tape.left.last().copied().unwrap_or(0) {
                    moves &= !LEFT;
                }
                if target != s.tape.right.last().copied().unwrap_or(0) {
                    moves &= !RIGHT;
                }
            }
            if moves != 0 {
                s.code.insert(pc, b'?');
                s.pc += 1;
                s.steps += 1;
                s.len += 1;
                for (action, op, inverse) in [
                    (INC, b'+', b'-'),
                    (DEC, b'-', b'+'),
                    (RIGHT, b'>', b'<'),
                    (LEFT, b'<', b'>'),
                ] {
                    if moves & action != 0 {
                        s.code[pc] = op;
                        s.tape.apply(op);
                        self.visit::<SEED>(s, worst.max(next * 2.), scale * 2., replay);
                        s.tape.apply(inverse);
                    }
                }
                s.code.remove(pc);
                s.pc = pc;
                s.steps -= 1;
                s.len -= 1;
            }
            if next * 4. <= bound
                && !(top && s.tape.cell == 0)
                && prev != Some(b']')
                && (!fresh || (next + scale) * 4. <= bound)
            {
                execute(s, OPEN, self.target.len());
                self.visit::<SEED>(
                    s,
                    worst.max(next * 4.),
                    scale * 4.,
                    replay || s.tape.cell == 0,
                );
                s.code.drain(pc..pc + 3);
                s.pc = pc;
                s.steps -= 1;
                s.len -= 2;
            }
        }
        if !top
            && next <= bound
            && prev != Some(b'[')
            && !(pc + 3 == s.code.len() && s.tape.cell == 0)
        {
            if fresh {
                // After ']' we need at least a change and output. A
                // taken back edge adds a nonempty body and another ']'.
                let extra = if s.tape.cell == 0 { 2. } else { 4. };
                if (next + extra * scale) * 2. > bound {
                    return;
                }
            }
            let mut child = self.scratch.pop().unwrap_or_default();
            copy(&mut child, s);
            child.code.remove(pc);
            self.visit::<SEED>(&mut child, worst, scale, replay);
            self.scratch.push(child);
        }
    }
    fn process(&mut self, seed: &Seed) {
        if seed.worst > self.bound() {
            return;
        }
        let mut s = self.scratch.pop().unwrap_or_default();
        copy(&mut s, &seed.state);
        self.visit::<false>(&mut s, seed.worst, seed.scale, seed.replay);
        self.scratch.push(s);
    }
}

// A straight-line program of wrapping edits and dots gives an upper
// bound without ever allocating that program. Its cost is monotone.
fn direct_cost(settings: Settings<'_>) -> f64 {
    let mut edits = 0;
    let mut from = 0u8;
    for &t in settings.target {
        edits += from.wrapping_sub(t).min(t.wrapping_sub(from)) as usize;
        from = t;
    }
    let steps = edits + settings.target.len();
    if edits <= 46 && steps as u64 <= settings.cap {
        (1u64 << edits) as f64 * (steps + 1) as f64
    } else {
        f64::INFINITY
    }
}

// Keep frequent writes to the work cursor off the cache line shared
// by the read-mostly score bound.
#[repr(align(128))]
struct Cursor(AtomicUsize);

pub(super) fn first(
    settings: Settings<'_>,
    pool: &mut Option<rayon::ThreadPool>,
) -> Option<String> {
    // Each descent either adds code or closes an existing loop. The
    // score bound limits code length to target length + 46.
    if settings.target.len() > MAX_TARGET {
        return None;
    }
    let limit = AtomicU64::new(f64::INFINITY.to_bits());
    let mut split = Pass::new(settings, &limit);
    let mut initial = State {
        code: vec![b'?'],
        ..State::default()
    };
    split.visit::<true>(&mut initial, 1., 1., false);
    if split.seeds.len() >= MAX_SEEDS {
        return None;
    }
    if split.seeds.is_empty() || split.bound() < SPLIT_COST {
        return split.best.map(|answer| answer.code);
    }
    if !start_pool(pool, settings.threads) {
        return None;
    }
    // Try prefixes with more output first to tighten the shared limit
    // early. Workers claim a new subtree as soon as they finish one.
    split
        .seeds
        .sort_by_key(|s| std::cmp::Reverse(s.state.correct));
    let seeds = &split.seeds;
    let upper = split.bound().min(direct_cost(settings));
    let mut bound = 4096.0f64;
    while bound <= MAX_COST {
        if upper <= 2. * bound {
            bound = upper;
        }
        limit.store(bound.to_bits(), Ordering::Relaxed);
        let cursor = Cursor(AtomicUsize::new(0));
        let best = match pool {
            Some(pool) => pool
                .broadcast(|_| {
                    let mut pass = Pass::new(settings, &limit);
                    while let Some(seed) = seeds.get(cursor.0.fetch_add(1, Ordering::Relaxed)) {
                        pass.process(seed);
                    }
                    pass.best
                })
                .into_iter()
                .flatten()
                .min_by(|a, b| a.key().cmp(&b.key())),
            None => {
                let mut pass = Pass::new(settings, &limit);
                for seed in seeds {
                    pass.process(seed);
                }
                pass.best
            }
        };
        if let Some(winner) = best
            .into_iter()
            .chain(split.best.take())
            .min_by(|a, b| a.key().cmp(&b.key()))
        {
            return Some(winner.code);
        }
        if bound >= upper {
            break;
        }
        // Geometric growth avoids replaying every distinct priority.
        bound *= 3.;
    }
    None
}
