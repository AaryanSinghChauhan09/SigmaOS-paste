#![forbid(unsafe_code)]
use sigmaos_paste::{paste_serial, read_lines};
use std::env;
use std::fs::File;
use std::io::{self, BufReader};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "--version") {
        println!("Usage: paste [OPTION]... [FILE]...\n\nWrite lines consisting of sequentially corresponding lines\nfrom each FILE, separated by TABs.\n\n  -d, --delimiters=LIST  reuse characters from LIST instead of TABs\n  -s, --serial          paste one file at a time instead of in parallel\n      --help        display this help and exit\n      --version     output version information and exit");
        return ExitCode::SUCCESS;
    }
    let mut delim = "\t".to_string();
    let mut serial = false;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-d" | "--delimiters" => {
                i += 1;
                if i < args.len() {
                    delim = args[i].clone();
                }
            }
            "-s" | "--serial" => serial = true,
            s if s.starts_with("--delimiters=") => delim = s[13..].to_string(),
            s if s.starts_with('-') && s.len() > 1 => {
                // GNU getopt cluster: 'd' consumes the rest of the cluster
                // or the next argument.
                let chars: Vec<char> = s[1..].chars().collect();
                let mut j = 0;
                while j < chars.len() {
                    match chars[j] {
                        's' => serial = true,
                        'd' => {
                            let rest: String = chars[j + 1..].iter().collect();
                            if !rest.is_empty() {
                                delim = rest;
                            } else {
                                i += 1;
                                if i < args.len() {
                                    delim = args[i].clone();
                                } else {
                                    eprintln!("paste: option requires an argument -- 'd'");
                                    eprintln!("Try 'paste --help' for more information.");
                                    return ExitCode::from(1);
                                }
                            }
                            j = chars.len();
                        }
                        _ => {
                            eprintln!("paste: invalid option -- '{}'", chars[j]);
                            eprintln!("Try 'paste --help' for more information.");
                            return ExitCode::from(1);
                        }
                    }
                    j += 1;
                }
            }
            _ => files.push(a.clone()),
        }
        i += 1;
    }
    if files.is_empty() {
        files.push("-".to_string());
    }
    // GNU -d cycles through delimiter chars
    let delim_chars: Vec<String> = delim.chars().map(|c| c.to_string()).collect();
    let mut loaded: Vec<Vec<String>> = Vec::new();
    for f in &files {
        let res = if f == "-" {
            read_lines(BufReader::new(io::stdin().lock()))
        } else {
            File::open(f).and_then(|file| read_lines(BufReader::new(file)))
        };
        match res {
            Ok(lines) => loaded.push(lines),
            Err(e) => {
                eprintln!("paste: {f}: {e}");
                return ExitCode::from(1);
            }
        }
    }
    if serial {
        for row in paste_serial(&loaded, &delim) {
            println!("{row}");
        }
    } else {
        // per-column delimiter cycling: delimiter i between col i and i+1
        let max = loaded.iter().map(|f| f.len()).max().unwrap_or(0);
        for i in 0..max {
            let mut parts: Vec<String> = Vec::new();
            for (fi, f) in loaded.iter().enumerate() {
                let cell = f.get(i).cloned().unwrap_or_default();
                if fi > 0 {
                    let d = if delim_chars.is_empty() {
                        "\t".to_string()
                    } else {
                        delim_chars[(fi - 1) % delim_chars.len()].clone()
                    };
                    parts.push(d);
                }
                parts.push(cell);
            }
            println!("{}", parts.concat());
        }
    }
    ExitCode::SUCCESS
}
