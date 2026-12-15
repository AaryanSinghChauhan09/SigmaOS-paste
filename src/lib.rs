// SPDX-License-Identifier: GPL-3.0-or-later
//! Faithful port of GNU coreutils `paste` (paste.c).
//!
//! Column-wise (`paste_parallel`) and serial (`paste_serial`) merging of
//! input lines with a cyclically-reused delimiter list supporting
//! backslash escapes (`collapse_escapes`), `-z` NUL line delimiters,
//! `-` standard input (shareable between operands), and GNU's exact
//! delimiter-position preservation for exhausted files.
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::io::{self, Read};
use std::rc::Rc;

/// EMPTY_DELIM: a NUL byte in the delimiter list emits nothing.
const EMPTY_DELIM: u8 = 0;

// ---------------------------------------------------------------------------
// Byte sources
// ---------------------------------------------------------------------------

/// A pull-style byte source, one per input file. `getc` returns `Ok(None)`
/// at end of input, mirroring C `getc`/`EOF`.
pub trait Getc {
    fn getc(&mut self) -> io::Result<Option<u8>>;
}

/// In-memory source (tests, regular files read fully).
pub struct SliceCur<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SliceCur<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
}

impl Getc for SliceCur<'_> {
    fn getc(&mut self) -> io::Result<Option<u8>> {
        if self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            Ok(Some(b))
        } else {
            Ok(None)
        }
    }
}

/// Shared standard input: every `-` operand pulls from the same stream,
/// exactly like multiple `FILE*` handles on `stdin` in C.
pub struct SharedStdin<R: Read> {
    inner: Rc<RefCell<io::BufReader<R>>>,
}

impl<R: Read> SharedStdin<R> {
    pub fn new(r: R) -> Self {
        Self {
            inner: Rc::new(RefCell::new(io::BufReader::new(r))),
        }
    }

    /// A handle that shares the underlying stream.
    pub fn handle(&self) -> StdinHandle<R> {
        StdinHandle {
            inner: Rc::clone(&self.inner),
        }
    }
}

pub struct StdinHandle<R: Read> {
    inner: Rc<RefCell<io::BufReader<R>>>,
}

impl<R: Read> Getc for StdinHandle<R> {
    fn getc(&mut self) -> io::Result<Option<u8>> {
        let mut b = [0u8; 1];
        loop {
            let res = {
                let mut inner = self.inner.borrow_mut();
                inner.read(&mut b)
            };
            match res {
                Ok(0) => return Ok(None),
                Ok(_) => return Ok(Some(b[0])),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

/// Buffered reader source for regular files.
pub struct ReaderCur<R: Read> {
    inner: io::BufReader<R>,
}

impl<R: Read> ReaderCur<R> {
    pub fn new(r: R) -> Self {
        Self {
            inner: io::BufReader::new(r),
        }
    }
}

impl<R: Read> Getc for ReaderCur<R> {
    fn getc(&mut self) -> io::Result<Option<u8>> {
        let mut b = [0u8; 1];
        loop {
            match self.inner.read(&mut b) {
                Ok(0) => return Ok(None),
                Ok(_) => return Ok(Some(b[0])),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// collapse_escapes — delimiter list decoding
// ---------------------------------------------------------------------------

/// Convert backslash escapes in a `-d LIST` argument.
/// `\0 \b \f \n \r \t \v \\` map to their byte values; `\x` yields `x`.
/// Error returned when a delimiter list ends in an unescaped backslash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollapseError;

/// Returns `Err(CollapseError)` when the list ends in an odd backslash.
pub fn collapse_escapes(arg: &[u8]) -> Result<Vec<u8>, CollapseError> {
    let mut out = Vec::with_capacity(arg.len());
    let mut i = 0usize;
    while i < arg.len() {
        if arg[i] != b'\\' {
            out.push(arg[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= arg.len() {
            return Err(CollapseError); // trailing lone backslash
        }
        let c = arg[i];
        i += 1;
        out.push(match c {
            b'0' => EMPTY_DELIM,
            b'b' => 0x08,
            b'f' => 0x0C,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 0x0B,
            b'\\' => b'\\',
            other => other,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// paste_parallel
// ---------------------------------------------------------------------------

/// Read errors collected during the run: (file index, message).
pub type PasteErrors = Vec<(usize, String)>;

fn next_delim(delims: &[u8], ptr: &mut usize) -> Option<u8> {
    if delims.is_empty() {
        return None;
    }
    let d = delims[*ptr];
    *ptr += 1;
    if *ptr == delims.len() {
        *ptr = 0;
    }
    Some(d)
}

fn emit_delim(out: &mut Vec<u8>, delims: &[u8], ptr: &mut usize) {
    if let Some(d) = next_delim(delims, ptr) {
        if d != EMPTY_DELIM {
            out.push(d);
        }
    }
}

/// Column-wise paste. `files` are pulled lazily so `-` operands can share
/// one stdin stream. Returns per-file read errors (file already closed).
#[allow(clippy::too_many_arguments)]
pub fn paste_parallel(
    files: &mut [Box<dyn Getc + '_>],
    delims: &[u8],
    line_delim: u8,
    out: &mut Vec<u8>,
) -> PasteErrors {
    let nfiles = files.len();
    let mut errors = PasteErrors::new();
    let mut open: Vec<bool> = vec![true; nfiles];
    let mut files_open = nfiles;

    while files_open > 0 {
        let mut somedone = false;
        let mut delimptr = 0usize;
        let mut delbuf: Vec<u8> = Vec::new();

        for i in 0..nfiles {
            if files_open == 0 {
                break;
            }
            let mut chr: Option<u8> = None;
            let mut err: Option<io::Error> = None;
            let mut sometodo = false;

            if open[i] {
                match files[i].getc() {
                    Ok(c) => chr = c,
                    Err(e) => err = Some(e),
                }
                if chr.is_some() && !delbuf.is_empty() {
                    out.extend_from_slice(&delbuf);
                    delbuf.clear();
                }
                while let Some(c) = chr {
                    sometodo = true;
                    if c == line_delim {
                        break;
                    }
                    out.push(c);
                    match files[i].getc() {
                        Ok(nc) => chr = nc,
                        Err(e) => {
                            err = Some(e);
                            chr = None;
                        }
                    }
                }
            }

            if !sometodo {
                // EOF, read error, or already-closed file: close it.
                if open[i] {
                    open[i] = false;
                    files_open -= 1;
                    if let Some(e) = err {
                        errors.push((i, e.to_string()));
                    }
                }
                if i + 1 == nfiles {
                    // End of this output line.
                    if somedone {
                        if !delbuf.is_empty() {
                            out.extend_from_slice(&delbuf);
                        }
                        out.push(line_delim);
                    }
                    continue;
                }
                // Closed file: stash its delimiter position in delbuf.
                if let Some(d) = next_delim(delims, &mut delimptr) {
                    if d != EMPTY_DELIM {
                        delbuf.push(d);
                    }
                }
            } else {
                somedone = true;
                if i + 1 != nfiles {
                    // Replace the line delimiter (or EOF) with the next
                    // delimiter in the cycle.
                    emit_delim(out, delims, &mut delimptr);
                } else {
                    // Last file: a missing trailing newline still gets one.
                    out.push(chr.unwrap_or(line_delim));
                }
            }
        }
    }
    errors
}

// ---------------------------------------------------------------------------
// paste_serial
// ---------------------------------------------------------------------------

/// Serial paste: one output line per input file, lines joined by the
/// cyclic delimiter list (cycle restarts per file).
pub fn paste_serial(
    files: &mut [Box<dyn Getc + '_>],
    delims: &[u8],
    line_delim: u8,
    out: &mut Vec<u8>,
) -> PasteErrors {
    let mut errors = PasteErrors::new();
    for (i, f) in files.iter_mut().enumerate() {
        let mut delimptr = 0usize;
        // charold: last char read; None models C EOF (-1).
        let mut charold = match f.getc() {
            Ok(c) => c,
            Err(e) => {
                // C getc returns EOF on error; the tail logic below still
                // emits line_delim, and the error is reported afterwards.
                errors.push((i, io::Error::from(e.kind()).to_string()));
                None
            }
        };
        if charold.is_some() {
            loop {
                match f.getc() {
                    Ok(Some(cn)) => {
                        if charold == Some(line_delim) {
                            emit_delim(out, delims, &mut delimptr);
                        } else if let Some(co) = charold {
                            out.push(co);
                        }
                        charold = Some(cn);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        errors.push((i, e.to_string()));
                        break;
                    }
                }
            }
            // EOF (or error): emit the last character raw.
            if let Some(co) = charold {
                out.push(co);
            }
        }
        // charold != line_delim covers EOF(-1) and non-delimiter tails.
        if charold != Some(line_delim) {
            out.push(line_delim);
        }
    }
    errors
}

/// Convenience: run parallel paste over in-memory inputs.
pub fn paste_parallel_bytes(inputs: &[&[u8]], delims: &[u8], line_delim: u8) -> Vec<u8> {
    let mut files: Vec<Box<dyn Getc>> = inputs
        .iter()
        .map(|d| Box::new(SliceCur::new(d)) as Box<dyn Getc + '_>)
        .collect();
    let mut out = Vec::new();
    paste_parallel(&mut files, delims, line_delim, &mut out);
    out
}

/// Convenience: run serial paste over in-memory inputs.
pub fn paste_serial_bytes(inputs: &[&[u8]], delims: &[u8], line_delim: u8) -> Vec<u8> {
    let mut files: Vec<Box<dyn Getc>> = inputs
        .iter()
        .map(|d| Box::new(SliceCur::new(d)) as Box<dyn Getc + '_>)
        .collect();
    let mut out = Vec::new();
    paste_serial(&mut files, delims, line_delim, &mut out);
    out
}
