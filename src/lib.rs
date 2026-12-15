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
use std::sync::OnceLock;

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

/// strerror(3)-style text: Rust's io::Error Display appends
/// " (os error N)"; gnulib error() prints only strerror's text.
pub fn io_err_text(e: &io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(p) if s.ends_with(')') => s[..p].to_string(),
        _ => s,
    }
}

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
                        errors.push((i, io_err_text(&e)));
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
                errors.push((i, io_err_text(&e)));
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
                        errors.push((i, io_err_text(&e)));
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

// ------------------------------------------------------------------
// quotearg: faithful port of gnulib quotearg (quotef/quoteaf/quote_locale)
// ------------------------------------------------------------------
// Locale detection (gnulib gettext_quote / MB_CUR_MAX)
// ------------------------------------------------------------------

/// Whether the locale codeset is UTF-8 (single-byte locales get ''
/// quotes and per-byte isprint checks, like MB_CUR_MAX == 1).
pub fn is_utf8_locale() -> bool {
    static UTF8: OnceLock<bool> = OnceLock::new();
    *UTF8.get_or_init(|| {
        // gnulib resolves the codeset via setlocale(LC_ALL, "") +
        // nl_langinfo(CODESET); locale names like "en_IN" carry no
        // codeset suffix yet resolve to UTF-8 through the locale
        // archive, so ask `locale charmap` when available and fall
        // back to the environment otherwise.
        if let Ok(out) = std::process::Command::new("locale")
            .arg("charmap")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            if out.status.success() {
                let cs = String::from_utf8_lossy(&out.stdout).to_ascii_uppercase();
                let cs = cs.trim();
                if cs.contains("UTF-8") || cs.contains("UTF8") {
                    return true;
                }
                if !cs.is_empty() {
                    return false;
                }
            }
        }
        for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Ok(v) = std::env::var(var) {
                if v.is_empty() {
                    continue;
                }
                let u = v.to_ascii_uppercase();
                return u.contains("UTF-8") || u.contains("UTF8");
            }
        }
        false
    })
}

fn unibyte_locale() -> bool {
    !is_utf8_locale()
}

// ------------------------------------------------------------------
// quotearg: faithful port of quotearg_buffer_restyled for the styles
// pathchk needs (shell_escape+colon, shell_escape_always, locale).
// ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum QStyle {
    /// Resolved shell_always_quoting_style (all shell styles resolve
    /// to this inside quotearg_buffer_restyled).
    ShellAlways,
    /// c_quoting_style (single-quote restyle).
    CQuote,
    /// locale_quoting_style.
    Locale,
}

struct QState {
    out: Vec<u8>,
    elide: bool,
    style: QStyle,
    escaping: bool,
    pending_shell_escape_end: bool,
    encountered_single_quote: bool,
    all_compat: bool,
    unibyte: bool,
    qtt_colon: bool,
}

impl QState {
    #[inline]
    fn store(&mut self, c: u8) {
        self.out.push(c);
    }

    /// START_ESC — Err means C `goto force_outer_quoting_style`.
    fn start_esc(&mut self) -> Result<(), ()> {
        if self.elide {
            return Err(());
        }
        self.escaping = true;
        if self.style == QStyle::ShellAlways && !self.pending_shell_escape_end {
            self.store(b'\'');
            self.store(b'$');
            self.store(b'\'');
            self.pending_shell_escape_end = true;
        }
        self.store(b'\\');
        Ok(())
    }

    /// END_ESC — runs before every store_c.
    fn end_esc(&mut self) {
        if self.pending_shell_escape_end && !self.escaping {
            self.store(b'\'');
            self.store(b'\'');
            self.pending_shell_escape_end = false;
        }
    }
}

/// UTF-8 quote marks for locale_quoting_style (gettext_quote fallback).
fn locale_quotes() -> (&'static [u8], &'static [u8]) {
    if is_utf8_locale() {
        ("\u{2018}".as_bytes(), "\u{2019}".as_bytes())
    } else {
        (b"'", b"'")
    }
}

/// scan one char / multibyte sequence: (length, printable)
fn scan_mb(arg: &[u8], i: usize, unibyte: bool) -> (usize, bool) {
    if unibyte {
        let c = arg[i];
        return (1, (0x20..=0x7e).contains(&c));
    }
    let rest = &arg[i..];
    match std::str::from_utf8(rest) {
        Ok(s) => {
            let ch = s.chars().next().unwrap();
            (ch.len_utf8(), is_c32print(ch))
        }
        Err(e) => {
            let v = e.valid_up_to();
            if v > 0 {
                let ch = std::str::from_utf8(&rest[..v])
                    .unwrap()
                    .chars()
                    .next()
                    .unwrap();
                (ch.len_utf8(), is_c32print(ch))
            } else {
                (1, false)
            }
        }
    }
}

/// gnulib c32isprint on glibc/Linux resolves to the system iswprint(3)
/// under the (already set) locale.
fn is_c32print(ch: char) -> bool {
    !ch.is_control()
}

/// Result of one quotearg_buffer_restyled pass: output bytes plus the
/// state variables that persist across C's `goto process_input`
/// re-run (pending_shell_escape_end, encountered_single_quote,
/// all_c_and_shell_quote_compat are declared before the label in
/// coreutils 9.4's quotearg.c and therefore carry over).
#[derive(Default)]
pub struct QResult {
    out: Vec<u8>,
    pending_end: bool,
    all_compat: bool,
    encountered_sq: bool,
}

/// One pass of quotearg_buffer_restyled.
/// `pending0` seeds pending_shell_escape_end (nonzero only on the
/// C-faithful re-run after the single-quote scan pass).
/// Err(()) == C `goto force_outer_quoting_style`.
fn quotearg_pass(
    arg: &[u8],
    elide: bool,
    style: QStyle,
    qtt_colon: bool,
    pending0: bool,
) -> Result<QResult, ()> {
    let n = arg.len();
    let (left_quote, right_quote) = if style == QStyle::Locale {
        locale_quotes()
    } else {
        (&b"'"[..], &b"'"[..])
    };
    // quote_string: c/shell styles use "'" (shell) or "\"" (c);
    // locale uses right_quote.
    let quote_string: &[u8] = match style {
        QStyle::CQuote => b"\"",
        QStyle::Locale => right_quote,
        _ => b"'",
    };
    // is_shell: C `quoting_style == shell_always_quoting_style` after
    // style resolution — true for both ShellAlways and CQuote? No:
    // CQuote is the literal c_quoting_style, not shell_always.
    let is_shell = style == QStyle::ShellAlways;

    let mut q = QState {
        out: Vec::new(),
        elide,
        style,
        escaping: false,
        pending_shell_escape_end: pending0,
        encountered_single_quote: false,
        all_compat: true,
        unibyte: unibyte_locale(),
        qtt_colon,
    };

    // ---- style-resolution switch ----
    match style {
        QStyle::CQuote => {
            if !elide {
                q.store(b'"');
            }
        }
        QStyle::Locale => {
            if !elide {
                for &b in left_quote {
                    q.store(b);
                }
            }
        }
        QStyle::ShellAlways => {
            if !elide {
                q.store(b'\'');
            }
        }
    }

    let mut i = 0usize;
    while i < n {
        q.escaping = false;
        let mut is_right_quote = false;
        // backslash_escapes && style != shell_always && quote_string_len
        // && memeq(arg+i, quote_string)
        if style != QStyle::ShellAlways
            && !quote_string.is_empty()
            && arg[i..].starts_with(quote_string)
        {
            if elide {
                return Err(());
            }
            is_right_quote = true;
        }

        let c = arg[i];
        let mut compat = false;
        let mut esc: Option<u8> = None;
        let mut mb: Option<(usize, bool)> = None;
        let mut pre: Option<&'static [u8]> = None;

        match c {
            0 => {
                q.start_esc()?;
                if style != QStyle::ShellAlways && i + 1 < n && arg[i + 1].is_ascii_digit() {
                    q.store(b'0');
                    q.store(b'0');
                }
                // c = '0' → store_c stores '0' after the escape prefix
                q.end_esc();
                q.store(b'0');
                if !compat {
                    q.all_compat = false;
                }
                i += 1;
                continue;
            }
            b'?' => {
                // trigraph split only for c_quoting_style with
                // QA_SPLIT_TRIGRAPHS — never set for our callers.
                if is_shell && elide {
                    return Err(());
                }
            }
            0x07 => esc = Some(b'a'),
            0x08 => esc = Some(b'b'),
            0x0c => esc = Some(b'f'),
            b'\n' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'n');
            }
            b'\r' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'r');
            }
            b'\t' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b't');
            }
            0x0b => esc = Some(b'v'),
            b'\\' => {
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    // goto store_c: raw backslash
                } else {
                    esc = Some(b'\\');
                }
            }
            b'{' | b'}' => {
                if n == 1 {
                    // isolated → falls into #/~ group → i==0 →
                    // space/special group
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b'#' | b'~' => {
                if i == 0 {
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b' ' => {
                compat = true;
                if is_shell && elide {
                    return Err(());
                }
            }
            b'!' | b'"' | b'$' | b'&' | b'(' | b')' | b'*' | b';' | b'<' | b'=' | b'>' | b'['
            | b'^' | b'`' | b'|' => {
                if is_shell && elide {
                    return Err(());
                }
            }
            b'\'' => {
                q.encountered_single_quote = true;
                compat = true;
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    pre = Some(b"'\\'");
                    q.pending_shell_escape_end = false;
                }
            }
            b'%'
            | b'+'
            | b','
            | b'-'
            | b'.'
            | b'/'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b']'
            | b'_'
            | b'a'..=b'z'
            | b':' => {
                compat = true;
            }
            _ => {
                mb = Some(scan_mb(arg, i, q.unibyte));
            }
        }

        if let Some((m, printable)) = mb {
            compat = printable;
            if 1 < m || (!printable) {
                // multibyte sequence or unprintable unibyte char
                let ilim = i + m;
                let mut j = i;
                let mut cc = arg[j];
                loop {
                    if !printable {
                        q.start_esc()?;
                        q.store(b'0' + (cc >> 6));
                        q.store(b'0' + ((cc >> 3) & 7));
                        cc = b'0' + (cc & 7);
                    } else if is_right_quote {
                        q.store(b'\\');
                        is_right_quote = false;
                    }
                    if ilim <= j + 1 {
                        break;
                    }
                    q.end_esc();
                    q.store(cc);
                    j += 1;
                    cc = arg[j];
                }
                q.end_esc();
                q.store(cc);
                if !compat {
                    q.all_compat = false;
                }
                i = j + 1;
                continue;
            }
        }

        // quote_these_too escape: consulted when
        // ((backslash_escapes && style != shell_always) || elide)
        // && quote_these_too && bit(c).  backslash_escapes and
        // quote_string_len are always true for our styles; only ':'
        // is ever flagged.
        if !is_right_quote && (!is_shell || elide) && q.qtt_colon && c == b':' {
            q.start_esc()?;
            q.end_esc();
            q.store(b':');
            if !compat {
                q.all_compat = false;
            }
            i += 1;
            continue;
        }

        if let Some(p) = pre {
            for &b in p {
                q.store(b);
            }
        }
        if esc.is_some() {
            q.start_esc()?;
        }
        q.end_esc();
        q.store(esc.unwrap_or(c));
        if !compat {
            q.all_compat = false;
        }
        i += 1;
    }

    if q.out.is_empty() && is_shell && elide {
        return Err(());
    }

    // closing quote_string
    if !elide {
        for &b in quote_string {
            q.store(b);
        }
    }
    Ok(QResult {
        out: q.out,
        pending_end: q.pending_shell_escape_end,
        all_compat: q.all_compat,
        encountered_sq: q.encountered_single_quote,
    })
}

/// Non-elide shell_always pass with the C-faithful single-quote
/// handling: a scan pass detects whether every character is compatible
/// with both C and shell quoting; if so the result is restyled to
/// c_quoting_style, otherwise the pass re-runs with
/// pending_shell_escape_end carried over from the scan.
fn quotearg_shell_full(arg: &[u8], qtt_colon: bool) -> Vec<u8> {
    let r = quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, false).unwrap_or_default();
    if !r.encountered_sq {
        return r.out;
    }
    if r.all_compat {
        return quotearg_pass(arg, false, QStyle::CQuote, qtt_colon, false)
            .map(|x| x.out)
            .unwrap_or_default();
    }
    quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, r.pending_end)
        .map(|x| x.out)
        .unwrap_or_default()
}

/// quotef(): shell-escape quoting with ':' in quote_these_too.
/// Used for file-name diagnostics (coreutils quotef).
pub fn quotef(name: &[u8]) -> Vec<u8> {
    match quotearg_pass(name, true, QStyle::ShellAlways, true, false) {
        Ok(v) => v.out,
        Err(()) => quotearg_shell_full(name, false),
    }
}

/// quoteaf(): shell_escape_always_quoting_style — always '…' quoted,
/// restyled to "…" when a single quote is the only problem.
pub fn quoteaf(name: &[u8]) -> Vec<u8> {
    quotearg_shell_full(name, false)
}

/// quote(): locale_quoting_style — always quoted, C-style escapes.
pub fn quote_locale(name: &[u8]) -> Vec<u8> {
    quotearg_pass(name, false, QStyle::Locale, false, false)
        .map(|x| x.out)
        .unwrap_or_default()
}
