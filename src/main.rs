mod frontier;
mod machine;
mod search;

use clap::Parser;
use search::Search;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{self, Write};

#[derive(Parser)]
#[command(
    version,
    about = "Search for Brainfuck programs that emit a target byte sequence"
)]
struct Args {
    /// Provide the target as a hex string (e.g., "00010203" or "00 01 02 03")
    #[arg(short = 'x', long = "hex", value_name = "HEX")]
    hex: Option<String>,

    /// Target byte sequence in decimal (0..=255). Space-separated or comma-delimited.
    /// Examples: 0 1 2 3    or: "0,1,2,3"
    #[arg(
        value_name = "BYTE",
        value_parser = clap::value_parser!(u8),
        num_args = 1..,
        value_delimiter = ',',
        required_unless_present = "hex"
    )]
    bytes: Vec<u8>,

    /// Extra bytes to display beyond the input length for extrapolation
    #[arg(short = 'e', long = "extra", default_value_t = 64)]
    extra: usize,

    /// Beta coefficient in score (#correct − β·len − γ·log2(steps+1))
    #[arg(short = 'b', long = "beta", default_value_t = 1.0)]
    beta: f64,

    /// Gamma coefficient in score (#correct − β·len − γ·log2(steps+1))
    #[arg(short = 'g', long = "gamma", default_value_t = 1.0)]
    gamma: f64,

    /// Maximum search workers (default: all available logical CPUs)
    #[arg(short = 'j', long)]
    threads: Option<std::num::NonZeroUsize>,

    /// Use the previous best-first order for the first result, including ties
    #[arg(long)]
    ordered: bool,

    /// Keep equivalent programs and the original enumeration order
    #[arg(long)]
    exhaustive: bool,

    /// Stop after this many distinct solutions (use 1 for batch searches)
    #[arg(short = 'n', long)]
    solutions: Option<std::num::NonZeroUsize>,

    /// Safety cap on interpreter steps for any node
    #[arg(long = "max-steps", default_value_t = 1_000_000)]
    max_steps: u64,

    /// Safety cap on steps when running the concrete solution for display
    #[arg(long = "demo-steps", default_value_t = 1_000_000)]
    demo_steps: u64,
}

fn parse_hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len() / 2);
    let mut digits = s.chars().filter_map(|c| c.to_digit(16));
    while let Some(hi) = digits.next() {
        let lo = digits
            .next()
            .ok_or("Hex string must have an even number of hex digits")?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn to_dec(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len().saturating_mul(4));
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        write!(s, "{b}").unwrap();
    }
    s
}

fn main() {
    let args = Args::parse();
    // Input preference: decimal bytes (positional). If --hex is provided, use it.
    let target: Vec<u8> = if let Some(hexstr) = args.hex.as_deref() {
        match parse_hex_bytes(hexstr) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Invalid hex input: {}", e);
                std::process::exit(2);
            }
        }
    } else {
        args.bytes
    };

    if target.is_empty() {
        eprintln!("Target sequence must not be empty. Provide decimal bytes (0..=255), e.g.:");
        eprintln!("  bf_search 0 1 2 3");
        std::process::exit(2);
    }

    if !args.beta.is_finite() || !args.gamma.is_finite() {
        eprintln!("Scoring weights must be finite.");
        std::process::exit(2);
    }

    println!("Target length: {} bytes", target.len());
    println!(
        "Scoring: score = correct - {:.3} * min_len - {:.3} * log2(steps + 1)",
        args.beta, args.gamma
    );
    println!("Press Ctrl+C to stop at any time.");

    let available = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = args.threads.map_or(available, |n| n.get().min(available));
    let mut search = Search::new(
        &target,
        args.beta,
        args.gamma,
        args.max_steps,
        args.exhaustive,
        threads,
    );
    let mut seen = HashSet::new();
    let first = if args.ordered {
        None
    } else {
        search.parallel_first()
    };
    for code in first
        .into_iter()
        .chain(std::iter::from_fn(|| search.next_solution()))
    {
        if seen.contains(&code) {
            continue;
        }
        println!("\nSolution #{} found:", seen.len() + 1);
        println!("Program length (inst): {}", code.len());
        println!("Program (Brainfuck):\n{code}");

        let (output, steps, halted) = machine::demo(
            code.as_bytes(),
            target.len().saturating_add(args.extra),
            args.demo_steps,
        );
        println!("\nOutput (first {} bytes shown):", output.len());
        println!("DEC  : {}", to_dec(&output));
        println!("Interpreter steps during demo: {steps} (halted: {halted})");

        seen.insert(code);
        if let Some(limit) = args.solutions {
            if seen.len() == limit.get() {
                return;
            }
        } else {
            print!("\nPress Enter to search for the next different solution (or 'q' + Enter to quit): ");
            io::stdout().flush().ok();
            let mut line = String::new();
            if !matches!(io::stdin().read_line(&mut line), Ok(1..))
                || line.trim().eq_ignore_ascii_case("q")
            {
                return;
            }
        }
    }
    if seen.is_empty() {
        println!("Search space exhausted without finding a solution.");
    } else {
        println!("Search space exhausted.");
    }
}
