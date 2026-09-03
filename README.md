<div align="center">

# 🐳 DockerSmith

**A full-screen terminal UI suite for Docker** — browse images and containers,
check for updates without pulling, apply them safely, and reclaim disk space —
all from your keyboard *and* mouse.

[![Release](https://img.shields.io/github/v/release/Kardzhilov/DockerSmith?color=7aa2f7&label=release)](https://github.com/Kardzhilov/DockerSmith/releases)
[![CI](https://github.com/Kardzhilov/DockerSmith/actions/workflows/release.yml/badge.svg)](https://github.com/Kardzhilov/DockerSmith/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-9ece6a)](#license)
![Platform: Linux/macOS](https://img.shields.io/badge/platform-linux%20%7C%20macOS-565f89)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-e0af68?logo=rust&logoColor=white)

<img src="docs/screenshots/dockersmith.gif" alt="DockerSmith cycling through images, containers, disk usage, and update progress" width="840">

</div>

Built in Rust with [ratatui](https://ratatui.rs) and the
[bollard](https://docs.rs/bollard) Docker Engine API client — it talks directly to
the Docker socket. Only the interactive-shell action delegates terminal attachment
to the installed `docker` CLI.

> [!NOTE]
> The data in the animation and screenshots is fictional — none of it comes from a real host.

## 📸 Screenshots

**Images** — versions, origins, sizes, and available updates:

<img src="docs/screenshots/images.svg" alt="DockerSmith — Images view" width="840">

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

- **Container logs** viewer (`L`) with live follow (`f`), fuzzy search (`/`), and
  timestamp toggling (`t`).
- **Lifecycle controls** — start/stop (`s`), restart (`R`), pause/resume (`P`),
  kill (`K`), rename (`N`), remove (`x`), shell (`E`), arbitrary exec (`e`), and attach (`B`).
- **Real-time stats** — CPU, memory, network, and block I/O for running containers.
- **Image tools** — inspect metadata/layers (`i`), tag (`t`), push (`v`), copy a
  reference (`C`), pull with streamed progress, and prune dangling or unused images.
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
- **Filter** (`/`) — fuzzy multi-token matching plus selectors such as
  `is:running`, `is:paused`, `is:update`, `is:compose`, and `is:disabled`.
- **Command palette** (`:` or `Ctrl-P`) — fuzzy-search every action.
- **Scheduled checks + notifications** — periodic background update checks that push
  to ntfy, Discord, Slack, Gotify, Telegram, or a generic webhook across every
  configured host (digest-deduped with bounded concurrency; test with
  `dockersmith notify-test`).
- **Multi-host** — manage remote daemons over `unix://`, `tcp://`, or `ssh://`, and
  select them from a status/last-check picker with `h`. Plaintext remote endpoints
  produce a warning.
- **Self-update** — `dockersmith self-update` swaps in the latest release binary,
  verified against its published SHA-256 checksum.
- **Themes** (`T`) — midnight, solar, gruvbox, solar-light, ANSI, and mono.
- **Mouse-driven** — everything is clickable: tabs, list rows (click to select, click
  again for details), footer shortcuts, the prune menu, command palette, and
  confirmation buttons. The scroll wheel moves the selection and scrolls overlays.

## 📦 Install

### Quick install (recommended)

Download and review the installer, then run it. It supports GNU/musl Linux and
macOS on x86_64 and arm64 plus ARMv7 musl Linux, installs to `~/.local/bin`, and fails closed unless the release's
SHA-256 checksum can be verified:

```sh
curl -fsSLO https://raw.githubusercontent.com/Kardzhilov/DockerSmith/main/install.sh
less install.sh
sh install.sh
```

For a release-pinned installer, replace `TAG` with a release such as `v0.1.0`:

```sh
curl -fsSLO https://github.com/Kardzhilov/DockerSmith/releases/download/TAG/install.sh
DOCKERSMITH_VERSION=TAG sh install.sh
```

Then restart your shell (or `source` your rc file) and run `dockersmith`.

The installer supports a couple of environment overrides:

```sh
# Install somewhere else. The installer requests sudo only for the final install:
DOCKERSMITH_INSTALL_DIR=/usr/local/bin sh install.sh

# Pin a specific version:
DOCKERSMITH_VERSION=v0.1.0 sh install.sh
```

Already installed? `dockersmith self-update` verifies the checksum and GitHub build
provenance before upgrading. This requires GitHub CLI (`gh`); use
`--checksum-only` only when provenance verification is intentionally unavailable.

### Build from source

Requires Rust 1.75+ and access to the Docker socket.

```sh
cargo build --release
./target/release/dockersmith
```

Prebuilt binaries for GNU Linux, musl Linux, and macOS (x86_64 and arm64), plus
ARMv7 musl Linux, are attached to each [GitHub release](https://github.com/Kardzhilov/DockerSmith/releases).

### Website development

The project website is a Vite app in `website/`. To run it locally:

```sh
cd website
npm install
npm run dev
```

Create a production build with `npm run build`. Pushes to `main` that change files
under `website/` automatically build and deploy the site to GitHub Pages. Before
the first deployment, select **GitHub Actions** as the source under the repository's
**Settings → Pages → Build and deployment** section.

## 🏷️ Releasing

Releases are cut automatically by GitHub Actions on every push to `main`:

- The package version currently starts at **v0.1.0**.
- After that the version bumps automatically — **patch** by default, **minor** if any
  commit since the last release contains the word `MINOR`, or **major** if it contains
  `MAJOR`.
- Add `[skip release]` to a commit message to skip publishing a release.

Each release builds and attaches GNU/musl Linux and macOS binaries for `x86_64`
and `aarch64`, an ARMv7 musl binary, SHA-256 checksums, GitHub build-provenance
attestations, and a generated `dockersmith(1)` man page.
Releases also include a checksum-pinned Homebrew formula, AUR `PKGBUILD`, and
versioned copy of the installer. Publishing those files to third-party taps or
package indexes remains a maintainer release step.

## 🚀 Usage

```sh
dockersmith                 # launch the full-screen TUI
dockersmith check           # headless: check all running/stopped containers
dockersmith check --host nas --json
dockersmith watch           # scheduled checks without launching the TUI
dockersmith space --json    # machine-readable reclaimable disk usage
dockersmith apply <name>    # headless: update a container (pull + recreate)
dockersmith doctor --json   # verify daemon connectivity
dockersmith notify-test     # send a test notification to the configured URL
dockersmith self-update     # update the binary to the latest release
dockersmith completions zsh # generate shell completions
dockersmith man             # generate dockersmith(1) on stdout
dockersmith --config ./config.toml --state ./state.json watch
```

### Keys

| Key | Action |
| --- | --- |
| `⇥` / `1`–`3` | switch tab (Images · Containers · Space) |
| `↑↓` / `j k` | move selection · `g`/`G` top/bottom |
| `/` | fuzzy/structured filter for the current list |
| `r` | refresh |
| `u` / `U` | check update (selected / all) |
| `⏎` | update details (current→latest version/date + changelog) |
| `a` | apply update (containers) · pull image (images) |
| `A` | apply all available updates |
| `i` | image layers/metadata or container details |
| `s` · `R` · `P` · `K` · `N` · `x` | start/stop · restart · pause · kill · rename · remove |
| `E` · `e` · `B` | open a shell · run a command · attach to the selected container |
| `t` · `v` · `C` | tag · push · copy reference on Images |
| `L` · `w` | logs · changelog |
| `d` | defer update 30 days (toggle) |
| `p` | prune menu |
| `o` / `O` | cycle sort column / reverse direction |
| `h` | open the host picker |
| `y` | select mode (mouse off, so you can copy text) |
| `:` / `Ctrl-P` | command palette (fuzzy) |
| `T` · `?` · `q` | theme · help · quit |

Everything is also **mouse-clickable** — tabs, rows, the footer shortcuts, and every
pop-up menu — and the scroll wheel navigates lists and overlays.

## ⚙️ Configuration

On Linux, config follows `XDG_CONFIG_HOME` and defaults to
`~/.config/dockersmith/config.toml` (created on first run). Set
`DOCKERSMITH_CONFIG` and `DOCKERSMITH_STATE` to override either path:

```toml
theme = "midnight"          # midnight | solar | gruvbox | solar-light | ansi | mono
ascii = false               # use ASCII-only TUI symbols for limited fonts/locales
check_on_start = true       # run a full update check automatically on launch
cache_ttl_minutes = 360     # older saved verdicts render as stale
health_timeout_seconds = 30 # replacement healthcheck deadline (1..3600)
log_tail = 200              # existing lines loaded by the log viewer (1..10000)

[notify]
url = "https://ntfy.sh/my-private-topic"   # optional
kind = "auto"               # auto | ntfy | webhook | discord | slack | gotify | telegram
# webhook sends JSON: {"title":"...","message":"..."}
# Telegram URL: https://api.telegram.org/botTOKEN/sendMessage?chat_id=CHAT_ID

[schedule]
enabled = false
interval_minutes = 360

# Remote/extra hosts. Names are exact/case-sensitive; "local" is reserved.
[[hosts]]
name = "nas"
endpoint = "ssh://user@nas"
```

Container labels provide persistent per-service update policy:

```yaml
labels:
  dockersmith.enable: "false"       # exclude from checks
  dockersmith.auto-apply: "true"    # apply automatically in `dockersmith watch`
```

Runtime state (deferred updates, changelog source overrides, and remembered update
check results) is stored separately in `~/.config/dockersmith/state.json`. Verdicts
are isolated by host, image reference, and local image ID; expired entries render as
stale and are refreshed automatically on startup. Removed hosts and images are
pruned from the cache by both the TUI and headless checks.

Headless status codes are `0` for up to date, `1` when updates are available,
and `2` for an operational/check error. `--host local` explicitly selects the
built-in local daemon.

Registry checks and pulls use credentials from Docker's standard `config.json`,
including `credHelpers` and `credsStore`. Unknown DockerSmith config keys produce a
warning instead of being silently ignored.

The TUI reloads changed configuration files on its one-second tick. For email or
other notification transports, point the generic webhook at an
[Apprise](https://github.com/caronc/apprise-api) or
[Shoutrrr](https://containrrr.dev/shoutrrr/) bridge.

### Headless deployment

Run the watcher as a user service:

```sh
mkdir -p ~/.config/systemd/user
cp contrib/systemd/dockersmith-watch.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now dockersmith-watch.service
```

Or use the container image with the Docker socket and persistent configuration:

```sh
docker build -t dockersmith .
docker run --rm -v /var/run/docker.sock:/var/run/docker.sock \
  -v "$HOME/.config/dockersmith:/config" dockersmith
```

The service user or container must have permission to access the Docker socket.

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
