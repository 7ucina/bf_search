//! A tape is two stacks with the nearest neighbors on top. Trailing
//! unvisited zeros cost nothing, even for a long walk over a blank tape.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Tape {
    pub left: Vec<u8>,
    pub cell: u8,
    pub right: Vec<u8>,
}

impl Tape {
    #[inline]
    fn shift(from: &mut Vec<u8>, to: &mut Vec<u8>, cell: &mut u8) {
        if *cell != 0 || !to.is_empty() {
            to.push(*cell);
        }
        *cell = from.pop().unwrap_or(0);
    }

    #[inline]
    pub fn apply(&mut self, op: u8) {
        match op {
            b'>' => Self::shift(&mut self.right, &mut self.left, &mut self.cell),
            b'<' => Self::shift(&mut self.left, &mut self.right, &mut self.cell),
            b'+' => self.cell = self.cell.wrapping_add(1),
            b'-' => self.cell = self.cell.wrapping_sub(1),
            _ => unreachable!(),
        }
    }
}

// Every '?' is either at the end of a loop body or at the end of
// the program. Skipped bodies remain open for subsequent iterations.
// The cursor never needs fixing up after an edit elsewhere in the code:
// all edits are local to the *current* hole.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub code: Vec<u8>,
    pub pc: usize,
    pub tape: Tape,
    pub len: usize,
    pub steps: u64,
    pub correct: usize,
}

impl State {
    pub fn concrete(&self) -> String {
        self.code
            .iter()
            .filter(|&&op| op != b'?')
            .map(|&op| char::from(op))
            .collect()
    }

    // Matching on demand keeps jump tables out of the search frontier.
    // Only taken branches need to scan, typically over a handful of bytes.
    pub fn matching(&self) -> usize {
        let mut depth = 1;
        if self.code[self.pc] == b'[' {
            for (i, &op) in self.code.iter().enumerate().skip(self.pc + 1) {
                match op {
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    _ => continue,
                }
                if depth == 0 {
                    return i;
                }
            }
        } else {
            for i in (0..self.pc).rev() {
                match self.code[i] {
                    b']' => depth += 1,
                    b'[' => depth -= 1,
                    _ => continue,
                }
                if depth == 0 {
                    return i;
                }
            }
        }
        unreachable!("unbalanced program")
    }
}

pub fn demo(code: &[u8], limit: usize, cap: u64) -> (Vec<u8>, u64, bool) {
    let mut jumps = vec![0; code.len()];
    let mut stack = Vec::new();
    for (pc, &op) in code.iter().enumerate() {
        match op {
            b'[' => stack.push(pc),
            b']' => {
                let start = stack.pop().unwrap();
                jumps[start] = pc;
                jumps[pc] = start;
            }
            _ => {}
        }
    }
    let mut tape = Tape::default();
    let mut output = Vec::new();
    let mut pc = 0;
    let mut steps = 0;
    while steps < cap && output.len() < limit {
        let Some(&op) = code.get(pc) else {
            return (output, steps, true);
        };
        match op {
            b'[' if tape.cell == 0 => pc = jumps[pc],
            b']' if tape.cell != 0 => pc = jumps[pc],
            b'[' | b']' => {}
            b'.' => output.push(tape.cell),
            op => tape.apply(op),
        }
        steps += 1;
        pc += 1;
    }
    (output, steps, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_bidirectional_tape_and_limits() {
        let code = b"<-.>.<+.";
        assert_eq!(demo(code, 4, 9), (vec![255, 0, 0], 8, true));
        assert_eq!(demo(code, 2, 9), (vec![255, 0], 5, false));
        assert_eq!(demo(code, 3, 7), (vec![255, 0], 7, false));
        assert_eq!(demo(b"+[]", 1, 100), (vec![], 100, false));
        assert_eq!(demo(b"[[+]-].", 2, 10), (vec![0], 2, true));
    }
}
