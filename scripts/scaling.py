"""Time harder searches on macOS or Linux using the current and prior builds."""

import argparse
from collections import defaultdict
from math import ldexp
import csv
import os
import statistics
import subprocess
import sys
import time

TARGETS = ("3,1,4,1,5,9", "1,3,6,10,15", "0,1,1,2,3,5,8,13", "15")


def replay(program, target):
    """Independently check output and the worst score along the lazy execution."""
    jumps = {}
    stack = []
    for pc, op in enumerate(program):
        if op == "[":
            stack.append(pc)
        elif op == "]":
            start = stack.pop()
            jumps[pc], jumps[start] = start, pc
    if stack or set(program) - set("+-<>.[]"):
        raise ValueError(program)
    want = bytes(map(int, target.split(",")))
    tape = defaultdict(int)
    visited = set()
    pos = pc = matched = length = 0
    peak = 1.0
    for steps in range(1, 1_000_001):
        op = program[pc]
        # A newly expanded loop pays for both brackets up front.
        if pc not in visited:
            length += {"[": 2, "]": 0}.get(op, 1)
            visited.add(pc)
        if op in "+-":
            tape[pos] = (tape[pos] + (1 if op == "+" else -1)) % 256
        elif op in "<>":
            pos += 1 if op == ">" else -1
        elif op == ".":
            if tape[pos] != want[matched]:
                raise ValueError(f"Incorrect output from {program} at index {matched}")
            matched += 1
        elif (op == "[") == (tape[pos] == 0):
            pc = jumps[pc]
        peak = max(peak, ldexp(steps + 1, length - matched))
        if matched == len(want):
            return steps, peak
        pc += 1
    raise ValueError(f"Target not reached by {program}")


def run(command, target):
    start = time.perf_counter_ns()
    with subprocess.Popen(
        [*command, "-n1", "-e0", target],
        stdout=subprocess.PIPE,
        stdin=subprocess.DEVNULL,
    ) as proc:
        text = proc.stdout.read().decode()
        _, status, usage = os.wait4(proc.pid, 0)
        proc.returncode = os.waitstatus_to_exitcode(status)
    ms = (time.perf_counter_ns() - start) / 1e6
    if proc.returncode or f"DEC  : {target.replace(',', ' ')}\n" not in text:
        raise RuntimeError(f"{command} failed on {target}: {text}")
    result = text.split("Solution #1 found:\n")[1]
    mib = usage.ru_maxrss / (1024**2 if sys.platform == "darwin" else 1024)
    cpu_ms = 1000 * (usage.ru_utime + usage.ru_stime)
    return ms, mib, cpu_ms, result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/bf_search")
    parser.add_argument("--baseline", help="Previous release binary (uses its automatic worker count)")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--csv", help="Write per-run measurements")
    parser.add_argument("targets", nargs="*", help="Comma-delimited byte sequences")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")

    modes = {"1": [args.binary, "-j1"]}
    for n in (2, 4):
        if n < (os.cpu_count() or 1):
            modes[str(n)] = [args.binary, f"-j{n}"]
    modes["auto"] = [args.binary]
    if args.baseline:
        modes["prior"] = [args.baseline]

    for command in modes.values():
        run(command, "10")
    print("Logical CPUs:", os.cpu_count())
    print("Workers   Median ms   Peak MiB   CPU/wall   vs 1 worker")
    rows = []
    for target in args.targets or TARGETS:
        samples = {mode: [] for mode in modes}
        expected = {}
        order = list(modes)
        for i in range(args.runs):
            # Rotate the starting mode to spread thermal effects across modes.
            for mode in order:
                ms, mib, cpu_ms, result = run(modes[mode], target)
                group = "prior" if mode == "prior" else "current"
                if expected.setdefault(group, result) != result:
                    raise RuntimeError(f"Different solution for {target} with {mode} workers")
                code = result.splitlines()[2]
                steps, peak = replay(code, target)
                if f"Interpreter steps during demo: {steps} (" not in result:
                    raise RuntimeError(f"Step count mismatch for {code}")
                samples[mode].append((ms, mib, cpu_ms / ms))
                rows.append((target, mode, i + 1, ms, mib, cpu_ms, code, steps, peak))
            order = order[1:] + order[:1]
        print(target, {mode: result.splitlines()[2] for mode, result in expected.items()})
        reference = statistics.median(s[0] for s in samples["1"])
        for mode, values in samples.items():
            times, peaks, ratios = zip(*values)
            ms = statistics.median(times)
            print(f"{mode:>7} {ms:11.2f} {max(peaks):10.2f} {statistics.median(ratios):10.2f}"
                  f" {reference / ms:10.2f}x", flush=True)
    if args.csv:
        with open(args.csv, "w", newline="", encoding="utf-8") as file:
            writer = csv.writer(file)
            writer.writerow(["target", "workers", "run", "wall_ms", "peak_mib", "cpu_ms", "program", "steps", "peak_cost"])
            writer.writerows(rows)


if __name__ == "__main__":
    main()
