# CLAUDE.md

This file gives guidance to Claude Code (claude.ai/code) for work in this repository.

See [ARCHITECTURE.md](ARCHITECTURE.md) for the system overview. See [README.md](README.md) for the configuration file and the user options.

## Commands

The repository is a single crate.

```bash
cargo build                                               # Default features (rustls, tracing)
cargo build --no-default-features -F native-tls,tracing   # Platform TLS library instead of rustls
cargo run -- list -c <config.toml>                        # Run one command (needs an IMAP server)
cargo test                                                # All tests
cargo test <test_name>                                    # One test, or all tests that match the name
cargo nextest run --workspace --profile ci --release      # Tests as CI runs them
cargo +nightly fmt                                        # Format (rustfmt.toml uses unstable options)
cargo +nightly fmt --check --all                          # Format check, as CI runs it
cargo clippy --all-targets -F ratatui,cursive             # Lint
./clippy.sh                                               # Lint each feature combination (needs cargo-hack)
cargo sort --check                                        # Order of Cargo.toml (CI)
cargo sort-derives --check                                # Order of derive lists (CI)
cargo insta pending-snapshots                             # List snapshots that wait for review
cargo insta review                                        # Review snapshot changes
cargo i18n                                                # Write missing translations to locales/TODO.yml
./cov.sh                                                  # HTML coverage report (needs cargo-llvm-cov)
```

CI sets `RUSTFLAGS=-Dwarnings`. A warning fails the pipeline.

## Features

- `rustls` (default) - Use Rustls for TLS.
- `native-tls` - Use the platform TLS library. You cannot enable it together with `rustls`.
- `tracing` (default) - Enable tracing-subscriber for debug output.
- `ratatui` - Rich TUI output. The program uses plain text if the TUI is not available.
- `cursive` - Interactive TUI output.
- `__tls` - Internal. `rustls` and `native-tls` enable it. Use it in `cfg` for code that needs TLS.

Do not use `--all-features`. `rustls` and `native-tls` together stop the build (`compile_error!` in `src/libs/imap.rs`).

## Code conventions

- A command is an `Args` struct with `#[clap(flatten)] config: args::Generic` and an `async fn execute(&self)`.
- Each module has its own error `enum`: `derive_more::Display`, `#[display("{}", t!("error..."))]`, `impl std::error::Error`.
- Errors use the `exn` crate. Add context with `.or_raise(|| MyError::Variant)`. Return early with `bail!`.
- Command helpers get `&mut Imap<T>` and `&mut Box<dyn Renderer>` as parameters. Tests call these helpers directly.
- Module layout is `dir/mod.rs` (lint `self_named_module_files`).
- `Cargo.toml` denies or warns on `unwrap`, `expect`, `panic`, `exit`, `print`, indexing and missing docs. For an exception, use `#[expect(..., reason = "...")]`.
- Tracing: `#[cfg_attr(feature = "tracing", tracing::instrument(...))]`. Keep secrets in `SecretString` and `skip` them.
- `Cargo.toml` pins dependencies with `=`. Renovate updates them.
- Commit messages: Conventional Commits with an optional scope (`fix(imap): ...`, `docs: ...`, `test: ...`, `ci: ...`, `style: clippy`).

## Internationalization

**Catalog** (`rust-i18n`): The languages are English, French, German, Japanese, Chinese (Simplified) and Korean. The catalog is in `locales/`, split by module (`_version: 2` files). Each entry is one key, with one line for each language.
- A text that one module uses is in the file of that module (`locales/commands/<command>.yml`, `locales/libs/<library>.yml`). `HOMES` in `libs/i18n.rs` shows which sources feed which file. A text that several modules use, or that `main.rs`, `run.rs` or `commands/mod.rs` uses, is in `locales/app.yml`. Keys are global and do not depend on the file. Every file must start with `_version: 2`. Without it, rust-i18n reads the file as a language with the name of the file. Do not define a key in two files, because rust-i18n keeps one definition and ignores the other. `cargo i18n` writes the missing texts to `locales/TODO.yml`. rust-i18n does not load this file.
- `build.rs` makes cargo rebuild when anything in `locales/` changes. rust-i18n does not track those files.
- The language comes only from the environment. `libs::i18n::init()` reads it. It is the first call in `main()`, before clap parses the arguments. An unsupported language gives English. There is no flag and no configuration key.
- Put every user-facing text in `t!("key")`. Keys have namespaces: `cli.*` (help texts), `render.*` (table titles and headers), `error.*` (error contexts, `#[display("{}", t!(..))]`) and `output.*`. Pass values as `t!("key", name = value)` (`%{name}` in the catalog). For debug formatting, use `name = value : {:?}`.
- To add a string, add it in all six languages. Write a text of several lines as a YAML `|-` block. Do not use `\n`. The tests in `libs::i18n::tests` fail in these cases:
  - A file without `_version: 2`.
  - A key defined twice.
  - A key in the wrong file.
  - A missing language.
  - A placeholder that is different from the English placeholder.
  - A `TODO`.
  - A key that the code uses but the catalog does not contain.
  - A key in the catalog that the code never uses.
- Clap help: keep the doc-comments in English. An explicit `help = t!(..)` or `value(help = t!(..))` overrides them. The English catalog text must be the same as the doc-comment. Clap removes the final period of the doc-comment.
- These items are not translated, on purpose:
  - Command and flag names.
  - Option values (`auto_tls`, `xoauth2`, ...).
  - IMAP protocol strings, including the server messages that the code matches.
  - `tracing` logs.
  - The CSV and JSON column keys (`RENDERER_KEYS`).
- The tests run in English, because only `main()` selects a language. Never call `rust_i18n::set_locale` in a test, because it is global. Use `t!("key", locale = "fr")`.
- These items are not covered:
  - The strings that clap generates (`Usage:`, `Options:`, ...).
  - The `Error:` prefix.
  - The `at file:line` locations that the program prints for errors.
  - The error messages of the operating system.

**Table output**: A `TableSpec` has English column `keys` for CSV and JSON, and a translated `title` and `labels` for the other renderers. Do not translate `keys`.

## Tests

- Tests are in `#[cfg(test)] mod tests` in the source file. Async tests use `#[tokio::test]`.
- IMAP tests use `MockServer` from `src/test_helpers.rs`: a scripted server on `127.0.0.1`. No test uses a real server or the network.
- To prove that a dry run changes nothing, give `MockServer::start` a script without the write commands. The mock panics on an unexpected command.
- Assertions are mostly inline `insta` snapshots.

## Rules and risks

- The filter keys are `pattern`, `include`, `include-re`, `exclude` and `exclude-re`. An unknown key is an error. Do not copy `name` or `include_re` from README.md.
- A command that changes the server must obey `dry_run`. `src/libs/` does not do this: the check is in `src/commands/`.
- To remove messages, use `Imap::delete_uids`, or `select_checked` then `remove_uids`. Never use `CLOSE` or `EXPUNGE`.
- Do not run `archive`, `clean`, `find-dups`, `imap create` or `imap delete` against a real server without `-n`.
- Do not edit these files by hand: `CHANGELOG.md` (generated by `cargo release`), `Cargo.lock`, `*.snap`.
- Do not commit `.imap-tools.toml` or `*-config.toml`. They can contain passwords. Only `*-config.toml` is in `.gitignore`.
- `LOG_OUTPUT` is read at compile time (`option_env!`). `RUST_LOG` filters the log at run time.
- Do not push tags. A tag starts the release and the publication to crates.io.
