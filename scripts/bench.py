"""End-to-end release benchmark. Uses wait4 for per-process peak RSS (Unix)."""

import argparse
import os
import statistics
import subprocess
import sys
import time

CASES = ("4,3,4", "0,1,1,2,3,5", "7", "8")
EXAMPLE = "0,1,2,3,2,1,0,1,2,3,2"


def run(command, target):
    start = time.perf_counter_ns()
    with subprocess.Popen(
        [*command, "-e", "0", target],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as proc:
        proc.stdin.write(b"q\n")
        proc.stdin.close()
        text = proc.stdout.read().decode()
        _, status, usage = os.wait4(proc.pid, 0)
        proc.returncode = os.waitstatus_to_exitcode(status)
    ms = (time.perf_counter_ns() - start) / 1e6
    if proc.returncode or f"DEC  : {target.replace(',', ' ')}\n" not in text:
        raise RuntimeError(f"{command} failed on {target}: {text}")
    code = text.split("Program (Brainfuck):\n")[1].splitlines()[0]
    mib = usage.ru_maxrss / (1024**2 if sys.platform == "darwin" else 1024)
    return ms, mib, code


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/bf_search")
    parser.add_argument("--baseline", help="Path to the original release binary")
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    modes = {"default": [args.binary], "exhaustive": [args.binary, "--exhaustive"]}
    if args.baseline:
        modes["original"] = [args.baseline]
    for command in modes.values():
        run(command, "0")  # Warm executable and library caches.
    print(f"{'target':<23} {'mode':<12} {'median ms':>10} {'peak MiB':>10}  program")
    for target in (*CASES, EXAMPLE):
        programs = {}
        for mode, command in modes.items():
            # The original can exhaust available memory on this example.
            if mode == "original" and target == EXAMPLE:
                continue
            samples = [run(command, target) for _ in range(args.runs)]
            ms, mib, codes = zip(*samples)
            if len(set(codes)) != 1:
                raise RuntimeError(f"Inconsistent programs for {target}: {codes}")
            programs[mode] = codes[0]
            print(f"{target:<23} {mode:<12} {statistics.median(ms):10.3f} "
                  f"{max(mib):10.2f}  {codes[0]}", flush=True)
        if "original" in programs and programs["original"] != programs["exhaustive"]:
            raise RuntimeError(f"First solution changed for {target}")


if __name__ == "__main__":
    main()
