<div align="center">

# 🐳 DockerSmith

**A full-screen terminal UI suite for Docker** — browse images and containers,
check for updates without pulling, apply them safely, and reclaim disk space —
all from your keyboard *and* mouse.

[![Release](https://img.shields.io/github/v/release/Kardzhilov/DockerSmith?color=7aa2f7&label=release)](https://github.com/Kardzhilov/DockerSmith/releases)
[![CI](https://github.com/Kardzhilov/DockerSmith/actions/workflows/release.yml/badge.svg)](https://github.com/Kardzhilov/DockerSmith/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-9ece6a)](#license)
![Platform: Linux](https://img.shields.io/badge/platform-linux-565f89)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-e0af68?logo=rust&logoColor=white)

<img src="docs/screenshots/images.svg" alt="DockerSmith — Images view" width="840">

</div>

Built in Rust with [ratatui](https://ratatui.rs) and the
[bollard](https://docs.rs/bollard) Docker Engine API client — it talks directly to
the Docker socket, with no shelling out to the `docker` CLI.

> [!NOTE]
> The data in every screenshot below is fictional — none of it comes from a real host.

## 📸 Screenshots

**Containers** — live CPU/memory and per-container update status:

<img src="docs/screenshots/containers.svg" alt="DockerSmith — Containers view" width="840">

**Space** — reclaimable disk usage, mirroring `docker system df`:

<img src="docs/screenshots/space.svg" alt="DockerSmith — Space view" width="840">

**Applying an update** — a live, step-by-step recreate with rollback on failure:

<img src="docs/screenshots/apply.svg" alt="DockerSmith — Apply update progress" width="840">

## ✨ Features

**Core**

- **Images & containers** — browse all images and running/stopped containers with
  size, state, and live CPU/memory for the selected container. The images view also
  shows each image's **version**, **build date**, and **source** (a short origin like
  `docker`, `ghcr`, `lscr`).
- **Update checking** — compares your local image digest against the registry
  manifest (no layers pulled) to flag available updates. Press `⏎` on any row for
  a details view showing the **current vs latest version and build date**, plus a
  changelog link. Results are **remembered across restarts**, so a known-outdated
  image still shows as such the next time you open DockerSmith. Works with Docker Hub,
  GHCR, `lscr.io`, and private/self-hosted registries via the daemon's credentials.
- **Disk usage & prune** — a Space view mirroring `docker system df` with a
  reclaimable breakdown per category, plus one-key pruning (dangling/all images,
  stopped containers, unused volumes, build cache, or everything).

**Extras**

- **Container logs** viewer (`L`).
- **Lifecycle controls** — start/stop (`s`), restart (`R`), remove (`x`).
- **Real-time stats** — CPU% and memory for the selected running container.
- **Changelog viewer** (`w`) — pulls the latest GitHub Releases for GHCR images and
  any image with an `org.opencontainers.image.source` label, rendered as formatted
  **Markdown** (headings, lists, code, links).
- **Defer / ignore** (`d`) — silence an update you don't want for 30 days.
- **Apply updates** (`a`) — on the Containers tab, press `a` (or use the footer /
  command palette) to pull the new image and **recreate the container** in place,
  preserving its volumes, ports, environment, restart policy, and networks. A live
  **progress overview** shows every step (inspect → pull → stop → recreate → start →
  verify → cleanup) as it completes, streams the pull output, and reports any error
  clearly. A confirmation is always required, the new container is health-checked
  before the old one is discarded, and the previous container is restored
  automatically if the new one fails to start. Press `A` to apply **all** available
  updates in one queued batch.
- **Filter** (`/`) — incrementally narrow the images/containers list by name or image.
- **Command palette** (`:` or `Ctrl-P`) — fuzzy-search every action.
- **Scheduled checks + notifications** — periodic background update checks that push
  to an ntfy topic or webhook across every configured host (digest-deduped with
  bounded concurrency; test with `dockersmith notify-test`).
- **Multi-host** — manage remote daemons over `unix://`, `tcp://`, or `ssh://`, and
  switch between them live in the TUI with `h`.
- **Self-update** — `dockersmith self-update` swaps in the latest release binary,
  verified against its published SHA-256 checksum.
- **Themes** (`T`) — midnight, solar, gruvbox, mono.
- **Mouse-driven** — everything is clickable: tabs, list rows (click to select, click
  again for details), footer shortcuts, the prune menu, command palette, and
  confirmation buttons. The scroll wheel moves the selection and scrolls overlays.

## 📦 Install

### Quick install (recommended)

One line — downloads the right binary for your machine, installs it to
`~/.local/bin`, and adds it to your `PATH`:

```sh
curl -fsSL https://raw.githubusercontent.com/Kardzhilov/DockerSmith/main/install.sh | sh
```

Then restart your shell (or `source` your rc file) and run `dockersmith`.

The installer supports a couple of environment overrides:

```sh
# Install somewhere else (e.g. system-wide — may need sudo):
curl -fsSL .../install.sh | DOCKERSMITH_INSTALL_DIR=/usr/local/bin sh

# Pin a specific version:
curl -fsSL .../install.sh | DOCKERSMITH_VERSION=v1.0.0 sh
```

Already installed? `dockersmith self-update` upgrades to the latest release.

### Build from source

Requires Rust 1.75+ and access to the Docker socket.

```sh
cargo build --release
./target/release/dockersmith
```

Prebuilt binaries for Linux (x86_64 and arm64) are attached to each
[GitHub release](https://github.com/Kardzhilov/DockerSmith/releases).

## 🏷️ Releasing

Releases are cut automatically by GitHub Actions on every push to `main`:

- The first release is **v1.0.0**.
- After that the version bumps automatically — **patch** by default, **minor** if any
  commit since the last release contains the word `MINOR`, or **major** if it contains
  `MAJOR`.
- Add `[skip release]` to a commit message to skip publishing a release.

Each release builds and attaches binaries for `x86_64` and `aarch64` Linux.

## 🚀 Usage

```sh
dockersmith                 # launch the full-screen TUI
dockersmith check           # headless: list containers with available updates
dockersmith check --host nas
dockersmith space           # headless: reclaimable disk usage (docker system df)
dockersmith apply <name>    # headless: update a container (pull + recreate)
dockersmith doctor          # verify daemon connectivity
dockersmith notify-test     # send a test notification to the configured URL
dockersmith self-update     # update the binary to the latest release
```

### Keys

| Key | Action |
| --- | --- |
| `⇥` / `1`–`3` | switch tab (Images · Containers · Space) |
| `↑↓` / `j k` | move selection · `g`/`G` top/bottom |
| `/` | filter the current list |
| `r` | refresh |
| `u` / `U` | check update (selected / all) |
| `⏎` | update details (current→latest version/date + changelog) |
| `a` | apply update (containers) · pull image (images) |
| `A` | apply all available updates |
| `i` | container details (ports, mounts, networks…) |
| `s` · `R` · `x` | start/stop · restart · remove |
| `L` · `w` | logs · changelog |
| `d` | defer update 30 days (toggle) |
| `p` | prune menu |
| `o` / `O` | cycle sort column / reverse direction |
| `h` | switch host |
| `y` | select mode (mouse off, so you can copy text) |
| `:` / `Ctrl-P` | command palette (fuzzy) |
| `T` · `?` · `q` | theme · help · quit |

Everything is also **mouse-clickable** — tabs, rows, the footer shortcuts, and every
pop-up menu — and the scroll wheel navigates lists and overlays.

## ⚙️ Configuration

Config lives at `~/.config/dockersmith/config.toml` (created on first run):

```toml
theme = "midnight"          # midnight | solar | gruvbox | mono
check_on_start = true       # run a full update check automatically on launch
cache_ttl_minutes = 360     # older saved verdicts render as stale

[notify]
url = "https://ntfy.sh/my-private-topic"   # optional
kind = "auto"               # auto | ntfy | webhook

[schedule]
enabled = false
interval_minutes = 360

# Remote/extra hosts (used by --host and the in-app host switcher, key `h`)
[[hosts]]
name = "nas"
endpoint = "ssh://user@nas"
```

Runtime state (deferred updates, changelog source overrides, and remembered update
check results) is stored separately in `~/.config/dockersmith/state.json`. Verdicts
are isolated by host, image reference, and local image ID; expired entries render as
stale and are refreshed automatically on startup. Removed hosts and images are
pruned from the cache.

Registry checks and pulls use credentials from Docker's standard `config.json`,
including `credHelpers` and `credsStore`. Unknown DockerSmith config keys produce a
warning instead of being silently ignored.

## 🔍 How update checking works

For each image, DockerSmith reads the local `RepoDigest` and asks the registry for
the current manifest descriptor digest (`inspect_registry_image`, the Engine API's
distribution inspect). No image layers are transferred. If the digests differ, an
update is available. Registry authentication is handled by the Docker daemon, so any
registry your daemon can pull from — including private ones — works automatically.

For the **details view** (`⏎`), DockerSmith additionally reads the local and remote
image **config blobs** (a few KB each, still no layers) to extract the version label
(`org.opencontainers.image.version` and common fallbacks) and build date, so it can
show `current → latest`. When no version label is published, it falls back to the
image creation dates.

## 📄 License

MIT
