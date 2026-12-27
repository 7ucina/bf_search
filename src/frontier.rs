//! Scores repeat heavily. Keep one ordered entry per score and a FIFO
//! within it, so ties need neither sequence numbers nor heap comparisons.
use crate::machine::State;
use ordered_float::NotNan;
use std::collections::{BTreeMap, VecDeque};

// A move group may also owe a lower-scoring loop expansion.
// Report the flag once, together with the first move. On its own
// this bit is an ordinary action (execute an already known instruction).
pub const DEFER_OPEN: u8 = 128;

// Bounded, independently owned blocks can move between workers without
// copying their packed data. Serial runs stay in the same FIFO.
const BLOCK_BYTES: usize = 8 * 1024 - 64;
const MIN_BYTES: usize = 512;

#[derive(Default)]
pub struct Frontier {
    scores: BTreeMap<NotNan<f64>, VecDeque<Bucket>>,
    pub threads: usize,
}

pub enum Work {
    Action(u8),
    Batch(Vec<Bucket>),
}

impl Frontier {
    pub fn is_empty(&self) -> bool {
        self.scores.is_empty()
    }

    pub fn new(threads: usize) -> Self {
        Self {
            threads,
            ..Self::default()
        }
    }

    #[inline]
    pub fn push(&mut self, score: f64, parent: &State, actions: u8, independent: bool) {
        if let Ok(key) = NotNan::new(score) {
            let queue = self.scores.entry(key).or_default();
            let independent = self.threads > 1 && independent;
            let split = queue.back().is_none_or(|block| {
                block.data.len() >= BLOCK_BYTES
                    || (independent != block.independent && block.data.len() >= MIN_BYTES)
            });
            if split {
                let capacity = if queue.back().is_some_and(|b| b.data.len() >= BLOCK_BYTES) {
                    BLOCK_BYTES + 64
                } else {
                    0
                };
                queue.push_back(Bucket {
                    data: Vec::with_capacity(capacity),
                    independent,
                    ..Bucket::default()
                });
            }
            let block = queue.back_mut().unwrap();
            // Avoid fragmenting the queue for short alternating runs.
            block.independent &= independent;
            block.push(parent, actions);
        }
    }

    pub fn merge(&mut self, other: Self) {
        for (key, mut blocks) in other.scores {
            let queue = self.scores.entry(key).or_default();
            while let Some(mut block) = blocks.pop_front() {
                if let Some(last) = queue.back_mut() {
                    if last.independent == block.independent
                        && last.common == block.common
                        && block.data.len() < MIN_BYTES
                        && last.data.len() + block.data.len() <= last.data.capacity()
                    {
                        last.data.append(&mut block.data);
                        last.large.append(&mut block.large);
                        continue;
                    }
                }
                queue.push_back(block);
            }
        }
    }

    #[inline]
    pub fn pop(&mut self, state: &mut State) -> Option<Work> {
        let mut entry = self.scores.last_entry()?;
        let queue = entry.get_mut();
        let first = queue.front().unwrap();
        if first.start == 0 && first.independent && queue.len() >= 3 {
            let n = queue
                .iter()
                .take(self.threads.saturating_mul(16))
                .take_while(|b| b.independent)
                .count();
            if n >= 3 {
                let batch = queue.drain(..n).collect();
                if queue.is_empty() {
                    entry.remove();
                }
                return Some(Work::Batch(batch));
            }
        }
        let first = queue.front_mut().unwrap();
        let action = first.pop(state).unwrap();
        if first.start == first.data.len() {
            queue.pop_front();
            if queue.is_empty() {
                entry.remove();
            }
        }
        Some(Work::Action(action))
    }
}

// Store a parent once for all its equal-cost siblings. The first byte is
// a mask of pending actions, consumed low bit first in grammar order.
// Short states are packed contiguously without per-node allocations.
// A zero code size tags an out-of-line, full-width state.
#[derive(Default)]
pub struct Bucket {
    independent: bool,
    // Most records with equal score also share length, matched count
    // and steps. Bit 7 of the code size marks a four-byte override.
    common: [u8; 4],
    data: Vec<u8>,
    start: usize,
    large: VecDeque<State>,
}

impl Bucket {
    fn push(&mut self, s: &State, actions: u8) {
        let t = &s.tape;
        debug_assert!(actions != 0 && s.pc < s.code.len() && s.len < s.code.len());
        let sizes = s.code.len() | t.left.len() | t.right.len() | s.correct;
        if s.code.len() >= 128 || sizes > u8::MAX as usize || s.steps > u16::MAX as u64 {
            self.data.extend_from_slice(&[actions, 0]);
            self.large.push_back(s.clone());
            return;
        }

        let [lo, hi] = (s.steps as u16).to_le_bytes();
        let progress = [s.len as u8, s.correct as u8, lo, hi];
        if self.data.is_empty() {
            self.common = progress;
        }
        let different = self.common != progress;
        let size = 6 + usize::from(different) * 4 + s.code.len() / 2 + t.left.len() + t.right.len();
        if self.data.len() + size > self.data.capacity() {
            self.data
                .reserve_exact((self.data.len() + size).next_power_of_two() - self.data.len());
        }
        self.data.extend_from_slice(&[
            actions,
            (s.code.len() as u8) | (u8::from(different) << 7),
            s.pc as u8,
            t.cell,
            t.left.len() as u8,
            t.right.len() as u8,
        ]);
        if different {
            self.data.extend_from_slice(&progress);
        }
        // The last byte of the code is always '?'. Two four-bit opcodes
        // per byte suffice for the rest.
        // ASCII bits 0, 1, 2 and 4 uniquely identify the eight
        // symbols (including the hole). PAIRS below reverses this.
        debug_assert_eq!(s.code.last(), Some(&b'?'));
        let packed = &s.code[..s.code.len() & !1];
        let base = self.data.len();
        self.data.resize(base + packed.len() / 2, 0);
        for (out, pair) in self.data[base..].iter_mut().zip(packed.as_chunks::<2>().0) {
            let encode = |op: u8| (op & 7) | ((op & 16) >> 1);
            *out = encode(pair[0]) | (encode(pair[1]) << 4);
        }
        self.data.extend_from_slice(&t.left);
        self.data.extend_from_slice(&t.right);
    }

    pub fn pop(&mut self, s: &mut State) -> Option<u8> {
        if self.start == self.data.len() {
            return None;
        }
        let record = &mut self.data[self.start..];
        let mut action = record[0] & record[0].wrapping_neg();
        action |= record[0] & DEFER_OPEN;
        record[0] ^= action;
        let last = record[0] == 0;
        let n = (record[1] & 127) as usize;
        if n == 0 {
            if last {
                *s = self.large.pop_front().unwrap();
                self.start += 2;
            } else {
                s.clone_from(self.large.front().unwrap());
            }
        } else {
            let (header, progress) = if record[1] & 128 != 0 {
                (10, &record[6..10])
            } else {
                (6, self.common.as_slice())
            };
            s.pc = record[2] as usize;
            s.len = progress[0] as usize;
            s.correct = progress[1] as usize;
            s.steps = u16::from_le_bytes([progress[2], progress[3]]) as u64;
            s.tape.cell = record[3];
            let left = record[4] as usize;
            let right = record[5] as usize;
            let bytes = &record[header..];
            const PAIRS: [[u8; 2]; 256] = {
                let ops = b"???+?-.????[<]>?";
                let mut pairs = [[0; 2]; 256];
                let mut i = 0;
                while i < pairs.len() {
                    pairs[i] = [ops[i & 15], ops[i >> 4]];
                    i += 1;
                }
                pairs
            };
            s.code.resize(n, b'?');
            s.code[n - 1] = b'?';
            let n = n / 2;
            for (pair, &byte) in s.code.as_chunks_mut::<2>().0.iter_mut().zip(&bytes[..n]) {
                *pair = PAIRS[byte as usize];
            }
            reload(&mut s.tape.left, &bytes[n..n + left]);
            reload(&mut s.tape.right, &bytes[n + left..n + left + right]);
            if last {
                self.start += header + n + left + right;
            }
        }
        Some(action)
    }
}

#[inline]
fn reload(dst: &mut Vec<u8>, src: &[u8]) {
    dst.clear();
    dst.extend_from_slice(src);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_records_round_trip_all_symbols_lengths_and_progress() {
        let mut block = Bucket::default();
        let mut expected = Vec::new();
        for n in 1..=130 {
            let mut s = State {
                code: b"?+-.<>[]".iter().copied().cycle().take(n - 1).collect(),
                len: n - 1,
                pc: n - 1,
                correct: n % 7,
                steps: (n * 23) as u64,
                ..State::default()
            };
            s.code.push(b'?');
            s.tape.left = vec![1, 0, 255];
            s.tape.right = vec![3; n];
            block.push(&s, 2);
            expected.push(s);
        }
        let mut s = State::default();
        for original in expected {
            assert_eq!(block.pop(&mut s), Some(2));
            assert_eq!(s, original);
        }
        assert!(block.pop(&mut s).is_none());
    }

    #[test]
    fn fifo_across_blocks_and_full_width_states() {
        let mut q = Frontier::default();
        let mut state = State {
            code: vec![b'?'],
            ..State::default()
        };
        for i in 0..8000 {
            state.steps = i;
            q.push(1., &state, 2 | 4 | DEFER_OPEN, false);
        }
        let big = State {
            code: vec![b'?'; 256],
            pc: 255,
            correct: 1024,
            steps: 1_000_000,
            ..State::default()
        };
        q.push(1., &big, 2 | 8, false);
        q.push(2., &big, 128, false);
        let mut pop = |s: &mut State| {
            q.pop(s).map(|w| match w {
                Work::Action(a) => a,
                _ => panic!(),
            })
        };
        assert_eq!(pop(&mut state), Some(128));
        assert_eq!(state, big);
        for i in 0..8000 {
            for action in [2 | DEFER_OPEN, 4] {
                assert_eq!(pop(&mut state), Some(action));
                assert_eq!(state.steps, i);
                assert_eq!(state.code, b"?");
            }
        }
        for action in [2, 8] {
            assert_eq!(pop(&mut state), Some(action));
            assert_eq!(state, big);
        }
        assert_eq!(pop(&mut state), None);
    }
}
