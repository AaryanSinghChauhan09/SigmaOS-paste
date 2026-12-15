// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for the SigmaOS `paste` port (AAA pattern).
//!
//! Unit-level coverage of `collapse_escapes` and the parallel/serial
//! engines over in-memory sources, plus binary-level differential tests
//! asserting byte-identical stdout/stderr/exit status vs GNU `paste`.

use sigmaos_paste::{
    collapse_escapes, paste_parallel, paste_parallel_bytes, paste_serial_bytes, Getc, ReaderCur,
    SliceCur,
};
use std::io::Write;
use std::process::{Command, Output, Stdio};

// ---------------------------------------------------------------------------
// collapse_escapes
// ---------------------------------------------------------------------------

#[test]
fn collapse_escapes_maps_backslash_sequences() {
    // Arrange & Act & Assert
    assert_eq!(collapse_escapes(b"a\\tb\\nc").unwrap(), b"a\tb\nc");
    assert_eq!(collapse_escapes(b"\\0").unwrap(), vec![0u8]);
    assert_eq!(collapse_escapes(b"\\\\").unwrap(), b"\\");
    assert_eq!(collapse_escapes(b"\\x").unwrap(), b"x"); // unknown → literal
    assert_eq!(
        collapse_escapes(b"\\b\\f\\r\\v").unwrap(),
        vec![0x08, 0x0C, 0x0D, 0x0B]
    );
    assert!(collapse_escapes(b"abc\\").is_err()); // trailing backslash
    assert!(collapse_escapes(b"\\\\\\").is_err()); // odd count
    assert_eq!(collapse_escapes(b"\\\\\\\\").unwrap(), b"\\\\"); // even → two
}

// ---------------------------------------------------------------------------
// paste_parallel
// ---------------------------------------------------------------------------

#[test]
fn parallel_joins_columns_with_tab_default() {
    // Arrange & Act & Assert
    let out = paste_parallel_bytes(&[b"a1\na2\n", b"b1\nb2\n"], b"\t", b'\n');
    assert_eq!(out, b"a1\tb1\na2\tb2\n");
}

#[test]
fn parallel_shorter_file_contributes_empty_fields() {
    // Arrange
    let inputs: &[&[u8]] = &[b"a1\na2\na3\n", b"b1\n"];
    // Act
    let out = paste_parallel_bytes(inputs, b"\t", b'\n');
    // Assert — file2 EOFs: its delimiter positions are preserved
    assert_eq!(out, b"a1\tb1\na2\t\na3\t\n");
}

#[test]
fn parallel_delimiter_list_cycles_per_line() {
    // Arrange
    let inputs: &[&[u8]] = &[b"a\n", b"b\n", b"c\n", b"d\n"];
    // Act
    let out = paste_parallel_bytes(inputs, b",;", b'\n');
    // Assert — cycle restarts each output line
    assert_eq!(out, b"a,b;c,d\n");
}

#[test]
fn parallel_missing_trailing_newline_gets_delimiter() {
    // Arrange — file1 lacks trailing newline
    let inputs: &[&[u8]] = &[b"a1", b"b1\n"];
    // Act
    let out = paste_parallel_bytes(inputs, b"\t", b'\n');
    // Assert
    assert_eq!(out, b"a1\tb1\n");
}

#[test]
fn parallel_last_file_missing_newline_still_terminated() {
    // Arrange — POSIX: last file's unterminated line gets a newline
    let inputs: &[&[u8]] = &[b"a1\n", b"b1"];
    // Act
    let out = paste_parallel_bytes(inputs, b"\t", b'\n');
    // Assert
    assert_eq!(out, b"a1\tb1\n");
}

#[test]
fn parallel_empty_delim_list_emits_nothing() {
    // Arrange — collapsed "\\0" → single NUL → EMPTY_DELIM
    let d = collapse_escapes(b"\\0").unwrap();
    // Act
    let out = paste_parallel_bytes(&[b"a1\n", b"b1\n"], &d, b'\n');
    // Assert
    assert_eq!(out, b"a1b1\n");
}

#[test]
fn parallel_all_files_empty_produces_no_output() {
    // Arrange & Act & Assert
    let out = paste_parallel_bytes(&[b"", b""], b"\t", b'\n');
    assert_eq!(out, b"");
}

#[test]
fn parallel_empty_lines_count_as_data() {
    // Arrange — a blank line is still a line
    let inputs: &[&[u8]] = &[b"\n", b"x\n"];
    // Act
    let out = paste_parallel_bytes(inputs, b"\t", b'\n');
    // Assert
    assert_eq!(out, b"\tx\n");
}

#[test]
fn parallel_zero_delimiter_mode() {
    // Arrange
    let inputs: &[&[u8]] = &[b"a1\0a2\0", b"b1\0"];
    // Act
    let out = paste_parallel_bytes(inputs, b"\t", 0);
    // Assert
    assert_eq!(out, b"a1\tb1\0a2\t\0");
}

#[test]
fn parallel_shared_stdin_handles_interleave() {
    // Arrange — two "-" operands share one stream, like C stdin FILE*
    let shared = sigmaos_paste::SharedStdin::new(&b"s1\ns2\ns3\n"[..]);
    let h1 = shared.handle();
    let h2 = shared.handle();
    let mut getcs: Vec<Box<dyn Getc + '_>> = vec![Box::new(h1), Box::new(h2)];
    // Act
    let mut out = Vec::new();
    paste_parallel(&mut getcs, b"\t", b'\n', &mut out);
    // Assert — alternating lines from the single stream
    assert_eq!(out, b"s1\ts2\ns3\t\n");
}

#[test]
fn parallel_reader_cur_reads_files() {
    // Arrange
    let mut c = ReaderCur::new(&b"xy\n"[..]);
    // Act & Assert
    assert_eq!(c.getc().unwrap(), Some(b'x'));
    assert_eq!(c.getc().unwrap(), Some(b'y'));
    assert_eq!(c.getc().unwrap(), Some(b'\n'));
    assert_eq!(c.getc().unwrap(), None);
}

#[test]
fn parallel_slice_cur_simple() {
    // Arrange
    let mut c = SliceCur::new(b"ab");
    // Act & Assert
    assert_eq!(c.getc().unwrap(), Some(b'a'));
    assert_eq!(c.getc().unwrap(), Some(b'b'));
    assert_eq!(c.getc().unwrap(), None);
}

// ---------------------------------------------------------------------------
// paste_serial
// ---------------------------------------------------------------------------

#[test]
fn serial_joins_lines_with_cycled_delimiters() {
    // Arrange & Act & Assert
    let out = paste_serial_bytes(&[b"a\nb\nc\n"], b",;", b'\n');
    assert_eq!(out, b"a,b;c\n");
}

#[test]
fn serial_delim_cycle_restarts_per_file() {
    // Arrange
    let inputs: &[&[u8]] = &[b"a\nb\n", b"x\ny\nz\n"];
    // Act
    let out = paste_serial_bytes(inputs, b",;", b'\n');
    // Assert — each file restarts at ','
    assert_eq!(out, b"a,b\nx,y;z\n");
}

#[test]
fn serial_missing_trailing_newline_gets_one() {
    // Arrange
    let out = paste_serial_bytes(&[b"a\nb"], b"\t", b'\n');
    // Assert
    assert_eq!(out, b"a\tb\n");
}

#[test]
fn serial_empty_file_emits_bare_newline() {
    // Arrange & Act & Assert — GNU emits line_delim even for empty input
    let out = paste_serial_bytes(&[b""], b"\t", b'\n');
    assert_eq!(out, b"\n");
}

#[test]
fn serial_single_newline_file() {
    // Arrange — one empty line: no delimiter consumed
    let out = paste_serial_bytes(&[b"\n"], b",;", b'\n');
    // Assert
    assert_eq!(out, b"\n");
}

#[test]
fn serial_consecutive_newlines_emit_consecutive_delims() {
    // Arrange
    let out = paste_serial_bytes(&[b"a\n\nb\n"], b"|", b'\n');
    // Assert
    assert_eq!(out, b"a||b\n");
}

#[test]
fn serial_zero_mode() {
    // Arrange
    let out = paste_serial_bytes(&[b"a\0b\0"], b"|", 0);
    // Assert
    assert_eq!(out, b"a|b\0");
}

// ---------------------------------------------------------------------------
// Binary-level differential tests vs GNU paste
// ---------------------------------------------------------------------------

fn paste_shim_dir() -> std::path::PathBuf {
    static SHIM: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    SHIM.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("sigmaos-paste-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("paste");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_paste"), &link).unwrap();
        dir
    })
    .clone()
}

fn gnu_shim_dir() -> std::path::PathBuf {
    static SHIM: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    SHIM.get_or_init(|| {
        let dir =
            std::env::temp_dir().join(format!("sigmaos-gnu-paste-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("paste");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("/usr/bin/paste", &link).unwrap();
        dir
    })
    .clone()
}

fn run_paste(
    prog_path: &std::path::Path,
    args: &[&str],
    cwd: &std::path::Path,
    input: &[u8],
) -> Output {
    let mut child = Command::new("paste")
        .args(args)
        .current_dir(cwd)
        .env("PATH", format!("{}:/usr/bin:/bin", prog_path.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn assert_same(args: &[&str], dir: &std::path::Path, input: &[u8]) {
    let gnu = run_paste(&gnu_shim_dir(), args, dir, input);
    let ours = run_paste(&paste_shim_dir(), args, dir, input);
    assert_eq!(
        ours.status.code(),
        gnu.status.code(),
        "exit code differs for {args:?}: ours={:?} gnu={:?}",
        ours.status.code(),
        gnu.status.code()
    );
    assert_eq!(
        ours.stdout,
        gnu.stdout,
        "stdout differs for {args:?}\ngnu: {:?}\nours: {:?}",
        String::from_utf8_lossy(&gnu.stdout),
        String::from_utf8_lossy(&ours.stdout)
    );
    assert_eq!(
        ours.stderr,
        gnu.stderr,
        "stderr differs for {args:?}\ngnu: {:?}\nours: {:?}",
        String::from_utf8_lossy(&gnu.stderr),
        String::from_utf8_lossy(&ours.stderr)
    );
}

#[test]
fn binary_matches_gnu_matrix() {
    // Arrange — fixture files
    let dir = std::env::temp_dir().join(format!("sigmaos-paste-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a"), "a1\na2\na3\n").unwrap();
    std::fs::write(dir.join("b"), "b1\nb2\n").unwrap();
    std::fs::write(dir.join("c"), "c1\n").unwrap();
    std::fs::write(dir.join("noeol"), "x1\nx2").unwrap();
    std::fs::write(dir.join("empty"), "").unwrap();
    std::fs::write(dir.join("nl"), "\n").unwrap();
    std::fs::write(dir.join("z1"), b"p\0q\0").unwrap();
    std::fs::write(dir.join("z2"), b"r\0").unwrap();

    let cases: &[&[&str]] = &[
        &["a", "b"],
        &["a", "b", "c"],
        &["-d", ",", "a", "b", "c"],
        &["-d", ",;", "a", "b", "c"],
        &["-d", "", "a", "b"],
        &["-d", "\\t", "a", "b"],
        &["-d", "x\\ny", "a", "b", "c"],
        &["-d", "\\0", "a", "b"],
        &["-d", "ab\\", "a", "b"], // trailing backslash error
        &["-s", "a"],
        &["-s", "a", "b"],
        &["-s", "-d", ",;", "a"],
        &["-s", "empty"],
        &["-s", "nl"],
        &["-s", "noeol"],
        &["a", "noeol"],
        &["-d", ":", "a", "noeol", "b"],
        &["noeol"],
        &["-z", "z1", "z2"],
        &["-z", "-s", "z1"],
        &["--serial", "a", "b"],
        &["--delimiters=:", "a", "b", "c"],
        &["-sd,", "a", "b", "c"],
        &["-d:", "-d;", "a", "b"], // last -d wins
        &["a", "-s", "b"],         // option after operand (permutation)
        &["a", "b", "-d", ":"],
        &["--", "a", "b"],
        &["nonexistent", "a"],
        &["-s", "nonexistent", "a"],
        &["a", "nonexistent", "b"],
        &["--bogus"],
        &["-x", "a"],
        &["--help"],
        &["--version"],
    ];
    for args in cases {
        assert_same(args, &dir, b"");
    }

    // stdin cases
    let stdin_cases: &[&[&str]] = &[
        &["-"],
        &["-", "-"],
        &["-", "a", "-"],
        &["-s", "-", "-"],
        &["-s", "-"],
        &["a", "-"],
    ];
    for args in stdin_cases {
        assert_same(args, &dir, b"s1\ns2\ns3\n");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
