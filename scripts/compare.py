"""Compare --exhaustive with an original bf_search executable."""

import argparse
import re
import subprocess

TARGETS = (
    "0", "1", "255", "0,0,0,0,0", "1,2,3,4", "0,1,0", "2,1", "1,0,1",
    "0,255,254,253", "1,1,1,1,1,1,1,1",
)
SETTINGS = (
    "", "-g 0", "-b 0.5 -g 1.5", "--max-steps 6", "--max-steps 4 -b 0 -g 0",
)


def solutions(command):
    text = subprocess.check_output(
        command, input="\n" * 14 + "q\n", text=True, timeout=30
    )
    # Include the complete program, extrapolated bytes, step count and halt flag.
    return re.findall(r"Program length .*?\(halted: .*?\)", text, re.DOTALL)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/bf_search")
    parser.add_argument("--baseline", required=True)
    args = parser.parse_args()
    total = 0
    for target in TARGETS:
        for settings in SETTINGS:
            case = [*settings.split(), target]
            expected = solutions([args.baseline, *case])
            actual = solutions([args.binary, "--exhaustive", *case])
            if expected != actual:
                raise RuntimeError(f"Different solution sequence for {case}")
            total += len(actual)
    if not total:
        raise RuntimeError("No solutions parsed")
    print(f"Matched {total} solutions across {len(TARGETS) * len(SETTINGS)} cases")


if __name__ == "__main__":
    main()
