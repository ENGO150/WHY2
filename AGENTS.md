# WHY2 contributor guide

## Repository

- `core/` is the `why2` crate, a standalone Rust library implementing the REX cipher.
- `chat/` is the `why2-chat` crate. The `why2` binary is the terminal client and
  `why2-server` is the headless server.
- Preserve the GPLv3 header on source files. Follow [CONTRIBUTING](CONTRIBUTING) and
  the project's [AI usage policy](AI_USAGE).

## Build and verify

Use explicit features for chat builds. Client and server features are mutually exclusive.
`client_base` is the text client, `client_voice` adds audio, and `client_screen` adds
screen sharing. `client` enables the full client. The internal `chat` feature is selected
by the public features.

```bash
cargo check -p why2-chat --bin why2 --no-default-features --features client_base,windows_resources
cargo check -p why2-chat --bin why2 --no-default-features --features client,windows_resources
cargo check -p why2-chat --bin why2-server --no-default-features --features server,windows_resources
cargo test -p why2 --release
```

- Use debug builds or `cargo check` for compile verification. Run core integration
  tests under `tests/` in release mode, as CI does. Chat CI builds both binaries.
- Include `windows_resources` for chat binary builds. Library consumers use
  `default-features = false` and omit that feature.
- See [chat/README.md](chat/README.md#build) for full-client system dependencies.
- For combined client/server rustdoc, use the documentation exception in `chat/build.rs`.

```bash
DOCS_RS=1 RUSTDOCFLAGS="--html-in-header $PWD/chat/docs-header.html" \
    cargo doc -p why2-chat --no-default-features --no-deps --features client,server
```

## Code style

- Use four spaces for indentation and Allman braces. Apply the same layout
  to multiline parenthesized lists. In a multiline function signature, put
  `(` below the function name and start the closing line with `)`, aligned
  with `(`. The return type follows `)` on that line.
  Wrap long lines where it improves readability. Disable standard `cargo fmt`,
  `rustfmt`, and editor auto-formatting that conflicts with this style.
- Import types or modules and use their short paths at call sites, such as
  `use std::env;` with `env::var(...)`. A group of up to two simple items can
  stay inline as `use a::{ b, c };`. Use multiline braces for three or more
  items or for any nested path, including a two-item group like
  `use a::{ b, c::d };`. Put one item per line with a trailing comma.
- Use blank lines to group steps within functions. Use short uppercase section
  headers and implementation comments such as `//STRUCTS` and `//BAN USER`.
  Keep implementation comments to one line of a few words describing what the
  code does. Match the surrounding comment density. Use `//!` and `///` for
  module and item documentation.
- Group tunable values in the relevant `consts.rs`. Keep format markers,
  platform identifiers, lookup tables, and bundled assets beside their code.
  Give constants brief, aligned uppercase comments.
- Leave commits to the user unless requested. Do not push.
  Use short, lowercase imperative subjects without scope prefixes and split
  larger changes by subsystem or purpose.

## Core invariants

- Read `core/src/stream.rs` before changing stream or nonce handling. The CTR
  counter tracks grid blocks processed, independent of how input is split across
  calls. Keystream blocks must never be reused.
- Use the default grid dimension constants where defaults are needed. Preserve
  const-generic dimensions throughout the public API.
- Keep the in-process key in `EncryptedData` out of serialized ciphertext.

## Chat invariants

### Protocol and server

- Match packet changes across `network/codes.rs`, the client dispatcher, and the
  server session or extension that handles them. Preserve wire compatibility
  while adding variants or fields.
- Authenticate stream frames before advancing cipher state. Auxiliary transfer
  tokens are minted over an authenticated main connection. Preserve per-connection
  TCP throttling and the shared voice socket's drop-based rate limiting.
- Keep guards on connection and upload maps out of awaits. Use short scopes to
  collect the data needed by asynchronous work. Use Tokio tasks for I/O and keep
  realtime callbacks on nonblocking channels. `spawn_with_abort` gives a connection
  its task handle. Cleanup finishes before the task is aborted.
- Channel-tagged text reaches every authenticated client and is filed into panes
  on the client. Private messages and their media must stay scoped to the two
  participants. The server checks the current role on every request.
- Server logs use addresses, packet kinds, and counts. Keep user text, credentials,
  tokens, hashes, and private webhook URLs out of logs. Resolve auxiliary connection
  addresses without holding a `CONNECTIONS` guard.

### Config, history, and media

- Keep server configuration and history in `chat/src/config/`. Define filenames in
  the chat `consts.rs` and restart-only settings in `SERVER_RESTART_SETTINGS`.
- Only lobby and private-message history persist. Keep private history separately
  scoped. Preserve message-ID pagination and decode old on-disk records explicitly
  when changing their format. History colors are looked up on replay.
- Read and write sealed server attachments in the same `UPLOAD_CHUNK_SIZE` chunks.
  The size is 1,000,000 bytes and stream finalization at chunk boundaries is part
  of the format. Verify attachment hashes and scope client caches by server identity.
- Bound image dimensions, decode allocations, and animation frames. Use the
  existing attachment path for webhook uploads and keep embed image URLs out of
  automatic fetching.
- Preserve H.264 Constrained Baseline and SPS/PPS on each IDR in screen sharing.
  Keep viewer queues bounded and resume a shed viewer at a keyframe.
- See the module docs in `network/file/`, `network/screen/`, and `network/voice/`
  before changing media formats, capture, or realtime playback.

### Terminal client

- Drive UI state through the existing event loop. Keep `App::apply` as state
  mutation, redraw on `App::dirty`, and use `App::quit` for fatal events so the
  terminal is restored. Keep stdout clear of diagnostics once the TUI starts.
- Use `InputBuffer` and `command::COMMAND_LIST` for input and palette changes.
  Use `App::reload_theme` after client settings writes and reuse the TUI scrollbar.
- Put UI strings in `chat/locales/en.toml` and use `t!` or `tn!`. Keep translated
  placeholders intact and keep the command triggers, role names, and config keys literal.
- Keep roster updates event-driven. Reconnect may replay only credentials from a
  successful login and must honor the existing retry limits and logout behavior.
