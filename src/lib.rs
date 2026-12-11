//! paste — merge lines of files horizontally.
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{self, BufRead, BufReader};

/// Read all lines of a file (without trailing newline markers kept).
pub fn read_lines<R: BufRead>(r: R) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    for line in r.lines() {
        out.push(line?);
    }
    Ok(out)
}

/// Paste files column-wise: line i of output joins line i of each file
/// with `delim` between columns. Shorter files contribute empty fields.
pub fn paste_columns(files: &[Vec<String>], delim: &str) -> Vec<String> {
    let max = files.iter().map(|f| f.len()).max().unwrap_or(0);
    let mut out = Vec::with_capacity(max);
    for i in 0..max {
        let mut row = String::new();
        for (fi, f) in files.iter().enumerate() {
            if fi > 0 {
                row.push_str(delim);
            }
            if let Some(l) = f.get(i) {
                row.push_str(l);
            }
        }
        out.push(row);
    }
    out
}

/// Paste serially (-s): join all lines of each file with delim, one row per file.
pub fn paste_serial(files: &[Vec<String>], delim: &str) -> Vec<String> {
    files.iter().map(|f| f.join(delim)).collect()
}

/// Load files for paste ("-" = stdin handled by caller passing contents).
pub fn load_files(paths: &[String]) -> io::Result<Vec<Vec<String>>> {
    let mut out = Vec::new();
    for p in paths {
        let f = File::open(p)?;
        out.push(read_lines(BufReader::new(f))?);
    }
    Ok(out)
}
