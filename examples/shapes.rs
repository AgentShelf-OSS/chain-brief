//! Development aid: print the cost shape of every function in the files named on standard input.
//!
//!   git ls-files '*.ts' | cargo run --release --example shapes
//!
//! One line per function: PATH<tab>FUNCTION<tab>depth,await,seqAwait,branches,lines,line.
//! A file whose brackets do not balance prints PATH<tab>!unread.

use std::io::{BufRead, Write};

fn main() {
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for path in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let source = String::from_utf8_lossy(&bytes);
        if chain_brief::lang::of(&path).is_none() {
            continue; // not a language the tool reads
        }
        match chain_brief::lang::measure(&path, &source) {
            None => writeln!(out, "{path}\t!unread").unwrap(),
            Some(shapes) => {
                for (name, shape) in shapes {
                    writeln!(out, "{path}\t{name}\t{},{},{},{},{},{}", shape.depth, shape.awaits, shape.seq_await, shape.branches, shape.lines, shape.line).unwrap();
                }
            }
        }
    }
}
