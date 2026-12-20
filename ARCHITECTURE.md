# Architecture

## Purpose

`imap-tools` is a command line program that does bulk maintenance on IMAP mailboxes. It moves old messages to archive mailboxes, deletes old messages from large mailboxes, removes duplicate messages, lists mailboxes, measures disk use, and creates or deletes mailboxes. A configuration file selects the server and the mailboxes. Each run is one process that connects, does its work, prints a table and stops. The program keeps no state and has no database.

## Code map

The repository is one crate, with two layers: commands on top of libraries.

| Path | Responsibility |
|------|----------------|
| `src/main.rs`, `src/run.rs` | Start: select the language, start tracing, parse the command line. |
| `src/commands/` | One module for each user command. It decides what to do and obeys `dry_run`. |
| `src/commands/imap/` | The `imap` subcommands, which work on mailboxes and not on filtered messages. `mailbox.rs` holds the code that `create` and `delete` share. |
| `src/libs/args.rs` | The command line flags that all commands share (`Generic`). |
| `src/libs/base_config.rs`, `config.rs` | The configuration: file, then command line over it. `Config<T>` adds filters and the `extra` data of one command. |
| `src/libs/filter.rs` | Mailbox selection: IMAP `LIST` patterns, then include and exclude rules. |
| `src/libs/imap.rs`, `mode.rs` | Connection, TLS, authentication, capabilities and shared mailbox operations over `async-imap`. Commands also call the `async-imap` session (`Imap::session`) directly. |
| `src/libs/auth/` | The authentication methods (`AuthMethod`). |
| `src/libs/render/` | Output. The `Renderer` trait has plain text, CSV, JSON and two optional TUI implementations. |
| `src/libs/i18n.rs`, `locales/`, `build.rs` | Translations. [CLAUDE.md](CLAUDE.md) gives the rules. |
| `src/test_helpers.rs` | The mock IMAP server for tests. |

```graphviz
digraph modules {
  rankdir=LR;
  node [shape=box];
  main -> run -> commands;
  main -> i18n;
  commands -> config;
  commands -> imap;
  commands -> render;
  config -> base_config;
  config -> filter;
  base_config -> args;
  config -> args;
  imap -> config;
  imap -> base_config;
  imap -> filter;
  imap -> auth;
  imap -> mode;
  base_config -> auth;
  base_config -> mode;
  base_config -> render;
  args -> auth;
  args -> mode;
  args -> render;
}
```

Dependencies go from `commands` to `libs`, not the other way.

## Main data flow

`archive`, `clean`, `find-dups` and `list` use this flow. The `imap` subcommands read only `BaseConfig` and take the mailbox from the command line.

1. `clap` parses the command line. A subcommand gets the `Generic` flags.
2. `Config<T>::new` reads the TOML, YAML or JSON file. Command line values replace file values. `T` is the type of the `extra` data of the command.
3. `Imap::connect` opens the connection, negotiates TLS, authenticates and requires `UIDPLUS`.
4. `Imap::list` turns the filters into a sorted map of mailboxes and their `extra`. A later filter replaces an earlier one for the same mailbox.
5. For each mailbox, the command reads with `EXAMINE`, `UID SEARCH` and `UID FETCH`, and plans the changes.
6. The command adds rows to a renderer.
7. Without `--dry-run`, the command selects the mailbox and changes it.

A destructive run looks like this:

```mermaid
sequenceDiagram
    participant C as command
    participant I as libs/imap
    participant S as IMAP server
    C->>I: connect(config)
    I->>S: TCP, TLS, authentication, CAPABILITY
    C->>I: list()
    I->>S: LIST
    C->>S: EXAMINE mailbox (read only)
    S-->>C: UIDVALIDITY
    C->>S: UID SEARCH / UID FETCH
    Note over C: plan, add rows to the renderer
    alt not dry run
        C->>I: delete_uids(mailbox, uid_validity, uids)
        I->>S: SELECT mailbox
        Note over I: stop if UIDVALIDITY changed
        I->>S: UID STORE +FLAGS \Deleted
        I->>S: UID EXPUNGE uids
    end
```

`archive` uses `UID MOVE` when the server has `MOVE`. If not, it copies, then deletes as above.

## Boundaries

- **IMAP server**: TCP, plain or TLS. This is the only network connection.
- **External commands**: `password-command` and `oauth2-command` give the secret on stdout.
- **Configuration file**: TOML, YAML or JSON. The program trusts it, because it can run commands (see the Security section of [README.md](README.md)).
- **Output**: stdout. The renderer comes from `--renderer`, the `RENDERER` variable, or the terminal check.
- **Language**: the system locale (`sys-locale`).

## TLS modes

`mode` selects how `build_stream` (`src/libs/imap.rs`) opens the connection. The default with a TLS feature is `auto_tls`. The default port is 143.

```mermaid
flowchart TD
    M{mode} -->|plaintext| P[Plain TCP]
    M -->|tls| T[TLS from the first byte]
    M -->|start_tls| S[STARTTLS, must succeed]
    M -->|auto_tls or auto| Q{port 993?}
    Q -->|yes| T
    Q -->|no, auto_tls| S
    Q -->|no, auto| O[Try STARTTLS]
    O -->|success| E[TLS]
    O -->|any error| P
```

`auto` can fall back to plaintext and then send the credentials without encryption. A build without a TLS feature uses plain TCP for `auto_tls` and `auto`.

## Invariants and decisions

| Invariant or decision | Reason |
|-----------------------|--------|
| The server must have `UIDPLUS`. | The program removes only the UIDs that it selected, with `UID EXPUNGE`. |
| No `CLOSE` and no plain `EXPUNGE`. | They also remove messages that another client marked `\Deleted` (commit "expunge only the selected UIDs instead of using CLOSE"). |
| Compare `UIDVALIDITY` of `SELECT` with that of `EXAMINE`. | If it changed, the planned UIDs can name other messages (commit "stop when UIDVALIDITY changes between EXAMINE and SELECT"). |
| Read with `EXAMINE`; use `SELECT` only to change. | TODO: check. The code and the history give no explicit reason. |
| Secrets are `SecretString`. | `Debug` and tracing then cannot print them (commit "keep the password in a SecretString"). |
| `password-command` runs without a shell (`shell_words`, then `std::process::Command`). | TODO: check. The code gives no reason. |
| Exactly one TLS library for each build. | TODO: check. `compile_error!` enforces it, without a stated reason. |
| `rustls` gets an explicit crypto provider. | The implicit builder is deprecated (commit "use explicit rustls crypto provider"). |

## Build, CI and release

`.gitlab-ci.yml` runs format, lint (all feature combinations through `clippy.sh`), tests, `Cargo.toml` and derive order checks, and cross builds for Linux (glibc, musl) and Windows. A tag creates a GitLab release with the archives and publishes the crate to crates.io. `cargo release --execute` (alias in `.cargo/config.toml`) makes the version commit, the changelog and the tag. Toolchain versions are in `.gitlab-ci.yml`. Renovate maintains them.
