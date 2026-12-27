use std::process::Command;

fn run(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_bf_search"))
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn equivalent_inputs_and_batch_output() {
    let output = run(&["--solutions", "2", "-e", "2", "1,2,3,4"]);
    assert_eq!(output, run(&["-n2", "-e2", "--hex", "01 02 03 04"]));
    assert!(output.contains("DEC  : 1 2 3 4 5 6"));
    assert_eq!(output.matches("Solution #").count(), 2);
    assert!(!output.contains("Press Enter"));
}

#[test]
fn eof_stops_after_one_solution_and_impossible_caps_exhaust() {
    assert_eq!(run(&["0"]).matches("Solution #").count(), 1);
    assert!(run(&["--max-steps", "64", "128"]).contains("exhausted"));
}

#[test]
fn worker_limits_and_exhaustive_results() {
    let serial = run(&["--threads", "1", "--exhaustive", "-n", "3", "7"]);
    assert_eq!(serial, run(&["-j4", "--exhaustive", "-n", "3", "7"]));
    let invalid = Command::new(env!("CARGO_BIN_EXE_bf_search"))
        .args(["-j0", "0"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
}

#[test]
fn ordered_flag_and_default_tie_breaking() {
    let target = "0,1,2,3,2,1,0,1,2,3,2";
    let ordered = run(&["--ordered", "-n1", target]);
    assert!(ordered.contains("\n.+.[+.+[.-].+.]\n"));
    let fast = run(&["-j1", "-n1", target]);
    assert_eq!(run(&["-j4", "-n1", target]), fast);
    assert!(fast.contains("\n.+[.+.+[.-].+]\n"));
    assert!(fast.contains("Interpreter steps during demo: 210"));
    let multiple = run(&["-n3", "1,2,3,4"]);
    let codes: std::collections::HashSet<_> = multiple
        .split("Program (Brainfuck):\n")
        .skip(1)
        .map(|s| s.lines().next().unwrap())
        .collect();
    assert_eq!(codes.len(), 3);
}
