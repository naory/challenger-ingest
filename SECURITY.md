# Security

## Reporting a vulnerability

Please report it privately: on this repository's **Security** tab, choose **Report a
vulnerability**. Do not open a public issue for it. You should get a reply within a week.

Problems in the light node itself belong to [challenger](https://github.com/LJ-XRPL/challenger).

## What to know before you run it

- **The dashboard has no login** and speaks plain HTTP. It listens on `127.0.0.1` unless you tell
  it otherwise. Put a TLS reverse proxy with a login in front before you expose it.
- **What it serves is public ledger data,** plus the health of each stage in `/healthz`. It holds no
  keys and signs nothing.
- **Outbound traffic:** ingest talks only to your light node, unless you turn backfill on
  (`--backfill-every`), which contacts `--source`, a public full-history server. Backfilled ledgers
  are checked by hash. The light node's own traffic is described in the
  [README](README.md#what-to-expect).
- **The log and databases are plain files** under the working directory, readable by whoever can
  read that directory.

Only the latest commit on `main` is supported.
