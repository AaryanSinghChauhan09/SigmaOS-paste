// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! CLI for the SigmaOS `paste` port — faithful to GNU coreutils paste:
//! getopt_long emulation, collapse_escapes delimiter decoding, parallel
//! and serial merge engines, `-` shared standard input.

use sigmaos_paste::{
    collapse_escapes, paste_parallel, paste_serial, quotef as quotef_bytes, Getc, ReaderCur,
    SharedStdin,
};

type OpenedFiles = (Vec<Option<ReaderCur<File>>>, SharedStdin<io::Stdin>, bool);
use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const VERSION: &str = "paste (GNU coreutils) 9.4\n\
Copyright (C) 2023 Free Software Foundation, Inc.\n\
License GPLv3+: GNU GPL version 3 or later <https://gnu.org/licenses/gpl.html>.\n\
This is free software: you are free to change and redistribute it.\n\
There is NO WARRANTY, to the extent permitted by law.\n\
\n\
Written by David M. Ihnat and David MacKenzie.\n";

const HELP_TEMPLATE: &str = r#"Usage: {prog} [OPTION]... [FILE]...
Write lines consisting of the sequentially corresponding lines from
each FILE, separated by TABs, to standard output.

With no FILE, or when FILE is -, read standard input.

Mandatory arguments to long options are mandatory for short options too.
  -d, --delimiters=LIST   reuse characters from LIST instead of TABs
  -s, --serial            paste one file at a time instead of in parallel
  -z, --zero-terminated    line delimiter is NUL, not newline
      --help        display this help and exit
      --version     output version information and exit

GNU coreutils online help: <https://www.gnu.org/software/coreutils/>
Full documentation <https://www.gnu.org/software/coreutils/paste>
or available locally via: info '(coreutils) paste invocation'
"#;

fn help_text() -> String {
    with_translation_line(&HELP_TEMPLATE.replace("{prog}", &prog()))
}

fn prog() -> String {
    env::args_os()
        .next()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "paste".into())
}

fn try_help() -> ! {
    eprintln!("Try '{} --help' for more information.", prog());
    std::process::exit(1);
}

fn fatal(msg: &str) -> ! {
    eprintln!("{}: {}", prog(), msg);
    std::process::exit(1);
}

/// os error text without Rust's " (os error N)" suffix.
fn os_msg(e: &io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(p) if s.ends_with(')') => s[..p].to_string(),
        _ => s,
    }
}

// ---- getopt_long emulation ("d:sz", permuting) ----

#[derive(Clone, Copy, PartialEq, Eq)]
enum LongKind {
    Serial,
    Delimiters,
    ZeroTerminated,
    Help,
    Version,
}

const LONGOPTS: &[(&str, LongKind, bool)] = &[
    ("serial", LongKind::Serial, false),
    ("delimiters", LongKind::Delimiters, true),
    ("zero-terminated", LongKind::ZeroTerminated, false),
    ("help", LongKind::Help, false),
    ("version", LongKind::Version, false),
];

fn canonical_name(k: LongKind) -> &'static str {
    match k {
        LongKind::Serial => "serial",
        LongKind::Delimiters => "delimiters",
        LongKind::ZeroTerminated => "zero-terminated",
        LongKind::Help => "help",
        LongKind::Version => "version",
    }
}

fn resolve_long(name: &[u8], disp: &[u8]) -> Result<(LongKind, bool), String> {
    let n = String::from_utf8_lossy(name);
    let matches: Vec<(LongKind, bool)> = LONGOPTS
        .iter()
        .filter(|(lname, _, _)| lname.starts_with(n.as_ref()))
        .map(|(_, k, a)| (*k, *a))
        .collect();
    let names: Vec<&str> = LONGOPTS
        .iter()
        .filter(|(lname, _, _)| lname.starts_with(n.as_ref()))
        .map(|(lname, _, _)| *lname)
        .collect();
    match names.len() {
        0 => Err(format!(
            "unrecognized option '--{}'",
            String::from_utf8_lossy(disp)
        )),
        1 => Ok(matches[0]),
        _ => {
            let poss: Vec<String> = names.iter().map(|s| format!("'--{}'", s)).collect();
            Err(format!(
                "option '--{}' is ambiguous; possibilities: {}",
                String::from_utf8_lossy(disp),
                poss.join(" ")
            ))
        }
    }
}

struct Opts {
    delim_arg: Vec<u8>,
    serial: bool,
    zero: bool,
    files: Vec<Vec<u8>>,
    help: bool,
    version: bool,
}

fn getopt_error(msg: String) -> ! {
    eprintln!("{}: {}", prog(), msg);
    try_help();
}

fn parse_args(args: &[OsString]) -> Opts {
    let mut o = Opts {
        delim_arg: b"\t".to_vec(),
        serial: false,
        zero: false,
        files: Vec::new(),
        help: false,
        version: false,
    };
    let raw: Vec<&[u8]> = args.iter().map(|a| a.as_bytes()).collect();

    // GNU getopt permutes: options may follow operands.
    let mut i = 1usize;
    let mut end_opts = false;
    while i < raw.len() {
        let a = raw[i];
        if !end_opts && a.len() > 1 && a[0] == b'-' {
            if a == b"--" {
                end_opts = true;
                i += 1;
                continue;
            }
            if a.starts_with(b"--") {
                let body = &a[2..];
                let eq = body.iter().position(|&b| b == b'=');
                let (name, inline) = match eq {
                    Some(pos) => (&body[..pos], Some(&body[pos + 1..])),
                    None => (body, None),
                };
                let (kind, has_arg) = match resolve_long(name, body) {
                    Ok(k) => k,
                    Err(mut e) => {
                        if e.starts_with("unrecognized option") {
                            e = format!(
                                "unrecognized option '--{}'",
                                String::from_utf8_lossy(body)
                            );
                        }
                        getopt_error(e);
                    }
                };
                let val: Option<Vec<u8>> = if has_arg {
                    match inline {
                        Some(v) => Some(v.to_vec()),
                        None => {
                            if i + 1 < raw.len() {
                                i += 1;
                                Some(raw[i].to_vec())
                            } else {
                                getopt_error(format!(
                                    "option '--{}' requires an argument",
                                    canonical_name(kind)
                                ));
                            }
                        }
                    }
                } else {
                    if inline.is_some() {
                        getopt_error(format!(
                            "option '--{}' doesn't allow an argument",
                            canonical_name(kind)
                        ));
                    }
                    None
                };
                apply(&mut o, kind, val.as_deref());
            } else {
                // short cluster
                let mut j = 1usize;
                while j < a.len() {
                    let c = a[j];
                    match c {
                        b'd' => {
                            let v = if j + 1 < a.len() {
                                a[j + 1..].to_vec()
                            } else if i + 1 < raw.len() {
                                i += 1;
                                raw[i].to_vec()
                            } else {
                                getopt_error("option requires an argument -- 'd'".to_string());
                            };
                            apply(&mut o, LongKind::Delimiters, Some(&v));
                            break;
                        }
                        b's' => apply(&mut o, LongKind::Serial, None),
                        b'z' => apply(&mut o, LongKind::ZeroTerminated, None),
                        _ => getopt_error(format!("invalid option -- '{}'", c as char)),
                    }
                    j += 1;
                }
            }
            i += 1;
            continue;
        }
        o.files.push(a.to_vec());
        i += 1;
    }
    o
}

fn apply(o: &mut Opts, kind: LongKind, arg: Option<&[u8]>) {
    match kind {
        LongKind::Serial => o.serial = true,
        LongKind::ZeroTerminated => o.zero = true,
        LongKind::Help => o.help = true,
        LongKind::Version => o.version = true,
        LongKind::Delimiters => {
            let a = arg.unwrap_or(b"");
            // optarg[0]=='\0' → "\\0" so collapse yields a single NUL.
            o.delim_arg = if a.is_empty() {
                b"\\0".to_vec()
            } else {
                a.to_vec()
            };
        }
    }
}

/// Whether the resolved LC_MESSAGES locale name starts with "en_", which
/// suppresses the translation-bugs line in GNU --help output
/// (coreutils emit_ancillary_info). LC_ALL > LC_MESSAGES > LANG; an
/// "en_*" locale that is not installed resolves to "C" instead.
fn lc_messages_is_en() -> bool {
    let candidate = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_else(|| "C".to_string());
    candidate.starts_with("en_") && locale_installed(&candidate)
}

fn locale_installed(name: &str) -> bool {
    use std::sync::OnceLock;
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        std::process::Command::new("locale")
            .arg("-a")
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    });
    let want = split_locale(name);
    list.iter()
        .map(|e| split_locale(e.trim()))
        .any(|(l, c)| l == want.0 && c == want.1)
}

fn split_locale(name: &str) -> (String, String) {
    match name.split_once('.') {
        Some((l, c)) => (l.to_string(), normalize_codeset(c)),
        None => (name.to_string(), String::new()),
    }
}

fn normalize_codeset(codeset: &str) -> String {
    codeset
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Insert the translation-bugs line after the online-help footer when
/// the locale calls for it, mirroring coreutils emit_ancillary_info().
fn with_translation_line(help: &str) -> String {
    if lc_messages_is_en() {
        return help.to_string();
    }
    const ANCHOR: &str = "GNU coreutils online help: <https://www.gnu.org/software/coreutils/>\n";
    help.replacen(
        ANCHOR,
        &format!("{ANCHOR}Report any translation bugs to <https://translationproject.org/team/>\n"),
        1,
    )
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().collect();
    let o = parse_args(&args);

    if o.help {
        print!("{}", help_text());
        return ExitCode::SUCCESS;
    }
    if o.version {
        print!("{}", VERSION);
        return ExitCode::SUCCESS;
    }

    let delims = match collapse_escapes(&o.delim_arg) {
        Ok(d) => d,
        Err(_) => {
            // c_maybe quoting: raw unless the arg needs quotes.
            let needs_quote = o
                .delim_arg
                .iter()
                .any(|&b| !(0x20..0x7f).contains(&b) || matches!(b, b'\'' | b'"' | b' ' | b'`'));
            let shown = if needs_quote {
                format!("'{}'", String::from_utf8_lossy(&o.delim_arg))
            } else {
                String::from_utf8_lossy(&o.delim_arg).into_owned()
            };
            fatal(&format!(
                "delimiter list ends with an unescaped backslash: {}",
                shown
            ));
        }
    };
    let line_delim = if o.zero { 0 } else { b'\n' };

    let names: Vec<Vec<u8>> = if o.files.is_empty() {
        vec![b"-".to_vec()]
    } else {
        o.files.clone()
    };

    if o.serial {
        run_serial(&names, &delims, line_delim)
    } else {
        run_parallel(&names, &delims, line_delim)
    }
}

/// Build the shared stdin handle once; every `-` operand shares it.
fn stdin_shared() -> SharedStdin<io::Stdin> {
    SharedStdin::new(io::stdin())
}

fn open_files(names: &[Vec<u8>]) -> Result<OpenedFiles, (usize, String)> {
    let shared = stdin_shared();
    let mut files = Vec::with_capacity(names.len());
    let mut opened_stdin_fd = false;
    let mut have_dash = false;
    for (i, n) in names.iter().enumerate() {
        if n == b"-" {
            have_dash = true;
            files.push(None);
        } else {
            match File::open(std::ffi::OsStr::from_bytes(n)) {
                Ok(f) => {
                    use std::os::unix::io::AsRawFd;
                    if f.as_raw_fd() == 0 {
                        opened_stdin_fd = true;
                    }
                    files.push(Some(ReaderCur::new(f)));
                }
                Err(e) => return Err((i, os_msg(&e))),
            }
        }
    }
    Ok((files, shared, opened_stdin_fd && have_dash))
}

/// quotef() rendered as UTF-8 (output is always valid UTF-8:
/// unsafe bytes are emitted as $'\ooo' escapes).
fn quotef(name: &[u8]) -> String {
    String::from_utf8_lossy(&quotef_bytes(name)).into_owned()
}

fn run_parallel(names: &[Vec<u8>], delims: &[u8], line_delim: u8) -> ExitCode {
    let (files, shared, stdin_closed_conflict) = match open_files(names) {
        Ok(v) => v,
        Err((i, e)) => fatal(&format!("{}: {}", quotef(&names[i]), e)),
    };
    if stdin_closed_conflict {
        fatal("standard input is closed");
    }

    let mut getcs: Vec<Box<dyn Getc + '_>> = Vec::with_capacity(names.len());
    for f in files {
        match f {
            Some(r) => getcs.push(Box::new(r)),
            None => getcs.push(Box::new(shared.handle())),
        }
    }

    let mut out = Vec::new();
    let errors = paste_parallel(&mut getcs, delims, line_delim, &mut out);
    let mut so = io::stdout().lock();
    let _ = so.write_all(&out);
    let _ = so.flush();

    let mut code = 0u8;
    let mut se = io::stderr().lock();
    for (i, e) in errors {
        let _ = writeln!(se, "{}: {}: {}", prog(), quotef(&names[i]), e);
        code = 1;
    }
    ExitCode::from(code)
}

fn run_serial(names: &[Vec<u8>], delims: &[u8], line_delim: u8) -> ExitCode {
    // Serial mode opens each file in turn; fopen failures are reported
    // and the file is skipped entirely (no output line for it).
    let shared = stdin_shared();
    let mut out = Vec::new();
    let mut code = 0u8;
    let mut se = io::stderr().lock();

    let mut getcs: Vec<Box<dyn Getc + '_>> = Vec::new();
    let mut engine_names: Vec<&[u8]> = Vec::new();
    for n in names {
        if n == b"-" {
            getcs.push(Box::new(shared.handle()));
            engine_names.push(n);
        } else {
            match File::open(std::ffi::OsStr::from_bytes(n)) {
                Ok(f) => {
                    getcs.push(Box::new(ReaderCur::new(f)));
                    engine_names.push(n);
                }
                Err(e) => {
                    let _ = writeln!(se, "{}: {}: {}", prog(), quotef(n), os_msg(&e));
                    code = 1;
                }
            }
        }
    }
    let errors = paste_serial(&mut getcs, delims, line_delim, &mut out);
    let mut so = io::stdout().lock();
    let _ = so.write_all(&out);
    let _ = so.flush();
    for (i, e) in errors {
        let _ = writeln!(se, "{}: {}: {}", prog(), quotef(engine_names[i]), e);
        code = 1;
    }
    ExitCode::from(code)
}
