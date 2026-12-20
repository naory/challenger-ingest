# Contributing

The project is early and experimental, so please open an issue before a large change.

## Before you send a pull request

These are the checks CI runs, on Rust 1.89 and Node 22:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
pnpm -C crates/ingest-dash/web install --frozen-lockfile
pnpm -C crates/ingest-dash/web typecheck
pnpm -C crates/ingest-dash/web test
./scripts/build.sh
```

If you touch `deploy/`, also run `deploy/check.sh`.

## What a change needs

- A test that fails without it, for a bug fix or new behaviour.
- The docs updated in the same change, when it alters an option, a table or an API reply.
- No new outbound request without saying so in the README: the live feed uses no public server,
  and that is a promise.

## Licence

By contributing you agree that your work is released under the [MIT licence](LICENSE).
