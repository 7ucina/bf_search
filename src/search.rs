mod contour;
use crate::frontier::{Bucket, Frontier, Work, DEFER_OPEN};
use crate::machine::{State, Tape};
use rayon::prelude::*;
use std::collections::HashMap;

// Low bits are executed first for equal scores. CLOSE resolves an empty
// tail inside a body. It costs no step until the resulting ']' executes.
const CLOSE: u8 = 1;
// In pruned mode a closed body is executed before it is queued.
const RESUME: u8 = CLOSE;
const RIGHT: u8 = 2;
const LEFT: u8 = 4;
const INC: u8 = 8;
const DEC: u8 = 16;
const OUTPUT: u8 = 32;
const OPEN: u8 = 64;
const KNOWN: u8 = DEFER_OPEN; // High bit alone, with no move bits.
const OPS: &[u8] = b"?><+-.[";

pub struct Search<'a> {
    coordinator: Worker<'a>,
    pool: Option<rayon::ThreadPool>,
}

#[derive(Clone, Copy)]
struct Settings<'a> {
    target: &'a [u8],
    beta: f64,
    gamma: f64,
    cap: u64,
    prune: bool,
    threads: usize,
}

struct Worker<'a> {
    settings: Settings<'a>,
    frontier: Frontier,
    state: State,
    prefixes: HashMap<Prefix, (usize, u64)>,
}

impl<'a> Search<'a> {
    pub fn new(
        target: &'a [u8],
        beta: f64,
        gamma: f64,
        cap: u64,
        exhaustive: bool,
        threads: usize,
    ) -> Self {
        let settings = Settings {
            target,
            beta,
            gamma,
            cap,
            prune: !exhaustive && beta >= 0.0 && gamma >= 0.0,
            // With negative penalties even a silent step may preempt
            // another candidate at the current priority.
            threads: if beta >= 0.0 && gamma >= 0.0 {
                threads
            } else {
                1
            },
        };
        let mut coordinator = Worker::new(settings);
        coordinator.state.code.push(b'?');
        // Every byte needs an output. The first byte must be built
        // from zero, and each subsequent change needs at least one op.
        let first = target[0];
        let minimum = target.len() as u64
            + first.min(first.wrapping_neg()) as u64
            + target.windows(2).filter(|pair| pair[0] != pair[1]).count() as u64;
        if minimum <= cap {
            coordinator.schedule();
        }
        Self {
            coordinator,
            pool: None,
        }
    }

    /// Try the memory-bounded solver before starting ordered enumeration.
    /// The program may reappear in the ordered stream. The UI already
    /// filters duplicates (including different partial programs).
    pub fn parallel_first(&mut self) -> Option<String> {
        let settings = self.coordinator.settings;
        if !settings.prune
            || settings.beta != 1.0
            || settings.gamma != 1.0
            || self.coordinator.frontier.is_empty()
        {
            return None;
        }
        contour::first(settings, &mut self.pool)
    }

    pub fn next_solution(&mut self) -> Option<String> {
        loop {
            let worker = &mut self.coordinator;
            match worker.frontier.pop(&mut worker.state)? {
                Work::Action(action) => {
                    if worker.advance(action) {
                        return Some(worker.state.concrete());
                    }
                }
                Work::Batch(blocks) => self.expand_blocks(blocks),
            }
        }
    }

    fn expand_blocks(&mut self, blocks: Vec<Bucket>) {
        let settings = self.coordinator.settings;
        if !start_pool(&mut self.pool, settings.threads) {
            self.coordinator.settings.threads = 1;
            self.coordinator.frontier.threads = 1;
        }
        let expand = |mut block: Bucket| {
            let mut worker = Worker::new(settings);
            while let Some(action) = block.pop(&mut worker.state) {
                let found = worker.advance(action);
                debug_assert!(!found);
            }
            debug_assert!(worker.prefixes.is_empty());
            worker.frontier
        };
        // Indexed parallel collect preserves source order even when tasks
        // are stolen. No worker ever locks or mutates the global frontier.
        let outputs: Vec<_> = match &self.pool {
            Some(pool) => pool.install(|| blocks.into_par_iter().map(expand).collect()),
            None => blocks.into_iter().map(expand).collect(),
        };
        for output in outputs {
            self.coordinator.frontier.merge(output);
        }
    }
}

fn start_pool(pool: &mut Option<rayon::ThreadPool>, threads: usize) -> bool {
    if pool.is_none() && threads > 1 {
        match rayon::ThreadPoolBuilder::new().num_threads(threads).build() {
            Ok(new_pool) => *pool = Some(new_pool),
            Err(error) => {
                eprintln!("Could not start workers ({error}), continuing on one thread.");
                return false;
            }
        }
    }
    true
}

impl Settings<'_> {
    fn output_outranks_current(&self, s: &State) -> bool {
        let length_cost = self.beta * s.len as f64;
        let now = s.correct as f64 - length_cost - self.gamma * ((s.steps + 1) as f64).log2();
        let next = (s.correct + 1) as f64
            - length_cost
            - self.gamma * (s.steps.saturating_add(2) as f64).log2();
        next > now
    }

    // A batch may not touch the prefix cache, produce a solution or
    // generate a higher priority than its own. Known instructions and
    // output checks inside existing loops stay with the coordinator.
    #[inline]
    fn independent(&self, s: &State, actions: u8) -> bool {
        if self.threads == 1 || s.code[s.pc] != b'?' || (self.prune && s.pc + 1 == s.code.len()) {
            return false;
        }
        let correct = s.correct + usize::from(actions == OUTPUT);
        let Some(&next) = self.target.get(correct) else {
            return false;
        };
        // A newly added '.' earns one point but costs at least beta.
        // At lower beta, rule out a match after any move in the group.
        if self.beta >= 1.0 {
            return true;
        }
        let t = &s.tape;
        match actions {
            OPEN | OUTPUT | RESUME => t.cell != next,
            _ => {
                (actions & INC == 0 || t.cell.wrapping_add(1) != next)
                    && (actions & DEC == 0 || t.cell.wrapping_sub(1) != next)
                    && (actions & LEFT == 0 || t.left.last().copied().unwrap_or(0) != next)
                    && (actions & RIGHT == 0 || t.right.last().copied().unwrap_or(0) != next)
            }
        }
    }
}

impl<'a> Worker<'a> {
    fn new(settings: Settings<'a>) -> Self {
        Self {
            settings,
            frontier: Frontier::new(settings.threads),
            state: State::default(),
            prefixes: HashMap::new(),
        }
    }

    fn advance(&mut self, mut action: u8) -> bool {
        let s = &mut self.state;
        if action > DEFER_OPEN {
            action ^= DEFER_OPEN;
            let score = s.correct as f64
                - self.settings.beta * (s.len + 2) as f64
                - self.settings.gamma * (s.steps.saturating_add(2) as f64).log2();
            self.frontier
                .push(score, s, OPEN, self.settings.independent(s, OPEN));
        }
        let old_len = s.len;
        let old_correct = s.correct;
        if !(self.settings.prune && action == RESUME) {
            execute(s, action, self.settings.target.len());
        }
        // A matching known output has exactly one successor. If its
        // score strictly increases it must be the next item popped.
        // Avoid allocating a fresh queue just to remove it again.
        if self.settings.prune
            && action == RESUME
            && s.code[s.pc] == b'.'
            && s.correct < self.settings.target.len()
            && self.settings.output_outranks_current(s)
        {
            debug_assert!(s.steps > 0 && s.steps < self.settings.cap);
            debug_assert_eq!(s.tape.cell, self.settings.target[s.correct]);
            execute(s, KNOWN, self.settings.target.len());
        }
        // A known step can only reproduce a previously reported
        // solution unless it just finished matching the target.
        let found = s.correct == self.settings.target.len()
            && (old_correct != s.correct || old_len != s.len);
        self.schedule();
        found
    }

    // Queue the *action* under the score its child will have. This avoids
    // constructing children that are never popped before the search ends.
    fn schedule(&mut self) {
        let s = &self.state;
        if s.steps == self.settings.cap
            || (self.settings.target.len() - s.correct) as u64 > self.settings.cap - s.steps
        {
            return;
        }
        // Avoid overflowing u64 for the largest possible step cap.
        let next_cost = self.settings.gamma * (s.steps.saturating_add(2) as f64).log2();
        let matches = self
            .settings
            .target
            .get(s.correct)
            .is_none_or(|&b| b == s.tape.cell);
        let after_output = (s.correct + 1).min(self.settings.target.len());
        if s.code[s.pc] != b'?' {
            if self.settings.prune && s.code[s.pc] != b'.' {
                self.schedule_silent();
                return;
            }
            let mut correct = s.correct;
            if s.code[s.pc] == b'.' {
                if !matches {
                    return;
                }
                correct = after_output;
            }
            self.frontier.push(
                correct as f64 - self.settings.beta * s.len as f64 - next_cost,
                s,
                KNOWN,
                false,
            );
            return;
        }

        let top = s.pc + 1 == s.code.len();
        let prev = s.pc.checked_sub(1).map(|i| s.code[i]);
        let mut moves = RIGHT | LEFT | INC | DEC;
        let mut open = true;
        let mut close = !top;
        if self.settings.prune {
            if top && s.correct < self.settings.target.len() && dominated(&mut self.prefixes, s) {
                return;
            }
            moves = allowed_moves(s, prev);
            // A top-level skipped loop can never be visited again. Inside
            // a loop a skipped body might be needed on a later iteration!
            open = !(top && s.tape.cell == 0) && prev != Some(b']');
            // A top-level loop that would exit after its first pass
            // can be replaced by just its body.
            close &= prev != Some(b'[') && !(s.pc + 3 == s.code.len() && s.tape.cell == 0);
        }
        if close && !self.settings.prune {
            let score = s.correct as f64
                - self.settings.beta * s.len as f64
                - self.settings.gamma * ((s.steps + 1) as f64).log2();
            self.frontier
                .push(score, s, CLOSE, self.settings.independent(s, CLOSE));
        }
        // With a positive length penalty, '[' cannot outrank the
        // four unit-cost actions. Keep only a bit until they reach the
        // front. Exhaustive mode preserves even the original FIFO ties.
        if self.settings.prune && open && self.settings.beta > 0.0 {
            moves |= DEFER_OPEN;
            open = false;
        }
        let cost = self.settings.beta * (s.len + 1) as f64;
        self.frontier.push(
            s.correct as f64 - cost - next_cost,
            s,
            moves,
            self.settings.independent(s, moves),
        );
        if matches {
            self.frontier.push(
                after_output as f64 - cost - next_cost,
                s,
                OUTPUT,
                self.settings.independent(s, OUTPUT),
            );
        }
        if open {
            let score = s.correct as f64 - self.settings.beta * (s.len + 2) as f64 - next_cost;
            self.frontier
                .push(score, s, OPEN, self.settings.independent(s, OPEN));
        }
        if close && self.settings.prune {
            // All other children have been saved. Reuse this allocation.
            self.state.code.remove(self.state.pc);
            self.schedule_silent();
        }
    }

    fn schedule_silent(&mut self) {
        let s = &mut self.state;
        if run_silent(s, self.settings.cap) {
            if s.code[s.pc] == b'.'
                && self
                    .settings
                    .target
                    .get(s.correct)
                    .is_some_and(|&b| b != s.tape.cell)
            {
                return;
            }
            let score = s.correct as f64
                - self.settings.beta * s.len as f64
                - self.settings.gamma * ((s.steps + 1) as f64).log2();
            self.frontier
                .push(score, s, RESUME, self.settings.independent(s, RESUME));
        }
    }
}

fn allowed_moves(s: &State, prev: Option<u8>) -> u8 {
    let mut moves = RIGHT | LEFT | INC | DEC;
    // Inverse pairs are identities, even inside a repeated body.
    moves &= !match prev {
        Some(b'>') => LEFT,
        Some(b'<') => RIGHT,
        Some(b'+') => DEC,
        Some(b'-') => INC,
        _ => 0,
    };
    if matches!(prev, Some(b'>' | b'<')) && revisited(&s.code[..s.pc]) {
        moves &= !(INC | DEC);
    }
    // Reflect the entire program so the first executed move is right.
    if !s.code.iter().any(|&op| matches!(op, b'>' | b'<')) {
        moves &= !LEFT;
    }
    moves
}

fn execute(s: &mut State, action: u8, target_len: usize) {
    if action == CLOSE {
        s.code.remove(s.pc);
        return;
    }
    s.steps += 1;
    let op = if action == KNOWN {
        s.code[s.pc]
    } else if action == OPEN {
        // Replace '?' with '[?]?'. Reserve once, even for a nested edit.
        let n = s.code.len();
        s.code.resize(n + 3, b'?');
        s.code.copy_within(s.pc..n, s.pc + 3);
        s.code[s.pc..s.pc + 3].copy_from_slice(b"[?]");
        s.len += 2;
        s.pc += if s.tape.cell == 0 { 3 } else { 1 };
        return;
    } else {
        let op = OPS[action.trailing_zeros() as usize];
        s.code.insert(s.pc, op);
        s.len += 1;
        op
    };
    match op {
        b'[' if s.tape.cell == 0 => s.pc = s.matching(),
        b']' if s.tape.cell != 0 => s.pc = s.matching(),
        b'[' | b']' => {}
        b'.' => s.correct = (s.correct + 1).min(target_len),
        op => s.tape.apply(op),
    }
    s.pc += 1;
}

// At the final hole execution can never return to the prefix. Two tapes
// that are equal up to translation and reflection admit identical suffixes
// (possibly with > and < exchanged). Use exact keys, never fingerprints.
#[derive(PartialEq, Eq, Hash)]
struct Prefix {
    sides: [u64; 2],
    correct: usize,
    cell: u8,
}

fn dominated(cache: &mut HashMap<Prefix, (usize, u64)>, s: &State) -> bool {
    let tape = &s.tape;
    if tape.left.len() > 8 || tape.right.len() > 8 {
        return false;
    }
    // The farthest stored cell is nonzero, so padding at that end is unique.
    let pack = |v: &[u8]| v.iter().fold(0u64, |x, &b| (x << 8) | b as u64);
    let l = pack(&tape.left);
    let r = pack(&tape.right);
    let key = Prefix {
        sides: [l.min(r), l.max(r)],
        correct: s.correct,
        cell: tape.cell,
    };
    let cost = (s.len, s.steps);
    match cache.entry(key) {
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(cost);
        }
        std::collections::hash_map::Entry::Occupied(mut e) => {
            let (len, steps) = *e.get();
            if len <= s.len && steps <= s.steps {
                return true;
            }
            // Incomparable costs are both worth exploring.
            if s.len <= len && s.steps <= steps {
                e.insert(cost);
            }
        }
    }
    false
}

// Between two branches or outputs, changes to a cell commute with moves
// and edits of other cells. Do them all on the first visit to that cell.
fn revisited(code: &[u8]) -> bool {
    let mut offset = 0isize;
    for op in code.iter().rev() {
        match op {
            b'>' => offset -= 1,
            b'<' => offset += 1,
            b'+' | b'-' => continue,
            _ => break,
        }
        if offset == 0 {
            return true;
        }
    }
    false
}

// No new choices or increases in score until a hole or an output.
// Bound speculative work on e.g. a nested infinite loop.
fn run_silent(s: &mut State, cap: u64) -> bool {
    for _ in 0..32 {
        if s.steps >= cap {
            return false;
        }
        match s.code[s.pc] {
            b'?' | b'.' => return true,
            b']' if s.tape.cell != 0 => {
                let start = s.matching();
                let body = &s.code[start + 1..s.pc];
                if !linear_loop(body, &mut s.tape, &mut s.steps, cap) {
                    return false;
                }
                if s.tape.cell != 0 {
                    s.pc = start;
                }
            }
            b'[' if s.tape.cell == 0 => s.pc = s.matching(),
            b'[' | b']' => {}
            op => s.tape.apply(op),
        }
        s.pc += 1;
        s.steps += 1;
    }
    s.steps < cap
}

// At a taken back edge, a straight-line body that returns to its
// starting cell adds a fixed delta to each cell on every pass.
// Collapse all remaining iterations, or reject a proven infinite loop.
fn linear_loop(body: &[u8], tape: &mut Tape, steps: &mut u64, cap: u64) -> bool {
    let mut offset = 0isize;
    let mut delta = 0u8;
    let mut left = false;
    let mut right = false;
    for op in body {
        match op {
            b'>' => {
                offset += 1;
                right = true;
            }
            b'<' => {
                offset -= 1;
                left = true;
            }
            b'+' if offset == 0 => delta = delta.wrapping_add(1),
            b'-' if offset == 0 => delta = delta.wrapping_sub(1),
            b'+' | b'-' => {}
            _ => return true,
        }
    }
    if offset != 0 {
        // Monotonic motion into untouched cells repeats forever if
        // each pass writes a nonzero byte at its new endpoint.
        let fresh = (!left && tape.right.is_empty()) || (!right && tape.left.is_empty());
        if fresh {
            let mut end = 0u8;
            for op in body.iter().rev() {
                match op {
                    b'+' => end = end.wrapping_add(1),
                    b'-' => end = end.wrapping_sub(1),
                    _ => break,
                }
            }
            if end != 0 {
                return false;
            }
        }
        return true;
    }
    // The congruence cell + n * delta = 0 (mod 256) has a solution
    // iff the power of two dividing delta also divides cell.
    if delta.trailing_zeros() > tape.cell.trailing_zeros() {
        return false;
    }
    let mut n = 0u8;
    let mut cell = tape.cell;
    while cell != 0 {
        n += 1;
        cell = cell.wrapping_add(delta);
    }
    let cost = (body.len() as u64 + 1).saturating_mul(n as u64);
    if cost >= cap - *steps {
        return false;
    }
    *steps += cost;
    for &op in body {
        match op {
            b'+' => tape.cell = tape.cell.wrapping_add(n),
            b'-' => tape.cell = tape.cell.wrapping_sub(n),
            op => tape.apply(op),
        }
    }
    debug_assert_eq!(tape.cell, 0);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::demo;
    use std::collections::HashSet;

    #[test]
    fn subtree_search_preserves_the_step_cap_and_parallel_order() {
        for (bytes, cap) in [
            (&[10][..], 11),
            (&[1, 2, 4, 8, 16][..], 100),
            (&[0, 1, 2, 3, 2, 1, 0, 1, 2, 3, 2][..], 29),
        ] {
            let mut parallel = Search::new(bytes, 1., 1., cap, false, 4);
            let code = parallel.parallel_first().unwrap();
            assert_eq!(parallel.pool.as_ref().unwrap().current_num_threads(), 4);
            assert_eq!(demo(code.as_bytes(), bytes.len(), cap).0, bytes);
            let mut serial = Search::new(bytes, 1., 1., cap, false, 1);
            assert_eq!(serial.parallel_first().unwrap(), code);
            assert!(serial.pool.is_none());
        }
    }

    #[test]
    fn unsupported_settings_keep_the_ordered_stream() {
        for (exhaustive, beta, gamma) in [(true, 1., 1.), (false, 0.5, 1.), (false, 1., 2.)] {
            let mut search = Search::new(&[0, 1], beta, gamma, 10, exhaustive, 4);
            assert_eq!(search.parallel_first(), None);
            assert_eq!(search.next_solution().as_deref(), Some(".+."));
        }
        let bytes = [0; 129];
        let mut long = Search::new(&bytes, 1., 1., 130, false, 4);
        assert_eq!(long.parallel_first(), None);
        assert_eq!(long.next_solution().unwrap(), ".".repeat(129));
    }

    #[test]
    fn parallel_batches_keep_solution_order() {
        for (target, exhaustive, beta, gamma) in
            [(10, false, 1., 1.), (7, true, 1., 1.), (7, true, 0.75, 0.)]
        {
            let bytes = [target];
            let mut serial = Search::new(&bytes, beta, gamma, 40, exhaustive, 1);
            let mut parallel = Search::new(&bytes, beta, gamma, 40, exhaustive, 4);
            for _ in 0..4 {
                let solution = serial.next_solution().unwrap();
                assert_eq!(parallel.next_solution().unwrap(), solution);
            }
            assert!(serial.pool.is_none());
            assert_eq!(parallel.pool.as_ref().unwrap().current_num_threads(), 4);
        }
    }

    #[test]
    fn cheap_search_and_negative_weights_skip_pool_startup() {
        for beta in [1., -1.] {
            let mut search = Search::new(&[0], beta, 1., 3, false, 4);
            assert!(search.next_solution().is_some());
            assert!(search.pool.is_none());
        }
    }

    #[test]
    fn original_tie_order_and_extensions() {
        let mut search = Search::new(&[0, 1], 1., 1., 10, true, 1);
        let mut seen = HashSet::new();
        let got: Vec<_> = std::iter::from_fn(|| search.next_solution())
            .filter(|s| seen.insert(s.clone()))
            .take(8)
            .collect();
        assert_eq!(
            got,
            [".+.", ".+.>", ".+.<", ".+.+", ".+.-", ".+..", ".>+.", ".<+."]
        );
    }

    #[test]
    fn readme_extrapolation() {
        let target = [0, 1, 2, 3, 2, 1, 0, 1, 2, 3, 2];
        let code = Search::new(&target, 1., 1., 1_000_000, false, 1)
            .next_solution()
            .unwrap();
        assert_eq!(code, ".+.[+.+[.-].+.]");
        let (bytes, steps, halted) = demo(code.as_bytes(), 75, 1000);
        assert_eq!(
            bytes,
            [0, 1, 2, 3, 2, 1]
                .into_iter()
                .cycle()
                .take(75)
                .collect::<Vec<_>>()
        );
        assert_eq!((steps, halted), (210, false));
    }

    #[test]
    fn skipped_body_can_be_expanded_on_the_second_pass() {
        let mut s = State {
            code: vec![b'?'],
            ..State::default()
        };
        for action in [
            INC, INC, OPEN, RIGHT, OPEN, INC, LEFT, DEC, CLOSE, KNOWN, KNOWN, KNOWN,
        ] {
            execute(&mut s, action, 1);
        }
        assert_eq!(s.code, b"++[>[?]+<-]?");
        assert_eq!(s.pc, 5);
        execute(&mut s, DEC, 1);
        execute(&mut s, CLOSE, 1);
        assert!(run_silent(&mut s, 100));
        execute(&mut s, RIGHT, 1);
        execute(&mut s, OUTPUT, 1);
        let code = s.concrete();
        assert_eq!(code, "++[>[-]+<-]>.");
        assert_eq!(demo(code.as_bytes(), 1, 100), (vec![1], s.steps, false));
    }

    #[test]
    fn accelerated_loops_agree_with_instruction_by_instruction_execution() {
        for body in ["+", "-", "++", "---", ">++<--", "<->+", ">+<", ">+"] {
            for value in 1..=255 {
                let mut s = State {
                    code: format!("[{body}]?").into_bytes(),
                    pc: body.len() + 1,
                    tape: Tape {
                        cell: value,
                        ..Tape::default()
                    },
                    ..State::default()
                };
                let mut expected = s.clone();
                let cap = 2048;
                while expected.code[expected.pc] != b'?' && expected.steps < cap {
                    execute(&mut expected, KNOWN, 1);
                }
                let mut tight = s.clone();
                assert_eq!(
                    run_silent(&mut s, cap),
                    expected.steps < cap,
                    "{body} {value}"
                );
                if expected.steps < cap {
                    assert_eq!(s, expected);
                    assert!(!run_silent(&mut tight, expected.steps));
                }
            }
        }
    }

    #[test]
    fn small_targets_preserve_reachability_and_step_limits() {
        for cap in 0..=6 {
            for a in [0, 1, 2, 3, 254, 255] {
                for b in [0, 1, 2, 3, 254, 255] {
                    let target = [a, b];
                    let exact = Search::new(&target, 1., 1., cap, true, 1).next_solution();
                    let fast = Search::new(&target, 1., 1., cap, false, 1).next_solution();
                    let bounded = Search::new(&target, 1., 1., cap, false, 1).parallel_first();
                    assert_eq!(bounded.is_some(), exact.is_some(), "{target:?} cap {cap}");
                    if let Some(code) = bounded {
                        assert_eq!(demo(code.as_bytes(), 2, cap).0, target);
                    }
                    assert_eq!(fast.is_some(), exact.is_some(), "{target:?} cap {cap}");
                    if let Some(code) = fast {
                        assert_eq!(demo(code.as_bytes(), 2, cap).0, target);
                    }
                }
            }
        }
    }
}
