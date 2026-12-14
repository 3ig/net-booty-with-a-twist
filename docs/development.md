# Development

## Layout

| Path | What |
|---|---|
| `crates/netbooty` | The UEFI boot app (`no_std`, built for `x86_64-unknown-uefi`) |
| `crates/netbooty-cfg` | Shared code: the boot app's config format and the network protocol |
| `crates/netbooty-setup` | The installer and maintenance tool for Linux |
| `crates/netbooty-server` | The server: responder, web page, API, power monitor |
| `crates/netbooty-server/static` | The web page (plain HTML, CSS and JavaScript, no build step) |
| `crates/netbooty-agent` | The agent for Linux and Windows |
| `crates/testbed` | A UEFI helper used by the QEMU tests |
| `tests/e2e` | QEMU/OVMF boot scenarios |
| `tools/windows` | `netbooty.ps1`, the Windows helper |
| `server/` | `Dockerfile` and `compose.yaml` |

## Build and test

Rust comes from [rustup](https://rustup.rs); `rust-toolchain.toml` pins the
version and the UEFI targets.

```bash
cargo build --release          # setup tool, server, agent
cargo test                     # unit tests, including the server's web page and API
cargo clippy --all-targets
scripts/bootstrap.sh           # also builds the UEFI boot app
```

The agent for Windows, from Linux or macOS:

```bash
cargo check -p netbooty-agent --target x86_64-pc-windows-gnu
```

The QEMU suite boots the boot app against real GPT disk images, including
two-disk layouts, the distro shim with Secure Boot enforced, and simulated
firmware that ignores `BootNext` (needs qemu, OVMF, mtools, sgdisk):

```bash
cd tests/e2e && python3 -m pytest -q
```

## Working on the web page

The page's files are compiled into the server, so a change needs a rebuild:

```bash
NETBOOTY_DATA=/tmp/netbooty-dev cargo run -p netbooty-server -- \
  serve --web-bind 127.0.0.1 --password dev
```

Then open `http://127.0.0.1:8470`. The page polls `GET /api/state` and renders
from that alone; every button is one API call (see [API](api.md)).

## Publishing a server image

`scripts/push-server.sh` builds the image and pushes it to a container
registry (`IMAGE` and `PLATFORMS` choose where and for what).

## Relation to upstream

This is a fork of [NetBooty](https://github.com/asszackwards/netbooty). The
boot app's wire messages are unchanged. Its config format has one addition: a
per-target `start` byte (`0` = reset, the default; `1` = direct). The agent's
messages are new.
