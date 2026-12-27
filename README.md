# bf_search

Find short Brainfuck programs whose output starts with a given byte sequence.
A solution can keep running after the last target byte, so you can inspect
its predictions for the rest of the sequence.

## Discovering Fibonacci from nine numbers

Give `bf_search` the first nine Fibonacci numbers and ask it to predict
the next twelve.

```bash
cargo run --release -- -n 1 -e 12 0 1 1 2 3 5 8 13 21
```

The search found this **15-instruction Brainfuck program** in about
1.7 seconds on an Apple M1.

```brainfuck
.+[.[->+>+<<]>]
```

| | Bytes |
| --- | --- |
| Given | `0 1 1 2 3 5 8 13 21` |
| Predicted | `34 55 89 144 233 121 98 219 61 24 85 109` |

The program prints `0`, then starts with two adjacent cells holding
`(1, 0)`. Each pass prints the first value and turns `(a, b)` into
`(a + b, a)` one cell to the right. That's the Fibonacci recurrence.

Why does `121` follow `233`? Each cell holds one byte, so `144 + 233 = 377`
wraps to `121` modulo 256. With `-e 400`, the program emits **192 terms**,
all verified against Fibonacci modulo 256. It stops before printing the
next term because that byte is zero and the loop exits.

Try removing the final `21` from the command. With eight terms, the first
program predicts `18` after `13`. The ninth term rules out that pattern.

## Installation

- Build locally:

```bash
cargo build --release
```

- Run in place:

```bash
cargo run --release -- -n 1 0 1 1 2 3 5 8 13 21
```

- Or install from your fork/clone:

```bash
cargo install --path .
```

## Usage

```text
bf_search [OPTIONS] [BYTE]...

Positional arguments:
  BYTE...     Target byte sequence in decimal (0..=255).
              Space-separated or comma-delimited.
              Examples: 0 1 2 3 4 or "0,1,2,3,4"

Options:
  -x, --hex <HEX>        Provide the target as hex (e.g., "00010203" or
                         "00 01 02 03"). If given, overrides decimal bytes.
  -e, --extra <N>        Extra bytes to display beyond the input length for
                         extrapolation (default: 64)
  -b, --beta <BETA>      β in score (#correct − β·len − γ·log2(steps+1))
                         (default: 1.0)
  -g, --gamma <GAMMA>    γ in score (#correct − β·len − γ·log2(steps+1))
                         (default: 1.0)
  -j, --threads <N>      Limit search workers (default: all available CPUs)
      --ordered          Use the previous best-first order, including ties
      --exhaustive       Keep equivalent programs and original enumeration order
  -n, --solutions <N>    Print up to N distinct solutions without prompting
      --max-steps <N>    Safety cap on interpreter steps per search node
                         (default: 1_000_000)
      --demo-steps <N>   Safety cap on interpreter steps during solution
                         demo (default: 1_000_000)
  -h, --help             Print help
  -V, --version          Print version
```

Examples:

```bash
# Print the first solution and exit
bf_search -n 1 -e 12 0 1 1 2 3 5 8 13 21

# Use up to four workers for the Fibonacci prefix
bf_search -j 4 -n 1 0 1 1 2 3 5 8 13 21

# Print the first five programs in the original order
bf_search --exhaustive -n 5 1 2 3 4

# Decimal bytes (default)
bf_search 0 1 2 3 4

# Decimal bytes from a single quoted argument (comma-delimited)
bf_search "0,1,2,3,4"

# Hex target
bf_search --hex "00 01 02 03 04"
bf_search --hex 0001020304

# Adjust scoring weights and shown extrapolation length
bf_search -b 1.0 -g 1.0 -e 64 0 1 2 3 4
```

Press Enter for another solution. Enter `q` or close stdin to stop.
With `-n`, the program exits after printing the requested number of
distinct programs or exhausting the search.

## How the search works

The default first-solution search splits the program tree across available
CPUs. Use `--ordered` for the previous best-first order or `--exhaustive`
to also retain redundant programs. All three use the [specification's
score](spec.md).

```text
score = correct − β × min_len − γ × log2(steps + 1)
```

All modes expand instructions only when execution reaches an unresolved
part of the program. A skipped loop body can be filled in on a later
iteration. The interpreter rejects mismatched output immediately and
tracks the matched length. The demo runs the concrete program again to
collect its output.

### First solution

With the default weights, maximizing the lowest score along the path to a
solution is equivalent to minimizing the largest value of this cost.

```text
cost = 2^(-score) = (steps + 1) × 2^(min_len − correct)
```

The solver first expands a small set of prefixes. Workers take the most
advanced prefixes first, then explore each subtree depth-first under a
cost limit. A worker that finds a solution lowers the shared limit.
The other workers can discard more branches immediately. If a pass finds
nothing, the next pass increases the limit. A program of wrapping byte
edits and outputs gives an additional upper bound when it fits the step cap.

Workers reuse their tape and program buffers, undoing edits on return.
A loop closure can run many instructions, so it gets a private scratch
state. Pruning accounts for whether an earlier output or skipped loop
body could be revisited. If a new edit and output are necessary, a worker
can reject the branch before expanding it when those instructions exceed
the limit.

Equal peak costs are resolved by program length, then interpreter steps,
then bytewise program order. Thread scheduling does not determine the
winner. A shorter winner can take more steps than the previous result.

### Ordered search and additional results

- `--ordered` uses the previous priority queue and FIFO tie order from the
  start. `--exhaustive` also keeps equivalent programs.
- With the default mode, requesting another solution starts ordered
  enumeration from the root and skips already printed programs. Use
  `--ordered` if you plan to enumerate many alternatives.
- The ordered engine also handles custom weights, targets longer than
  128 bytes and searches beyond the depth-first solver's partition or cost
  limits. Negative weights disable pruning and parallel batching.
- The ordered engine shares packed program states among equal-cost siblings.
  It expands independent blocks concurrently, then merges them in FIFO order.
  In pruned mode it compares equivalent tape states at the final hole.

The default worker limit is Rust's `available_parallelism()`. Use `-j 1`
to run serially or `-j N` to use up to N available CPUs. Both search
engines start the pool lazily. The step cap applies to each candidate,
including the instruction that emits the last target byte.

## Benchmarks

### Parallel first-solution search

Release builds on an Apple M1 with four performance cores and four
efficiency cores. Values are median wall times in milliseconds after
warmup, including startup, search, demo and exit with `-n 1 -e 0`.
The first four targets use five trials per configuration, including the
previous eight-worker build. The last two use three trials per worker
count on the current build. The script rotates the run order.

| Target | Prior 8 | New 1 | New 2 | New 4 | New 8 | New 1→8 | Prior 8→new 8 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `3 1 4 1 5 9` | 264.3 | 230.3 | 123.5 | 67.6 | 57.2 | 4.02× | 4.62× |
| `1 3 6 10 15` | 500.8 | 531.5 | 279.1 | 152.9 | 132.4 | 4.02× | 3.78× |
| `0 1 1 2 3 5 8 13` | 740.1 | 1,146.0 | 601.1 | 337.0 | 316.2 | 3.62× | 2.34× |
| `15` | 1,776.3 | 732.5 | 382.3 | 205.8 | 178.4 | 4.11× | 9.96× |
| `0 1 4 9 16` | — | 1,940.8 | 1,011.5 | 542.6 | 461.5 | 4.21× | — |
| `17` | — | 6,410.7 | 3,341.0 | 1,800.5 | 1,516.5 | 4.23× | — |

| Target | Prior peak | New peak | Average cores used |
| --- | ---: | ---: | ---: |
| `3 1 4 1 5 9` | 113.45 MiB | 2.97 MiB | 6.93 |
| `1 3 6 10 15` | 193.36 MiB | 3.34 MiB | 7.08 |
| `0 1 1 2 3 5 8 13` | 270.94 MiB | 6.33 MiB | 7.26 |
| `15` | 650.86 MiB | 2.80 MiB | 7.26 |
| `0 1 4 9 16` | — | 5.20 MiB | 7.39 |
| `17` | — | 2.84 MiB | 7.04 |

Peak memory is the maximum resident set for each eight-worker build.
Core usage is the median of process CPU time divided by wall time.
High utilization does not imply an eightfold speedup. The cores differ in
throughput, the initial split runs serially, and worker timing can change
how soon a tighter pruning bound becomes available.

The new solver returned identical programs across all worker counts.
The four repeated targets had the same peak costs as before. For `15`,
the tie rule selects `+++[->+++++<]>.` (15 instructions, 33 steps)
over `+++++++++++++++.` (16 instructions, 16 steps).

Raw data covers the [four repeated targets](benchmarks/subtrees-macos-arm64.csv)
and [two extra targets](benchmarks/extended-macos-arm64.csv).

Run the benchmark on macOS or Linux with Python 3. Supply the previous
parallel binary with `--baseline` to compare both builds. The script
independently replays each program and checks the matched bytes, steps
and consistency across worker counts. It records peak path cost so ties
can be compared even when the selected code differs.

```bash
cargo build --release --locked
python3 scripts/scaling.py --runs 5 --csv target/scaling.csv
python3 scripts/scaling.py --runs 3 0,1,4,9,16 17
```

The [first parallel build's results](benchmarks/scaling-macos-arm64.csv)
are also available for comparison.

### Earlier single-threaded optimization

These historical results compare the original commit `9e5753f` with the
first optimized build before parallelization on macOS arm64. Times are
median wall times over seven runs after warmup,
including process startup, first solution, demo with `-e 0`, and exit.
Memory is the largest peak resident set over the seven runs. All three
modes produced the same first program on these four inputs.

| Target | Original | Exhaustive | Default | Original peak | Default peak |
| --- | ---: | ---: | ---: | ---: | ---: |
| `4 3 4` | 39.83 ms | 4.86 ms | 3.79 ms | 34.31 MiB | 1.92 MiB |
| `0 1 1 2 3 5` | 89.98 ms | 3.89 ms | 2.75 ms | 74.55 MiB | 2.00 MiB |
| `7` | 159.18 ms | 4.76 ms | 2.73 ms | 142.25 MiB | 2.06 MiB |
| `8` | 766.71 ms | 13.12 ms | 3.05 ms | 644.64 MiB | 2.42 MiB |

The earlier solver took 5.35 ms and 3.62 MiB on `0 1 2 3 2 1 0 1 2 3 2`.
The benchmark skips that target on the original binary due to memory
pressure. Speedups depend on the target, weights and machine.

Build and test with Cargo. The benchmark uses Python 3 and Unix `wait4`.
To compare against the original release, supply its executable as shown
below. Omit `--baseline` from the benchmark to time the two current modes
alone. The separate comparison script checks the first 15 solutions (or
fewer for capped searches) in exhaustive mode across 50 cases.

```bash
cargo test --locked
cargo build --release --locked
python3 scripts/bench.py --baseline /path/to/original/bf_search --runs 7
python3 scripts/compare.py --baseline /path/to/original/bf_search
```

## Limitations

- The Brainfuck input instruction `,` is pruned (unsupported).
- Time and memory can still grow exponentially. The step limit bounds
  individual programs, not the total number of candidates.
- Programs can run forever. The demo stops at its output or step limit.

## Contributing

Issues and PRs are welcome. If you add features or change interfaces,
please update this README and the `--help` output accordingly.

## License

MIT. See `LICENSE`.
