# Building, running and packaging MD Hearts

MD Hearts v2 is one Cargo workspace (`crates/*`) with a single eframe/egui front end that
runs natively on Windows, macOS and Linux and in the browser through WebAssembly.

| Crate         | Output                    | Ships? |
|---------------|---------------------------|--------|
| `hearts-gui`  | binary `mdhearts` (+ web) | yes    |
| `hearts-cli`  | binary `mdhearts-cli`     | yes    |
| `hearts-core`, `hearts-ai`, `hearts-nn`, `hearts-game` | libraries (also build for `wasm32-unknown-unknown`) | inside the above |
| `hearts-train`| neural-net tooling        | no     |

## Prerequisites (all platforms)

1. **Rust via rustup** (<https://rustup.rs>). The toolchain is pinned in
   `rust-toolchain.toml` (currently 1.100.1 with `rustfmt`, `clippy` and the
   `wasm32-unknown-unknown` target). The first `cargo` command in the repository
   installs it automatically; to do it up front:

   ```bash
   rustup show            # run inside the repository; installs the pinned toolchain
   ```

2. **Git**, to clone the repository.

### Windows

- Visual Studio 2022 Build Tools (or Visual Studio) with the **Desktop development
  with C++** workload, which provides the MSVC linker and Windows SDK. Use the
  `x86_64-pc-windows-msvc` toolchain (rustup's default on Windows).
- For the installer only: [Inno Setup](https://jrsoftware.org/isinfo.php) 6.3 or newer
  (`winget install JRSoftware.InnoSetup` or `choco install innosetup`).

### macOS

- Xcode Command Line Tools: `xcode-select --install`.
- For a universal (Apple Silicon + Intel) build, add the second target:
  `rustup target add aarch64-apple-darwin x86_64-apple-darwin`.

### Linux (Debian/Ubuntu)

eframe needs the X11, Wayland, xkbcommon and OpenGL development headers, and audio
output needs ALSA:

```bash
sudo apt-get install -y pkg-config \
  libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libxkbcommon-dev libxkbcommon-x11-dev \
  libx11-dev libxcursor-dev libxrandr-dev libxi-dev \
  libwayland-dev libgl-dev libegl-dev libasound2-dev
```

Fedora: `sudo dnf install pkgconf-pkg-config libxcb-devel libxkbcommon-devel
libxkbcommon-x11-devel libX11-devel libXcursor-devel libXrandr-devel libXi-devel
wayland-devel mesa-libGL-devel mesa-libEGL-devel alsa-lib-devel`.

This list is kept in `.github/actions/linux-deps/action.yml`, which CI uses.

### Web

```bash
rustup target add wasm32-unknown-unknown   # already listed in rust-toolchain.toml
cargo install --locked trunk
```

Trunk downloads the matching `wasm-bindgen` CLI (and `wasm-opt`, if enabled in
`index.html`) on first use.

## Build and run

```bash
cargo run --release -p hearts-gui            # the game (binary: mdhearts)
cargo run --release -p hearts-cli -- --help  # the tools (binary: mdhearts-cli)

cargo build --release -p hearts-gui -p hearts-cli
# -> target/release/mdhearts[.exe], target/release/mdhearts-cli[.exe]
```

Before sending a change, run what CI runs:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --target wasm32-unknown-unknown \
  -p hearts-core -p hearts-ai -p hearts-nn -p hearts-game -p hearts-gui
```

### Web (trunk)

`crates/hearts-gui/index.html` is the trunk entry point. From that directory:

```bash
cd crates/hearts-gui
trunk serve --open                 # dev server with live reload at http://127.0.0.1:8080
trunk build --release --dist dist  # static site in crates/hearts-gui/dist
```

`trunk build` assumes the site is served from `/`. To host it below a path, pass
`--public-url /some/path/`, or `--public-url ./` for a build that works from any
path (the release zip uses this). Any static file server works, for example
`python3 -m http.server -d dist 8080`. Opening `index.html` from `file://` does not
work because browsers block loading WebAssembly that way.

`.cargo/config.toml` turns on WebAssembly SIMD (`+simd128`, supported by every current
browser) for wasm builds: a game of four Hard bots runs about 1.5× native time with it
and about 3× without. Results are bit-identical to native builds: game and AI code use
the pure-Rust `libm` for `exp`/`ln` (platform math libraries differ in the last bit),
and CI checks that native and wasm play identical games.

## Packaging

All packaging inputs live in `packaging/` and `installers/`. Version numbers below
are examples; the release workflow derives them from the git tag.

### App icon

`packaging/icons/` holds an original icon (a heart card on green felt) drawn in code:
`png/mdhearts-<size>.png` (16 to 1024 px), `mdhearts.ico` (Windows) and
`mdhearts.icns` (macOS). To change the design, edit and rerun the generator
(needs Pillow):

```bash
python3 packaging/icons/generate_icons.py
```

### Windows: zip and installer

```powershell
cargo build --release -p hearts-gui -p hearts-cli
Compress-Archive target\release\mdhearts.exe, target\release\mdhearts-cli.exe mdhearts-2.0.0-windows-x64.zip
iscc /DMyAppVersion=2.0.0 installers\Hearts.iss
# -> installers\Output\mdhearts-2.0.0-windows-x64-setup.exe
```

`Hearts.iss` also accepts `/DSourceDir=<folder with the .exe files>` and `/O<output dir>`.
The installer is per-user by default (no admin prompt) and offers an all-users
install. It keeps the v1 `AppId`, so it upgrades an existing v1 installation.

### macOS: universal .app, .dmg and .zip

```bash
export MACOSX_DEPLOYMENT_TARGET=11.0
cargo build --release -p hearts-gui --target aarch64-apple-darwin
cargo build --release -p hearts-gui --target x86_64-apple-darwin
mkdir -p universal
lipo -create -output universal/mdhearts \
  target/aarch64-apple-darwin/release/mdhearts \
  target/x86_64-apple-darwin/release/mdhearts

app=$(packaging/macos/make_app.sh universal/mdhearts 2.0.0 build/macos)  # "MD Hearts.app"
packaging/macos/make_dmg.sh "$app" mdhearts-2.0.0-macos-universal.dmg
ditto -c -k --sequesterRsrc --keepParent "$app" mdhearts-2.0.0-macos-universal.zip
```

`make_app.sh` fills in `packaging/macos/Info.plist` (bundle id `com.0x4d44.mdhearts`,
minimum macOS 11), copies the `.icns` and ad-hoc signs the bundle. The app is not
notarized, so on first launch macOS warns that it cannot verify the developer:
right-click the app and choose **Open**, or run
`xattr -dr com.apple.quarantine "/Applications/MD Hearts.app"`.

### Linux: tarball

```bash
cargo build --release -p hearts-gui -p hearts-cli
packaging/linux/make_tarball.sh target/release 2.0.0 dist
# -> dist/mdhearts-2.0.0-linux-x86_64.tar.gz
```

The tarball contains both binaries, a `.desktop` entry, hicolor icons and `install.sh`,
which installs into `~/.local` (or another prefix: `sudo ./install.sh /usr/local`).

### Web: zip

```bash
cd crates/hearts-gui
trunk build --release --public-url ./ --dist dist
cd dist && zip -r ../../../mdhearts-2.0.0-web.zip .
```

## Continuous integration

`.github/workflows/` contains three workflows. Shared steps are local composite
actions in `.github/actions/`: `setup-rust` installs the toolchain named in
`rust-toolchain.toml` (so the version is never repeated in YAML), and `linux-deps`
installs the system packages listed above.

| Workflow      | Trigger                           | What it does |
|---------------|-----------------------------------|--------------|
| `ci.yml`      | pushes to `main`, pull requests   | `cargo fmt --check`; `clippy --workspace --all-targets -D warnings`; `cargo test --workspace` on Ubuntu, macOS and Windows; builds and lints the wasm crates for `wasm32-unknown-unknown`, checks that native and `wasm32-wasip1` builds of `mdhearts-cli` play identical games (`.github/scripts/same-games.sh`, under Node), and runs `trunk build --release` |
| `pages.yml`   | pushes to `main`, manual          | builds the web version with the correct `--public-url` for GitHub Pages and deploys it |
| `release.yml` | tags `v*`, manual                 | builds every package and publishes a GitHub release |

Cargo builds are cached with `Swatinem/rust-cache`; caches are saved only from `main`
so pull requests cannot evict them.

### GitHub Pages setup (once)

In the repository settings, open **Pages** and set **Build and deployment → Source** to
**GitHub Actions**. The site is then published at
`https://<owner>.github.io/<repo>/` after each push to `main`.

### Making a release

1. Update the version in `[workspace.package]` in `Cargo.toml` and `CHANGELOG.md`, then
   merge to `main`.
2. Tag and push:

   ```bash
   git tag v2.0.0
   git push origin v2.0.0
   ```

3. `release.yml` builds, in parallel:
   - `mdhearts-<v>-windows-x64.zip` and `mdhearts-<v>-windows-x64-setup.exe` (Inno Setup);
   - `mdhearts-<v>-macos-universal.dmg`, `mdhearts-<v>-macos-universal.zip` (the `.app`)
     and `mdhearts-cli-<v>-macos-universal.tar.gz`;
   - `mdhearts-<v>-linux-x86_64.tar.gz`;
   - `mdhearts-<v>-web.zip`;

   then creates the GitHub release with generated notes, all files and `SHA256SUMS.txt`.
   A tag with a suffix such as `v2.1.0-rc.1` is published as a pre-release.

To test packaging without publishing, run **Release** from the Actions tab
(`workflow_dispatch`): it builds everything under a `<version>-dev.<sha>` version and
attaches the packages to the workflow run as artifacts.

### Linting the workflows

```bash
go install github.com/rhysd/actionlint/cmd/actionlint@latest
actionlint          # picks up shellcheck automatically if it is on PATH
```
