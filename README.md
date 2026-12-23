# SigmaOS-paste

paste(1)-compatible line comparison tool

Part of the SigmaOS multi-repository component ecosystem.

## Behaviour

Faithful Rust port of the GNU `paste` coreutil: parallel column pasting
with delimiter-list cycling, `-s` serial mode, `-d` delimiter lists
(with `\0`, `\n`, `\t` backslash escapes), `-z` NUL-terminated lines,
shared `-` stdin operands, and GNU-identical diagnostics (`quotef`-style
quoting, `delimiter list ends with an unescaped backslash`).

Binary-level integration tests assert byte-identical stdout, stderr, and
exit status against the system `paste`.

## Build & Test

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).

## What's next

- Harden edge cases, extend differential tests against the reference behavior, and wire the component into the ISO image / dependent suites.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

## See Also

- [SigmaOS](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet connector & registry
- [SigmaOS-meta](https://github.com/AaryanSinghChauhan09/SigmaOS-meta) — fleet status & agent guide
- [SigmaOS-ISO](https://github.com/AaryanSinghChauhan09/SigmaOS-ISO) — bootable images + installers
