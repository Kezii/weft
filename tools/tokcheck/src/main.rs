//! tokcheck FILE...
//! Tokenizes each file with proc_macro2 (the token model of Rust macros).
//! Fails if a file cannot be tokenized; with -v it prints the suffixed
//! literals (physical quantities) to check that they are read correctly.
use proc_macro2::{TokenStream, TokenTree};
use std::{env, fs, process::ExitCode, str::FromStr};

fn walk(ts: TokenStream, verbose: bool, lits: &mut usize) {
    for tt in ts {
        match tt {
            TokenTree::Group(g) => walk(g.stream(), verbose, lits),
            TokenTree::Literal(l) => {
                let s = l.to_string();
                let first = s.chars().next().unwrap_or(' ');
                if first.is_ascii_digit() && s.chars().any(|c| c.is_ascii_alphabetic()) {
                    *lits += 1;
                    if verbose {
                        let p = l.span().start();
                        println!("  {}:{}  {}", p.line, p.column + 1, s);
                    }
                }
            }
            _ => {}
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let verbose = args.iter().any(|a| a == "-v");
    let mut ok = true;
    for path in args.iter().filter(|a| *a != "-v") {
        let src = fs::read_to_string(path).expect("reading the file");
        match TokenStream::from_str(&src) {
            Ok(ts) => {
                let mut lits = 0;
                if verbose { println!("{path}:"); }
                walk(ts, verbose, &mut lits);
                println!("ok    {path}  ({lits} quantities with units)");
            }
            Err(e) => {
                ok = false;
                let p = e.span().start();
                println!("ERROR {path}:{}:{}  {e}", p.line, p.column + 1);
            }
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
